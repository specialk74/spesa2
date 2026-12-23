//! User interface: rendered on the server, then hydrated in the browser.

mod areas;

use std::time::Duration;

use leptos::ev::{KeyboardEvent, MouseEvent, PointerEvent, SubmitEvent};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::{MetaTags, Stylesheet, Title, provide_meta_context};
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

use crate::icons::{IconCheck, IconClose, IconPause, IconPlus};
use crate::api::{
    add_product, get_log, get_state, hold_product, postpone_product, put_back, put_back_all,
    rename_product, restore_product, set_product_area, take_product, unhold_product, unlist_all,
    unlist_product, unpostpone_product,
};
use crate::model::{
    Product, Removed, Shop, State, Suggested, area_color, describe_ago, describe_every,
    sort_list, starts_group, suggest_products,
};

/// Shown in the navbar: `SPESA_VERSION` set at build time by tools/version.sh
/// (GitHub Actions, tools/deploy-rpi.sh), otherwise the `version` in Cargo.toml.
const VERSION: &str = match option_env!("SPESA_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Server-Sent Events endpoint notifying database changes.
pub const EVENTS_URL: &str = "/api/events";
const MAX_SUGGESTIONS: usize = 15;
/// How long the "Annulla" notice stays after tapping a row.
const UNDO_TIME: Duration = Duration::from_secs(5);
/// How long a row must be pressed to rename the product.
const LONG_PRESS: Duration = Duration::from_millis(500);

/// Sets Bootstrap's `data-bs-theme` on `<html>` from the phone's light/dark
/// setting, and follows it when it changes (e.g. automatically at sunset).
const THEME_SCRIPT: &str = "(function(){var m=window.matchMedia('(prefers-color-scheme: dark)');\
function set(){document.documentElement.setAttribute('data-bs-theme',m.matches?'dark':'light')}\
set();m.addEventListener('change',set)})()";

/// The color of an area as shown: as it is on a light background, lighter on a
/// dark one (`--cat-mix` in style/main.css), so that dark blues stay readable.
fn shown_color(color: &str) -> String {
    format!("color-mix(in srgb, {color} var(--cat-mix, 100%), white)")
}

/// HTML document around the app.
pub fn shell(options: LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="it">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                // "Add to Home screen": opens like an app, full screen (see public/)
                <link rel="manifest" href="/manifest.webmanifest"/>
                <link rel="icon" href="/icon.svg" type="image/svg+xml"/>
                <link rel="apple-touch-icon" href="/apple-touch-icon.png"/>
                <meta name="theme-color" content="#212529"/>
                <meta name="mobile-web-app-capable" content="yes"/>
                <meta name="apple-mobile-web-app-capable" content="yes"/>
                <meta name="apple-mobile-web-app-title" content="Spesa"/>
                <meta name="apple-mobile-web-app-status-bar-style" content="black"/>
                // light or dark like the phone, before anything is drawn (no flash)
                <meta name="color-scheme" content="light dark"/>
                <script inner_html=THEME_SCRIPT></script>
                <link
                    rel="stylesheet"
                    href="https://cdn.jsdelivr.net/npm/bootstrap@5.3.3/dist/css/bootstrap.min.css"
                    integrity="sha384-QWTKZyjpPEjISv5WaRU9OFeRpok6YctnYmDr5pNlyT2bRjXh0JMhjY6hW+ALEwIH"
                    crossorigin="anonymous"
                />
                <AutoReload options=options.clone()/>
                <HydrationScripts options/>
                <MetaTags/>
            </head>
            <body>
                <App/>
            </body>
        </html>
    }
}

// ---------------------------------------------------------------------------
// Shared state

/// App-wide state, available to every component through the context.
#[derive(Clone, Copy)]
struct Ctx {
    /// Catalog + list, reloaded whenever `refresh` changes.
    state: Resource<Result<State, ServerFnError>>,
    refresh: RwSignal<u32>,
    /// Last error of a server call, shown under the navbar.
    error: RwSignal<Option<String>>,
    /// Last tap on a row that can be undone, shown at the bottom for [`UNDO_TIME`].
    undo: RwSignal<Option<Undo>>,
    /// Visual effects playing above the page (see [`Effects`]).
    fx: RwSignal<Vec<Fx>>,
    /// A product was just taken (or put on hold) here: if that closes the shopping,
    /// it is celebrated.
    just_taken: StoredValue<bool>,
    /// Shoppings closed when last seen (`State::sessions`): when it grows, the
    /// shopping was just finished.
    seen_sessions: StoredValue<Option<i64>>,
    /// Products taken on `/spesa2` whose row is still fading out (see [`LEAVE_TIME`]):
    /// they stay in the list until then, so that the next row does not take their
    /// place while they are still visible.
    leaving: RwSignal<Vec<Product>>,
    /// The shop this phone is shopping in (kept in the browser, see [`stored_shop`]).
    shop: RwSignal<Option<i64>>,
}

/// Where the browser keeps the chosen shop.
#[cfg(feature = "hydrate")]
const SHOP_KEY: &str = "spesa-negozio";

/// The shop chosen on this phone, if any.
#[cfg(feature = "hydrate")]
fn stored_shop() -> Option<i64> {
    let storage = web_sys::window()?.local_storage().ok()??;
    storage.get_item(SHOP_KEY).ok()??.parse().ok()
}

#[cfg(not(feature = "hydrate"))]
fn stored_shop() -> Option<i64> {
    None
}

/// Remembers the chosen shop on this phone (if the browser allows it).
fn store_shop(shop: Option<i64>) {
    #[cfg(feature = "hydrate")]
    if let Some(Ok(Some(storage))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = match shop {
            Some(id) => storage.set_item(SHOP_KEY, &id.to_string()),
            None => storage.remove_item(SHOP_KEY),
        };
    }
    #[cfg(not(feature = "hydrate"))]
    let _ = shop;
}

/// A visual effect, drawn above the page by [`Effects`] and removed when it ends.
#[derive(Clone)]
struct Fx {
    id: u64,
    kind: FxKind,
}

#[derive(Clone)]
enum FxKind {
    /// A burst of confetti around `rect` (a product taken on `/spesa2`).
    Burst { rect: Rect },
    /// The last product was taken: confetti everywhere and "Spesa finita!".
    ShoppingDone,
}

/// Position and size on the screen, in CSS pixels.
#[derive(Clone, Copy)]
struct Rect {
    top: f64,
    left: f64,
    width: f64,
    height: f64,
}

/// How long the burst of confetti lasts.
const FX_BURST: Duration = Duration::from_millis(700);
/// How long the row of a taken product takes to leave: it turns green, fades out
/// sideways, then its space closes (`row-leave` in main.css, a bit shorter).
const LEAVE_TIME: Duration = Duration::from_millis(750);
/// How long the "Spesa finita!" celebration lasts.
const FX_DONE: Duration = Duration::from_millis(3000);

/// Where `form` is on the screen (in the browser; on the server there is no screen).
#[cfg(feature = "hydrate")]
fn screen_rect(form: NodeRef<leptos::html::Form>) -> Option<Rect> {
    let r = form.get_untracked()?.get_bounding_client_rect();
    Some(Rect { top: r.top(), left: r.left(), width: r.width(), height: r.height() })
}

#[cfg(not(feature = "hydrate"))]
fn screen_rect(_form: NodeRef<leptos::html::Form>) -> Option<Rect> {
    None
}

/// A short vibration, where the phone allows it (Android; not iPhone).
///
/// No browser on iOS has `navigator.vibrate`: calling it there throws a JavaScript
/// exception that stops the whole tap handler, so it is looked for first.
fn buzz() {
    #[cfg(feature = "hydrate")]
    if let Some(window) = web_sys::window() {
        let navigator = window.navigator();
        if web_sys::js_sys::Reflect::has(&navigator, &"vibrate".into()).unwrap_or(false) {
            let _ = navigator.vibrate_with_duration(25);
        }
    }
}

/// What the "Annulla" notice undoes.
#[derive(Clone)]
struct Undo {
    /// "Preso: Latte"
    text: String,
    action: UndoAction,
    /// `done` of the row that was tapped: shown again when undone.
    row: RwSignal<bool>,
    /// Tells notices apart, so that an old timer does not hide a newer notice.
    serial: u64,
}

#[derive(Clone)]
enum UndoAction {
    /// Undo "taken".
    Restore(i64),
    /// Undo "put back on the list".
    Unlist(i64),
    /// Undo "put back" from "Tolti di recente".
    Take(i64),
    /// Undo "non ora".
    Unpostpone(i64),
    /// Undo "accantona".
    Unhold(i64),
    /// Undo "back from hold".
    Hold(i64),
    /// Undo "tutti in lista": the products actually put on the list.
    UnlistAll(Vec<i64>),
}

impl Ctx {
    fn loaded(&self) -> State {
        self.state.get().and_then(Result::ok).unwrap_or_default()
    }

    /// The sequence of areas the list follows: the one of the current shop, or the
    /// areas as they were created.
    fn area_order(&self) -> Vec<i64> {
        match self.current_shop() {
            Some(shop) => shop.order,
            None => self.loaded().areas.into_iter().map(|(id, _)| id).collect(),
        }
    }

    /// The shop whose sequence the list follows; `None` if none was
    /// chosen on this phone or it no longer exists.
    fn current_shop(&self) -> Option<Shop> {
        let id = self.shop.get()?;
        self.loaded().shops.into_iter().find(|s| s.id == id)
    }

    /// Shows the "Annulla" notice for the tap on `row` just done.
    fn offer_undo(self, text: String, action: UndoAction, row: RwSignal<bool>) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        self.undo.set(Some(Undo { text, action, row, serial }));
        set_timeout(
            move || {
                if self.undo.with_untracked(|u| u.as_ref().is_some_and(|u| u.serial == serial)) {
                    self.undo.set(None);
                }
            },
            UNDO_TIME,
        );
    }

    /// Plays a visual effect for `duration`.
    fn play(self, kind: FxKind, duration: Duration) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.fx.update(|fx| fx.push(Fx { id, kind }));
        set_timeout(move || self.fx.update(|fx| fx.retain(|f| f.id != id)), duration);
    }

    /// Undoes the tap of the notice.
    fn undo(self) {
        let Some(undo) = self.undo.get_untracked() else { return };
        self.undo.set(None);
        // the row may be gone already (the state was reloaded): then it comes back with the data
        let _ = undo.row.try_set(false);
        if let UndoAction::Restore(id) = undo.action {
            self.leaving.update(|l| l.retain(|p| p.id != id));
        }
        match undo.action {
            UndoAction::Restore(id) => self.mutate(restore_product(id)),
            UndoAction::Unlist(id) => self.mutate(unlist_product(id)),
            UndoAction::Take(id) => self.mutate(take_product(id)),
            UndoAction::Unpostpone(id) => self.mutate(unpostpone_product(id)),
            UndoAction::Unhold(id) => self.mutate(unhold_product(id)),
            UndoAction::Hold(id) => self.mutate(hold_product(id)),
            UndoAction::UnlistAll(ids) => self.mutate(unlist_all(ids)),
        }
    }

    /// Runs a server call, then reloads the state.
    fn mutate(self, call: impl Future<Output = Result<(), ServerFnError>> + 'static) {
        spawn_local(async move {
            // the server's own message ("Esiste già...") without "error running server function"
            self.error.set(call.await.err().map(|e| match e {
                ServerFnError::ServerError(msg) => msg,
                e => e.to_string(),
            }));
            self.refresh.update(|n| *n += 1);
        });
    }
}

fn ctx() -> Ctx {
    expect_context()
}

// ---------------------------------------------------------------------------
// App and pages

#[component]
pub fn App() -> impl IntoView {
    provide_meta_context();
    let refresh = RwSignal::new(0u32);
    let state = Resource::new(move || refresh.get(), |_| get_state());
    let shop = RwSignal::new(None);
    provide_context(Ctx {
        state,
        refresh,
        error: RwSignal::new(None),
        undo: RwSignal::new(None),
        fx: RwSignal::new(Vec::new()),
        just_taken: StoredValue::new(false),
        seen_sessions: StoredValue::new(None),
        leaving: RwSignal::new(Vec::new()),
        shop,
    });
    // after the hydration: the server does not know the shop of this phone
    Effect::new(move |_| shop.set(stored_shop()));
    // Effects run only in the browser: reload whenever the database changes.
    Effect::new(move |_| listen_db_changes(refresh));

    view! {
        <Stylesheet id="leptos" href="/pkg/spesa.css"/>
        <Title text="SpesaApp"/>
        <Router>
            <Routes fallback=|| view! { <p class="m-3">"Pagina non trovata"</p> }>
                <Route path=path!("/spesa") view=CatalogPage/>
                <Route path=path!("/spesa2") view=ListPage/>
                <Route path=path!("/registro") view=LogPage/>
                <Route path=path!("/aree") view=areas::AreasPage/>
            </Routes>
        </Router>
        <UndoNotice/>
        <Effects/>
    }
}

/// Layer above the page where the visual effects play. Only decoration: it does
/// not take taps (`pointer-events: none`) and screen readers skip it.
#[component]
fn Effects() -> impl IntoView {
    let ctx = ctx();
    view! {
        <div class="fx-layer" aria-hidden="true">
            <For each=move || ctx.fx.get() key=|f| f.id children=|f| fx_view(f.kind)/>
        </div>
    }
}

/// Colors of the confetti.
const CONFETTI: [&str; 6] = ["#198754", "#ffc107", "#0d6efd", "#dc3545", "#6f42c1", "#20c997"];

fn fx_view(kind: FxKind) -> AnyView {
    match kind {
        FxKind::Burst { rect } => {
            let (cx, cy) = (rect.left + rect.width / 2.0, rect.top + rect.height / 2.0);
            // spread evenly around the tap: golden angle, three distances
            let burst = (0..14)
                .map(|i| {
                    let style = format!(
                        "--a:{:.0}deg;--d:{}px;background:{}",
                        f64::from(i) * 137.5,
                        38 + 14 * (i % 3),
                        CONFETTI[i as usize % CONFETTI.len()],
                    );
                    view! { <span style=style></span> }
                })
                .collect_view();
            view! {
                <div class="fx-burst" style:top=format!("{cy}px") style:left=format!("{cx}px")>
                    {burst}
                </div>
            }
            .into_any()
        }
        FxKind::ShoppingDone => {
            let confetti = (0..70)
                .map(|i| {
                    let style = format!(
                        "left:{:.1}%;--t:{:.2}s;--w:{:.2}s;--r:{}deg;background:{}",
                        (f64::from(i) * 61.8) % 100.0,
                        1.6 + f64::from(i % 7) * 0.18,
                        f64::from(i % 10) * 0.06,
                        (i * 47) % 360,
                        CONFETTI[i as usize % CONFETTI.len()],
                    );
                    view! { <span class="fx-confetti" style=style></span> }
                })
                .collect_view();
            view! {
                {confetti}
                <div class="fx-done">"Spesa finita! 🎉"</div>
            }
            .into_any()
        }
    }
}

/// "Preso: Latte · Annulla", at the bottom of the screen after tapping a row.
#[component]
fn UndoNotice() -> impl IntoView {
    let ctx = ctx();
    move || {
        ctx.undo.get().map(|u| {
            view! {
                <div class="undo-notice" role="status">
                    <span class="undo-text">{u.text}</span>
                    <button class="btn btn-link undo-btn" type="button" on:click=move |_| ctx.undo()>
                        "Annulla"
                    </button>
                </div>
            }
        })
    }
}

/// Bumps `refresh` at every database change notified by the server.
///
/// The browser reconnects by itself if the connection drops (server restart,
/// phone waking up...): changes may have been missed meanwhile, so the data
/// is reloaded after every reconnection too.
///
/// The connection is closed when the page is left: the browser may keep the page for
/// the "back" button, connection included, and it opens at most 6 to a site. After six
/// pages the next one would wait forever.
#[cfg(feature = "hydrate")]
fn listen_db_changes(refresh: RwSignal<u32>) {
    use std::cell::RefCell;
    use std::rc::Rc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let source = Rc::new(RefCell::new(open_db_changes(refresh)));
    let left = source.clone();
    let on_leave = Closure::<dyn Fn(web_sys::Event)>::new(move |_| {
        if let Some(source) = left.take() {
            source.close();
        }
    });
    // also at the first opening: then the connection is already there
    let on_show = Closure::<dyn Fn(web_sys::Event)>::new(move |_| {
        if source.borrow().is_none() {
            *source.borrow_mut() = open_db_changes(refresh);
            refresh.update(|n| *n += 1);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("pagehide", on_leave.as_ref().unchecked_ref());
        let _ = window.add_event_listener_with_callback("pageshow", on_show.as_ref().unchecked_ref());
    }
    // The page lives as long as the app: keep the callbacks forever.
    on_leave.forget();
    on_show.forget();
}

#[cfg(feature = "hydrate")]
fn open_db_changes(refresh: RwSignal<u32>) -> Option<web_sys::EventSource> {
    use std::cell::Cell;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let source = web_sys::EventSource::new(EVENTS_URL).ok()?;
    let reload = move || refresh.update(|n| *n += 1);

    let on_change = Closure::<dyn Fn(web_sys::Event)>::new(move |_| reload());
    let _ = source.add_event_listener_with_callback("db", on_change.as_ref().unchecked_ref());

    let first_open = Cell::new(true);
    let on_open = Closure::<dyn Fn(web_sys::Event)>::new(move |_| {
        if !first_open.replace(false) {
            reload();
        }
    });
    source.set_onopen(Some(on_open.as_ref().unchecked_ref()));

    on_change.forget();
    on_open.forget();
    Some(source)
}

#[cfg(not(feature = "hydrate"))]
fn listen_db_changes(_refresh: RwSignal<u32>) {}

fn loading() -> impl IntoView {
    view! { <p class="m-3 text-muted">"Caricamento…"</p> }
}

/// `/spesa`: products not on the list (bought more than once), to put back on it.
#[component]
fn CatalogPage() -> impl IntoView {
    let ctx = ctx();
    let suggested = move || ctx.loaded().suggested;
    // "Tutti in lista" tapped: the section is hidden until the state is reloaded
    // (then the products are on the list, no longer suggested) or it is undone
    let all_added = RwSignal::new(false);
    let add_all = move |_| {
        let ids: Vec<i64> = suggested().iter().map(|s| s.product.id).collect();
        all_added.set(true);
        spawn_local(async move {
            match put_back_all(ids).await {
                Ok(added) => {
                    ctx.error.set(None);
                    let text = match added.len() {
                        1 => "In lista: 1 prodotto".to_string(),
                        n => format!("In lista: {n} prodotti"),
                    };
                    ctx.offer_undo(text, UndoAction::UnlistAll(added), all_added);
                }
                Err(e) => {
                    all_added.set(false);
                    ctx.error.set(Some(e.to_string()));
                }
            }
            ctx.refresh.update(|n| *n += 1);
        });
    };
    // new data (this tap's or another device's): the section shows what is
    // still suggested
    Effect::new(move |_| {
        ctx.state.track();
        all_added.set(false);
    });
    // the suggested products are shown only once, at the top
    let rows = move || {
        let state = ctx.loaded();
        let shown_above: Vec<i64> = state.suggested.iter().map(|s| s.product.id).collect();
        state
            .catalog
            .into_iter()
            .filter(|p| p.count > 1 && !shown_above.contains(&p.id))
            .collect::<Vec<_>>()
    };
    view! {
        <Header link="/spesa2"/>
        <NewProductForm/>
        <hr/>
        <Transition fallback=loading>
            <div class:d-none=all_added>
                {move || {
                    (!suggested().is_empty())
                        .then(|| {
                            view! {
                                <div class="section-head">
                                    <h2 class="section-title">"Da ricomprare"</h2>
                                    {(suggested().len() > 1)
                                        .then(|| {
                                            view! {
                                                <button
                                                    class="btn btn-sm btn-outline-primary btn-add-all"
                                                    type="button"
                                                    on:click=add_all
                                                >
                                                    "Tutti in lista"
                                                </button>
                                            }
                                        })}
                                </div>
                            }
                        })
                }}
                <For
                    each=suggested
                    key=|s| s.clone()
                    children=|s| view! { <SuggestedRow suggested=s/> }
                />
            </div>
            {move || {
                (!suggested().is_empty())
                    .then(|| view! { <h2 class="section-title">"Altri prodotti"</h2> })
            }}
            <For each=rows key=|p| p.clone() children=|p| view! { <CatalogRow product=p/> }/>
        </Transition>
    }
}

/// A product it is time to buy again: tapping the row puts it on the list,
/// the cross hides it until its next due time ("non ora").
#[component]
fn SuggestedRow(suggested: Suggested) -> impl IntoView {
    let ctx = ctx();
    let Suggested { product, every_days, days_ago } = suggested;
    let done = RwSignal::new(false);
    let (id, name, area) = (product.id, product.name.clone(), product.area);
    let add = {
        let name = name.clone();
        move |ev: SubmitEvent| {
            ev.prevent_default();
            done.set(true);
            ctx.mutate(put_back(id, name.clone()));
            ctx.offer_undo(format!("In lista: {name}"), UndoAction::Unlist(id), done);
        }
    };
    let later = {
        let name = name.clone();
        move |_| {
            done.set(true);
            ctx.mutate(postpone_product(id, every_days));
            ctx.offer_undo(format!("Non ora: {name}"), UndoAction::Unpostpone(id), done);
        }
    };
    let detail = format!("{} · ultima volta {}", describe_every(every_days), describe_ago(days_ago));
    view! {
        <form class="input-group input-group-sm row-item suggested" class:d-none=done on:submit=add>
            <RowName id name area title="Metti in lista" detail/>
            <button
                class="btn btn-outline-secondary btn-icon btn-later"
                type="button"
                title="Non ora"
                on:click=later
            >
                <IconClose/>
            </button>
        </form>
    }
}

/// `/spesa2`: the shopping list, grouped and colored by area.
#[component]
fn ListPage() -> impl IntoView {
    let ctx = ctx();
    // the list, plus the rows still leaving, where they were (same order as the server);
    // derived (not a memo): it is read inside the <Transition/>, by the rows too
    let rows = Signal::derive(move || {
        let mut list = ctx.loaded().list;
        for p in ctx.leaving.get() {
            if !list.iter().any(|q| q.id == p.id) {
                list.push(p);
            }
        }
        sort_list(&mut list, &ctx.area_order());
        list
    });
    // a shopping was closed by a product taken or put on hold here (`State::sessions` grew):
    // celebrate once the last row is gone. Not when it is closed elsewhere. The
    // products on hold come back on the list at the same time.
    Effect::new(move |_| {
        let leaving = ctx.leaving.get();
        let Some(Ok(state)) = ctx.state.get() else { return };
        match ctx.seen_sessions.get_value() {
            None => ctx.seen_sessions.set_value(Some(state.sessions)),
            Some(seen) if state.sessions > seen => {
                if leaving.is_empty() {
                    ctx.seen_sessions.set_value(Some(state.sessions));
                    if ctx.just_taken.get_value() {
                        ctx.just_taken.set_value(false);
                        ctx.play(FxKind::ShoppingDone, FX_DONE);
                    }
                }
            }
            Some(_) => {
                // still products to take (besides the rows leaving): not the last one
                if state.list.iter().any(|p| !leaving.iter().any(|l| l.id == p.id)) {
                    ctx.just_taken.set_value(false);
                }
            }
        }
    });
    view! {
        <Header link="/spesa"/>
        <NewProductForm/>
        <hr/>
        <Transition fallback=loading>
            <ShopChoice/>
            // keyed by the product only: when other rows come or go, a row is kept
            // (with a rename in progress) and only its group gap changes
            <For
                each=move || rows.get()
                key=|p| p.clone()
                children=move |p| view! { <ListRow product=p list=rows/> }
            />
            <HeldSection/>
            <RemovedSection/>
        </Transition>
        <a class="log-link" href="/aree">"Aree e negozi ›"</a>
        <a class="log-link" href="/registro">"Registro della lista ›"</a>
    }
}

/// The shop this phone is in: the list follows its sequence of areas. Nothing to
/// choose until a shop is added on `/aree`.
#[component]
fn ShopChoice() -> impl IntoView {
    let ctx = ctx();
    let choose = move |ev| {
        let shop = event_target_value(&ev).parse().ok();
        store_shop(shop);
        ctx.shop.set(shop);
    };
    let current = move || ctx.current_shop().map(|s| s.id);
    move || {
        let shops = ctx.loaded().shops;
        (!shops.is_empty()).then(|| view! {
            <select class="form-select form-select-sm shop-choice" aria-label="Negozio" on:change=choose>
                <option value="" prop:selected=move || current().is_none()>"Nessun negozio"</option>
                {shops.into_iter().map(|s| view! {
                    <option value=s.id.to_string() prop:selected=move || current() == Some(s.id)>{s.name}</option>
                }).collect_view()}
            </select>
        })
    }
}

/// `/registro`: what happened to the list in the last month (put on it, taken,
/// taken off), newest first, and from where (app, Alexa...).
#[component]
fn LogPage() -> impl IntoView {
    let ctx = ctx();
    // reloaded with the list, whenever the database changes
    let log = Resource::new(move || ctx.refresh.get(), |_| get_log());
    let rows = move || log.get().and_then(Result::ok).unwrap_or_default();
    view! {
        <Header link="/spesa2"/>
        <h2 class="section-title">"Registro della lista · ultimi 30 giorni"</h2>
        <Transition fallback=loading>
            {move || rows().is_empty().then(|| view! { <p class="m-2 log-empty">"Ancora niente."</p> })}
            <table class="table table-sm log">
                <tbody>
                    <For each=rows key=|e| e.id children=|e| {
                        let class = format!("log-{}", e.action.replace(' ', "-"));
                        view! {
                        <tr class=class>
                            <td class="when">{e.when}</td>
                            <td class="product">{e.product}</td>
                            <td class="action">{e.action} <span class="source">" · " {e.source}</span></td>
                        </tr>
                        }
                    }/>
                </tbody>
            </table>
        </Transition>
        <a class="log-link" href="/spesa2">"‹ Torna alla lista"</a>
    }
}

// ---------------------------------------------------------------------------
// Components

/// Navbar (the title links to the other page) and error banner.
#[component]
fn Header(link: &'static str) -> impl IntoView {
    let ctx = ctx();
    let count = move || ctx.state.get().map(|s| s.map_or(0, |s| s.list.len()));
    let error = move || {
        ctx.error.get().or_else(|| {
            ctx.state.get().and_then(|s| s.err()).map(|e| e.to_string())
        })
    };
    let problems = move || ctx.state.get().and_then(|s| s.ok()).map(|s| s.problems).unwrap_or_default();
    view! {
        <nav class="navbar navbar-dark bg-dark">
            <div class="container-fluid">
                <a class="navbar-brand" href=link>
                    "SpesaApp - v " {VERSION} " - "
                    <Transition fallback=|| "…">{count}</Transition>
                    " elements"
                </a>
            </div>
        </nav>
        <Transition fallback=|| ()>
            {move || error().map(|e| view! {
                <div class="alert alert-danger m-1 py-1" on:click=move |_| ctx.error.set(None)>
                    {e}
                </div>
            })}
            {move || problems().into_iter().map(|p| view! {
                <div class="alert alert-warning m-1 py-1">"⚠️ " {p}</div>
            }).collect_view()}
        </Transition>
    }
}

/// Adds a product (new or from the catalog) to the shopping list.
#[component]
fn NewProductForm() -> impl IntoView {
    let ctx = ctx();
    let name = RwSignal::new(String::new());
    let area = RwSignal::new(None::<i64>);

    // This form is not inside a <Transition/>, where reading the state resource
    // is a hydration hazard (Leptos warns about it). An effect, which may read it,
    // copies the catalog and the areas into plain signals; effects run only in the browser,
    // and the suggestions are empty anyway while the page is rendered.
    let catalog = RwSignal::new(Vec::<Product>::new());
    let areas = RwSignal::new(Vec::<(i64, String)>::new());
    Effect::new(move |_| {
        if let Some(Ok(state)) = ctx.state.get() {
            catalog.set(state.catalog);
            if areas.with_untracked(|a| *a != state.areas) {
                areas.set(state.areas);
            }
        }
    });
    let suggestions = Signal::derive(move || {
        let query = name.get();
        catalog.with(|catalog| {
            suggest_products(catalog, &query, MAX_SUGGESTIONS)
                .into_iter()
                .map(|p| Suggestion {
                    label: p.name.clone(),
                    hint: areas.with(|areas| {
                        let name = areas.iter().find(|(id, _)| Some(*id) == p.area);
                        name.map(|(_, name)| name.clone()).unwrap_or_default()
                    }),
                    area: p.area,
                })
                .collect()
        })
    });
    let select = Callback::new(move |s: Suggestion| {
        name.set(s.label);
        area.set(s.area);
    });
    let submit = move |ev: SubmitEvent| {
        ev.prevent_default();
        let product = name.get_untracked();
        if product.trim().is_empty() {
            return;
        }
        name.set(String::new());
        ctx.mutate(add_product(product, area.get_untracked()));
        area.set(None);
    };

    view! {
        <form class="input-group my-3 px-1" on:submit=submit>
            <button class="btn btn-warning btn-add" type="submit" title="Aggiungi">
                <IconPlus/>
            </button>
            <Autocomplete
                value=name
                suggestions
                on_select=select
                class="form-control"
                placeholder="Prodotto"
            />
            // nothing chosen: a new product goes to "Varie", the others keep their area
            <AreaSelect value=area areas=areas none="Area"/>
        </form>
    }
}

/// A catalog product: tapping the row puts it back on the list.
#[component]
fn CatalogRow(product: Product) -> impl IntoView {
    let ctx = ctx();
    let id = product.id;
    let done = RwSignal::new(false);
    let name = product.name;
    let label = name.clone();
    let submit = move |ev: SubmitEvent| {
        ev.prevent_default();
        done.set(true);
        ctx.mutate(put_back(id, name.clone()));
        ctx.offer_undo(format!("In lista: {name}"), UndoAction::Unlist(id), done);
    };

    view! {
        <form class="input-group input-group-sm row-item" class:d-none=done on:submit=submit>
            <RowName id name=label area=product.area title="Rimetti in lista"/>
        </form>
    }
}

/// A product on the shopping list: tap the row when taken.
#[component]
fn ListRow(product: Product, list: Signal<Vec<Product>>) -> impl IntoView {
    let ctx = ctx();
    let id = product.id;
    let done = RwSignal::new(false);
    let area = product.area;
    let color = area_color(area);
    let form = NodeRef::<leptos::html::Form>::new();
    let leaving = move || ctx.leaving.with(|l| l.iter().any(|p| p.id == id));
    // height of the row, for the closing of its space at the end of the fade
    let height = RwSignal::new(String::new());
    let take = {
        let product = product.clone();
        move |ev: SubmitEvent| {
            ev.prevent_default();
            if leaving() {
                return; // already taken, still fading out
            }
            if let Some(rect) = screen_rect(form) {
                height.set(format!("{}px", rect.height));
                ctx.play(FxKind::Burst { rect }, FX_BURST);
            }
            buzz();
            // the row stays in the list until it has faded out, then leaves it
            ctx.leaving.update(|l| l.push(product.clone()));
            set_timeout(move || ctx.leaving.update(|l| l.retain(|p| p.id != id)), LEAVE_TIME);
            // after the fade the row stays hidden until the reloaded list drops it
            // (a slow server must not show it again); "Annulla" shows it again
            done.set(true);
            ctx.just_taken.set_value(true);
            ctx.mutate(take_product(id));
            ctx.offer_undo(format!("Preso: {}", product.name), UndoAction::Restore(id), done);
        }
    };
    // "accantona" (from the long press): out of this shopping, back when it is over
    let hold = Callback::new({
        let name = product.name.clone();
        move |()| {
            ctx.just_taken.set_value(true); // the last one put on hold also closes the shopping
            ctx.mutate(hold_product(id));
            ctx.offer_undo(format!("Accantonato: {name}"), UndoAction::Unhold(id), done);
        }
    });
    let name = product.name;
    view! {
        // space before a new area: it opens and closes smoothly
        <div class="group-gap" class:open=move || list.with(|l| starts_group(l, id))></div>
        <form
            node_ref=form
            class="input-group input-group-sm row-item"
            class:leaving=leaving
            class:d-none=move || done.get() && !leaving()
            style:--row-height=height
            on:submit=take
        >
            <RowName id name area title="Preso" bold=true color=color on_hold=hold/>
        </form>
    }
}

/// "Accantonati": products kept out of the current shopping; they come back on
/// the list when it is over. Tapping one puts it back now.
#[component]
fn HeldSection() -> impl IntoView {
    let ctx = ctx();
    let rows = move || {
        let mut held = ctx.loaded().held;
        sort_list(&mut held, &ctx.area_order());
        held
    };
    view! {
        {move || {
            (!rows().is_empty()).then(|| view! {
                <h2 class="section-title">"Accantonati · alla prossima spesa"</h2>
            })
        }}
        <For each=rows key=|p| p.clone() children=|p| view! { <HeldRow product=p/> }/>
    }
}

/// A product on hold: tapping it puts it back into the current shopping.
#[component]
fn HeldRow(product: Product) -> impl IntoView {
    let ctx = ctx();
    let id = product.id;
    let done = RwSignal::new(false);
    let name = product.name.clone();
    let submit = move |ev: SubmitEvent| {
        ev.prevent_default();
        done.set(true);
        ctx.mutate(unhold_product(id));
        ctx.offer_undo(format!("Di nuovo nella spesa: {name}"), UndoAction::Hold(id), done);
    };
    view! {
        <form class="input-group input-group-sm row-item held" class:d-none=done on:submit=submit>
            <button
                class="form-control name row-btn"
                type="submit"
                title="Rimetti nella spesa di adesso"
                style:color=shown_color(area_color(product.area))
            >
                {product.name}
            </button>
        </form>
    }
}

/// "Tolti di recente": products just taken off the list, to spot and undo mistakes.
#[component]
fn RemovedSection() -> impl IntoView {
    let ctx = ctx();
    let rows = move || ctx.loaded().removed;
    view! {
        {move || {
            (!rows().is_empty()).then(|| view! { <h2 class="section-title">"Tolti di recente"</h2> })
        }}
        <For each=rows key=|r| r.clone() children=|r| view! { <RemovedRow removed=r/> }/>
    }
}

/// A product recently taken: tapping the row puts it back on the list.
#[component]
fn RemovedRow(removed: Removed) -> impl IntoView {
    let ctx = ctx();
    let id = removed.product.id;
    let done = RwSignal::new(false);
    let name = removed.product.name.clone();
    let submit = move |ev: SubmitEvent| {
        ev.prevent_default();
        done.set(true);
        ctx.mutate(restore_product(id));
        ctx.offer_undo(format!("Di nuovo in lista: {name}"), UndoAction::Take(id), done);
    };
    view! {
        <form class="input-group input-group-sm row-item removed" class:d-none=done on:submit=submit>
            <button class="form-control name row-btn" type="submit" title="Rimetti in lista">
                {removed.product.name}
            </button>
            {(!removed.when.is_empty())
                .then(|| view! { <span class="input-group-text when">{removed.when}</span> })}
        </form>
    }
}

/// Name of the product in a row: a button that submits the row's form (the tap),
/// and, after a long press, a text field to rename the product and the choice of
/// its area (Enter or ✓ saves, Esc or ✕ cancels). Scrolling cancels the long press.
#[component]
fn RowName(
    id: i64,
    name: String,
    area: Option<i64>,
    title: &'static str,
    /// Second line in small type ("Da ricomprare": how often, when).
    #[prop(optional)]
    detail: Option<String>,
    #[prop(optional)] bold: bool,
    #[prop(optional)] color: Option<&'static str>,
    /// Shows ⏸ ("accantona") next to ✓ and ✕ (shopping list only).
    #[prop(optional)]
    on_hold: Option<Callback<()>>,
) -> impl IntoView {
    let ctx = ctx();
    let editing = RwSignal::new(false);
    let draft = RwSignal::new(name.clone());
    let draft_area = RwSignal::new(area);
    let areas = Signal::derive(move || ctx.loaded().areas);
    // dragging the name to the right puts the product on hold, like ⏸
    let press = RowGesture::new(
        {
            let name = name.clone();
            move || {
                draft.set(name.clone());
                draft_area.set(area);
                editing.set(true);
            }
        },
        on_hold,
    );
    let drag = press.drag;
    let dragging = Signal::derive(move || drag.get() > 0);
    let swipe_ready = Signal::derive(move || drag.get() >= RowGesture::SWIPE_DONE);
    let shift = Signal::derive(move || (drag.get() > 0).then(|| format!("translateX({}px)", drag.get())));
    let save = {
        let name = name.clone();
        move || {
            editing.set(false);
            let new = draft.get_untracked();
            let new_name = (!new.trim().is_empty() && new.trim() != name).then_some(new);
            let new_area = draft_area.get_untracked().filter(|a| Some(*a) != area);
            if new_name.is_some() || new_area.is_some() {
                ctx.mutate(async move {
                    if let Some(name) = new_name {
                        rename_product(id, name).await?;
                    }
                    if let Some(area) = new_area {
                        set_product_area(id, area).await?;
                    }
                    Ok(())
                });
            }
        }
    };
    let input = NodeRef::<leptos::html::Input>::new();
    // the cursor goes where the finger is lifted: that is where one edits on a phone
    Effect::new(move |_| {
        if let Some(el) = input.get() {
            let _ = el.focus();
        }
    });

    view! {
        <Show
            when=move || editing.get()
            fallback=move || {
                let detail = detail.clone();
                view! {
                    <button
                        class="form-control name row-btn"
                        class:fw-bold=bold
                        type="submit"
                        title=title
                        style:color=color.map(shown_color)
                        class:dragging=dragging
                        class:swipe-ready=swipe_ready
                        style:transform=shift
                        on:pointerdown=move |ev| press.down(&ev)
                        on:pointermove=move |ev| press.moved(&ev)
                        on:pointerup=move |_| press.up()
                        on:pointercancel=move |_| press.cancel()
                        on:lostpointercapture=move |_| press.lost()
                        on:contextmenu=move |ev: MouseEvent| ev.prevent_default()
                        on:click=move |ev| press.click(&ev)
                    >
                        {name.clone()}
                        {detail.map(|d| view! { <small class="freq">{d}</small> })}
                    </button>
                }
            }
        >
            <input
                node_ref=input
                class="form-control name-edit"
                type="text"
                aria-label="Nuovo nome"
                prop:value=draft
                on:input=move |ev| draft.set(event_target_value(&ev))
                on:keydown={
                    let save = save.clone();
                    move |ev: KeyboardEvent| match ev.key().as_str() {
                        "Enter" => {
                            ev.prevent_default(); // not the form: that would "take" the product
                            save();
                        }
                        "Escape" => editing.set(false),
                        _ => {}
                    }
                }
            />
            <button class="btn btn-success btn-icon" type="button" title="Salva" on:click={
                let save = save.clone();
                move |_| save()
            }>
                <IconCheck/>
            </button>
            {on_hold.map(|hold| view! {
                <button
                    class="btn btn-outline-warning btn-icon btn-hold"
                    type="button"
                    title="Accantona: la prossima spesa"
                    on:click=move |_| {
                        editing.set(false);
                        hold.run(());
                    }
                >
                    <IconPause/>
                </button>
            })}
            <button
                class="btn btn-outline-secondary btn-icon"
                type="button"
                title="Annulla"
                on:click=move |_| editing.set(false)
            >
                <IconClose/>
            </button>
            <AreaSelect value=draft_area areas none="Senza area"/>
        </Show>
    }
}

/// Gestures on the name of a row ([`RowName`]):
/// - **tap** (finger down and up without moving): the click goes on and submits
///   the row (take, put back...): the only way to do it;
/// - **long press** ([`LONG_PRESS`] without moving): `on_long` (rename);
/// - **drag to the right**, only with `on_swipe` (shopping list): the name follows
///   the finger; released past [`RowGesture::SWIPE_DONE`] it runs `on_swipe`
///   ("accantona"), otherwise it goes back;
/// - any other movement (scrolling, short or vertical drags): nothing, and the
///   click the phone may still send afterwards is cancelled.
#[derive(Clone, Copy)]
struct RowGesture {
    on_long: Callback<()>,
    on_swipe: Option<Callback<()>>,
    timer: StoredValue<Option<TimeoutHandle>>,
    /// A button or finger is down on the name: with the mouse, `pointermove`
    /// comes even without one, and that is not a drag.
    active: StoredValue<bool>,
    start: StoredValue<(i32, i32)>,
    /// The finger moved past [`RowGesture::SLOP`]: decided, swipe or scroll.
    moved: StoredValue<bool>,
    /// Not a tap (long press done, or moved): the click is cancelled.
    not_tap: StoredValue<bool>,
    swiping: StoredValue<bool>,
    /// How far the name is dragged to the right, in CSS pixels (for the view).
    drag: RwSignal<i32>,
}

impl RowGesture {
    /// How far the finger can move and still be a tap, in CSS pixels.
    const SLOP: i32 = 10;
    /// How far to drag to the right to put the product on hold, in CSS pixels.
    const SWIPE_DONE: i32 = 90;

    fn new(on_long: impl Fn() + Send + Sync + 'static, on_swipe: Option<Callback<()>>) -> Self {
        Self {
            on_long: Callback::new(move |()| on_long()),
            on_swipe,
            timer: StoredValue::new(None),
            active: StoredValue::new(false),
            start: StoredValue::new((0, 0)),
            moved: StoredValue::new(false),
            not_tap: StoredValue::new(false),
            swiping: StoredValue::new(false),
            drag: RwSignal::new(0),
        }
    }

    fn down(self, ev: &PointerEvent) {
        if ev.button() != 0 {
            return; // right or middle mouse button
        }
        self.cancel_timer();
        // the release comes here even if the mouse is off the name by then
        #[cfg(feature = "hydrate")]
        {
            use wasm_bindgen::JsCast;
            if let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                let _ = el.set_pointer_capture(ev.pointer_id());
            }
        }
        self.active.set_value(true);
        self.moved.set_value(false);
        self.not_tap.set_value(false);
        self.swiping.set_value(false);
        self.start.set_value((ev.client_x(), ev.client_y()));
        let handle = set_timeout_with_handle(
            move || {
                self.timer.set_value(None);
                self.not_tap.set_value(true);
                self.on_long.run(());
            },
            LONG_PRESS,
        );
        self.timer.set_value(handle.ok());
    }

    fn moved(self, ev: &PointerEvent) {
        if !self.active.get_value() {
            return; // mouse passing over, no button down
        }
        let (x, y) = self.start.get_value();
        let (dx, dy) = (ev.client_x() - x, ev.client_y() - y);
        if !self.moved.get_value() && (dx.abs() > Self::SLOP || dy.abs() > Self::SLOP) {
            // decided once, at the first real movement: to the right is a swipe
            // (where possible), anything else a scroll
            self.moved.set_value(true);
            self.not_tap.set_value(true);
            self.cancel_timer();
            self.swiping.set_value(self.on_swipe.is_some() && dx > 0 && dx.abs() > dy.abs());
        }
        if self.swiping.get_value() {
            self.drag.set(dx.max(0));
        }
    }

    fn up(self) {
        self.cancel_timer();
        self.active.set_value(false);
        if !self.swiping.get_value() {
            return;
        }
        self.swiping.set_value(false);
        match self.on_swipe {
            Some(on_swipe) if self.drag.get_untracked() >= Self::SWIPE_DONE => {
                on_swipe.run(());
                // the row moves to "Accantonati" when the list is reloaded; if that
                // does not happen (error), the name comes back
                let drag = self.drag;
                set_timeout(move || { let _ = drag.try_set(0); }, Duration::from_millis(1500));
            }
            _ => self.drag.set(0),
        }
    }

    /// The browser took the gesture over (e.g. scrolling): nothing happens.
    fn cancel(self) {
        self.cancel_timer();
        self.active.set_value(false);
        self.swiping.set_value(false);
        self.drag.set(0);
    }

    /// The pointer capture went away without a release (e.g. the window lost
    /// focus mid-drag): as a cancel. After `up` it is nothing.
    fn lost(self) {
        if self.active.get_value() {
            self.cancel();
        }
    }

    fn cancel_timer(self) {
        if let Some(handle) = self.timer.try_update_value(Option::take).flatten() {
            handle.clear();
        }
    }

    /// Only a tap submits the row: not after a long press or a movement.
    fn click(self, ev: &MouseEvent) {
        if self.not_tap.get_value() {
            self.not_tap.set_value(false);
            ev.prevent_default();
        }
    }
}

/// Choice of the area of a product; `none`: what is shown while there is none.
#[component]
fn AreaSelect(
    value: RwSignal<Option<i64>>,
    #[prop(into)] areas: Signal<Vec<(i64, String)>>,
    none: &'static str,
) -> impl IntoView {
    view! {
        <select
            class="form-select area-select"
            aria-label="Area"
            on:change=move |ev| value.set(event_target_value(&ev).parse().ok())
        >
            <option value="" prop:selected=move || value.get().is_none()>{none}</option>
            {move || areas.get().into_iter().map(|(id, name)| view! {
                <option value=id.to_string() prop:selected=move || value.get() == Some(id)>{name}</option>
            }).collect_view()}
        </select>
    }
}

/// An entry of the autocompletion menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// Text shown in the menu.
    pub label: String,
    /// Secondary text shown in grey.
    pub hint: String,
    /// Area of the product.
    pub area: Option<i64>,
}

/// Text input with a dropdown of suggestions (mouse/touch and keyboard).
///
/// Must be placed in a positioned container (e.g. a Bootstrap `.input-group`).
#[component]
fn Autocomplete(
    value: RwSignal<String>,
    suggestions: Signal<Vec<Suggestion>>,
    on_select: Callback<Suggestion>,
    #[prop(into)] class: String,
    #[prop(into, optional)] placeholder: String,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let active = RwSignal::new(None::<usize>);

    let choose = move |s: Suggestion| {
        open.set(false);
        active.set(None);
        on_select.run(s);
    };
    let step = move |delta: isize| {
        let n = suggestions.get_untracked().len() as isize;
        if n == 0 {
            return;
        }
        open.set(true);
        active.update(|a| {
            let current = a.map_or(if delta > 0 { -1 } else { n }, |i| i as isize);
            *a = Some((current + delta).rem_euclid(n) as usize);
        });
    };
    let keydown = move |ev: KeyboardEvent| match ev.key().as_str() {
        "ArrowDown" => {
            ev.prevent_default();
            step(1);
        }
        "ArrowUp" => {
            ev.prevent_default();
            step(-1);
        }
        "Escape" => open.set(false),
        "Enter" => {
            let highlighted = open
                .get_untracked()
                .then(|| active.get_untracked())
                .flatten()
                .and_then(|i| suggestions.get_untracked().get(i).cloned());
            if let Some(s) = highlighted {
                ev.prevent_default();
                choose(s);
            } else {
                open.set(false);
            }
        }
        _ => {}
    };
    // Closing is delayed so that a tap on a suggestion is not lost on touch screens.
    let blur = move |_| {
        set_timeout(
            move || {
                open.try_set(false);
            },
            Duration::from_millis(200),
        )
    };

    let menu = move || {
        let items = suggestions.get();
        (open.get() && !items.is_empty()).then(|| {
            view! {
                <ul class="dropdown-menu show autocomplete-menu">
                    {items
                        .into_iter()
                        .enumerate()
                        .map(|(i, s)| {
                            let label = s.label.clone();
                            let hint = s.hint.clone();
                            view! {
                                <li>
                                    <button
                                        type="button"
                                        tabindex="-1"
                                        class="dropdown-item"
                                        class:active=move || active.get() == Some(i)
                                        on:mousedown=|ev| ev.prevent_default()
                                        on:click=move |_| choose(s.clone())
                                    >
                                        {label}
                                        <small class="hint">{hint}</small>
                                    </button>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
            }
        })
    };

    view! {
        <input
            type="text"
            class=class
            placeholder=placeholder
            autocomplete="off"
            value=value.get_untracked()
            bind:value=value
            on:input=move |_| {
                open.set(true);
                active.set(None);
            }
            on:keydown=keydown
            on:blur=blur
        />
        {menu}
    }
}
