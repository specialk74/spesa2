//! `/aree`: the areas of the shops, their sequence in each shop, and the products
//! of each area.

use std::time::Duration;

use leptos::ev::{PointerEvent, SubmitEvent};
use leptos::prelude::*;
use leptos::task::spawn_local;

use super::{Header, ctx, loading};
use crate::api::{
    delete_area, delete_shop, get_area_products, get_areas, move_area, save_area, save_shop,
    set_product_area,
};
use crate::icons::{IconCheck, IconClose, IconDown, IconGrip, IconPlus, IconUp};
use crate::model::{Areas, Shop};

/// What is open on the page: an area, or the products without one.
type Open = Option<Option<i64>>;

/// An area being dragged to another place of the sequence.
#[derive(Clone, PartialEq)]
struct Drag {
    from: usize,
    to: usize,
    /// How far its row is from its place, in CSS pixels.
    offset: f64,
    /// Center and height of every row before the drag, from the top of the page.
    rows: Vec<(f64, f64)>,
}

impl Drag {
    /// Where the finger or the mouse is: the row follows it, and goes after all the
    /// rows whose center it has passed.
    fn follow(&mut self, y: f64) {
        let others = self.rows.iter().enumerate().filter(|(i, _)| *i != self.from);
        self.to = others.filter(|(_, (center, _))| *center < y).count();
        self.offset = y - self.rows[self.from].0;
    }

    /// How far row `at` is drawn from its place: the others make room.
    fn shift(&self, at: usize) -> f64 {
        let room = self.rows[self.from].1 + ROW_GAP;
        if at == self.from {
            self.offset
        } else if self.from < at && at <= self.to {
            -room
        } else if self.to <= at && at < self.from {
            room
        } else {
            0.0
        }
    }
}

/// Space between two rows (`margin-bottom` of `.row-item`), in CSS pixels.
const ROW_GAP: f64 = 4.0;

/// Dragging the areas by their handle, with a finger or the mouse.
#[derive(Clone, Copy)]
struct Sorting {
    drag: RwSignal<Option<Drag>>,
    /// Place of the area whose handle is held, before it moves.
    held: StoredValue<Option<usize>>,
    /// Last position of the finger on the screen.
    y: StoredValue<f64>,
    timer: StoredValue<Option<IntervalHandle>>,
    /// Runs when an area is dropped, with the places it goes from and to.
    on_drop: Callback<(usize, usize)>,
}

impl Sorting {
    /// Near the top or the bottom of the screen (CSS pixels) the page scrolls.
    const EDGE: f64 = 70.0;
    const SCROLL_STEP: f64 = 8.0;

    fn new(on_drop: Callback<(usize, usize)>) -> Self {
        Self {
            drag: RwSignal::new(None),
            held: StoredValue::new(None),
            y: StoredValue::new(0.0),
            timer: StoredValue::new(None),
            on_drop,
        }
    }

    fn down(self, ev: &PointerEvent, at: usize) {
        if ev.button() != 0 {
            return; // right or middle mouse button
        }
        ev.prevent_default(); // no text selection with the mouse
        self.end();
        #[cfg(feature = "hydrate")]
        {
            use wasm_bindgen::JsCast;
            if let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                let _ = el.set_pointer_capture(ev.pointer_id());
            }
        }
        self.held.set_value(Some(at));
    }

    fn moved(self, ev: &PointerEvent) {
        let Some(at) = self.held.get_value() else { return };
        self.y.set_value(f64::from(ev.client_y()));
        if self.drag.with_untracked(Option::is_none) {
            let rows = row_places();
            if at >= rows.len() {
                return;
            }
            self.drag.set(Some(Drag { from: at, to: at, offset: 0.0, rows }));
            // the page keeps scrolling while the finger is still, near an edge
            let tick = move || {
                let by = edge_scroll(self.y.get_value());
                if by != 0.0 {
                    self.follow();
                }
            };
            self.timer.set_value(set_interval_with_handle(tick, Duration::from_millis(16)).ok());
        }
        self.follow();
    }

    fn follow(self) {
        let y = self.y.get_value() + scrolled();
        self.drag.update(|d| {
            if let Some(d) = d {
                d.follow(y);
            }
        });
    }

    fn up(self) {
        let dropped = self.drag.get_untracked();
        if let Some(d) = dropped.filter(|d| d.from != d.to) {
            self.on_drop.run((d.from, d.to));
        }
        self.end();
    }

    /// The drag is over: nothing moves (also when the phone interrupts it).
    fn end(self) {
        self.held.set_value(None);
        if let Some(timer) = self.timer.try_update_value(Option::take).flatten() {
            timer.clear();
        }
        if self.drag.with_untracked(Option::is_some) {
            self.drag.set(None);
        }
    }
}

/// How far the page is scrolled.
fn scrolled() -> f64 {
    #[cfg(feature = "hydrate")]
    return web_sys::window().and_then(|w| w.scroll_y().ok()).unwrap_or(0.0);
    #[cfg(not(feature = "hydrate"))]
    0.0
}

/// Center and height of the rows of the areas, from the top of the page.
fn row_places() -> Vec<(f64, f64)> {
    #[cfg(feature = "hydrate")]
    {
        use wasm_bindgen::JsCast;
        let found = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector_all(".row-item.area").ok());
        let Some(found) = found else { return Vec::new() };
        (0..found.length())
            .filter_map(|i| found.get(i)?.dyn_into::<web_sys::Element>().ok())
            .map(|el| {
                let r = el.get_bounding_client_rect();
                (r.top() + r.height() / 2.0 + scrolled(), r.height())
            })
            .collect()
    }
    #[cfg(not(feature = "hydrate"))]
    Vec::new()
}

/// Scrolls the page if `y` is near the top or the bottom of the screen; returns by
/// how much.
fn edge_scroll(y: f64) -> f64 {
    #[cfg(feature = "hydrate")]
    if let Some(w) = web_sys::window() {
        let height = w.inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(f64::MAX);
        let by = if y < Sorting::EDGE {
            -Sorting::SCROLL_STEP
        } else if y > height - Sorting::EDGE {
            Sorting::SCROLL_STEP
        } else {
            0.0
        };
        if by != 0.0 {
            // at once: Bootstrap makes scrolling smooth, and steps this close would
            // keep restarting the animation
            let step = web_sys::ScrollToOptions::new();
            step.set_top(by);
            step.set_behavior(web_sys::ScrollBehavior::Instant);
            w.scroll_by_with_scroll_to_options(&step);
        }
        return by;
    }
    let _ = (y, Sorting::EDGE, Sorting::SCROLL_STEP);
    0.0
}

/// Asks for confirmation (in the browser).
fn confirmed(question: &str) -> bool {
    #[cfg(feature = "hydrate")]
    return web_sys::window().is_some_and(|w| w.confirm_with_message(question).unwrap_or(false));
    #[cfg(not(feature = "hydrate"))]
    {
        let _ = question;
        false
    }
}

#[component]
pub fn AreasPage() -> impl IntoView {
    let ctx = ctx();
    // reloaded with the list, whenever the database changes
    let resource = Resource::new(move || ctx.refresh.get(), |_| get_areas());
    let data = Signal::derive(move || resource.get().and_then(Result::ok).unwrap_or_default());
    let load_error = move || resource.get().and_then(Result::err).map(|e| e.to_string());

    // the shop tapped last; otherwise the one this phone is in, or the first one
    let chosen = RwSignal::new(None::<i64>);
    let shop = Signal::derive(move || {
        let shops = data.get().shops;
        let tapped = shops.iter().find(|s| Some(s.id) == chosen.get()).cloned();
        let here = || shops.iter().find(|s| Some(s.id) == ctx.shop.get()).cloned();
        tapped.or_else(here).or_else(|| shops.first().cloned())
    });

    let open = RwSignal::new(None::<Option<i64>>);
    let add_shop = Callback::new(move |name: String| {
        spawn_local(async move {
            match save_shop(None, name).await {
                Ok(id) => {
                    ctx.error.set(None);
                    chosen.set(Some(id));
                }
                Err(ServerFnError::ServerError(msg)) => ctx.error.set(Some(msg)),
                Err(e) => ctx.error.set(Some(e.to_string())),
            }
            ctx.refresh.update(|n| *n += 1);
        });
    });
    let add_area = Callback::new(move |name: String| ctx.mutate(save_area(None, name)));

    // in the order of the shop; as they were created while there are no shops
    // (an area just dropped stays there while the server saves it)
    let dropped = RwSignal::new(None::<Vec<i64>>);
    let order = Signal::derive(move || match (dropped.get(), shop.get()) {
        (Some(order), Some(_)) => order,
        (_, Some(s)) => s.order,
        (_, None) => data.get().areas.iter().map(|a| a.id).collect::<Vec<_>>(),
    });
    // new data, or another shop: what is saved
    Effect::new(move |_| {
        resource.track();
        chosen.track();
        dropped.set(None);
    });
    let sorting = Sorting::new(Callback::new(move |(from, to): (usize, usize)| {
        let mut ids = order.get_untracked();
        let Some(shop) = shop.get_untracked().filter(|_| from < ids.len() && to < ids.len()) else {
            return;
        };
        let id = ids.remove(from);
        ids.insert(to, id);
        dropped.set(Some(ids));
        ctx.mutate(move_area(shop.id, id, to as i64 - from as i64));
    }));
    view! {
        <Header link="/spesa2"/>
        <Transition fallback=loading>
            {move || load_error().map(|e| view! { <div class="alert alert-danger m-1 py-1">{e}</div> })}
            <h2 class="section-title">"Negozi"</h2>
            <div class="shops">
                <For each=move || data.get().shops key=|s| (s.id, s.name.clone()) children=move |s| {
                    let id = s.id;
                    let selected = move || shop.get().is_some_and(|s| s.id == id);
                    view! {
                        <button
                            type="button"
                            class="btn btn-sm shop"
                            class:btn-primary=selected
                            class:btn-outline-primary=move || !selected()
                            aria-pressed=move || selected().to_string()
                            on:click=move |_| chosen.set(Some(id))
                        >
                            {s.name}
                        </button>
                    }
                }/>
            </div>
            <NameForm class="add-shop" placeholder="Nuovo negozio" on_save=add_shop/>

            <h2 class="section-title">
                {move || match shop.get() {
                    Some(s) => format!("Sequenza delle aree · {}", s.name),
                    None => "Aree".to_string(),
                }}
            </h2>
            {move || shop.get().is_none().then(|| view! {
                <p class="areas-hint">"Aggiungi un negozio per dare una sequenza alle aree."</p>
            })}
            <For
                each=move || order.get()
                key=|id| *id
                children=move |id| view! { <AreaRow id data shop order open sorting/> }
            />
            <NameForm class="add-area" placeholder="Nuova area" on_save=add_area/>
            {move || (data.get().unassigned > 0).then(|| view! {
                <button
                    type="button"
                    class="btn btn-sm btn-outline-secondary m-1"
                    on:click=move |_| open.update(|o| *o = if *o == Some(None) { None } else { Some(None) })
                >
                    {format!("Prodotti senza area ({})", data.get().unassigned)}
                </button>
            })}
            {move || (open.get() == Some(None)).then(|| view! { <AreaProducts area=None data/> })}

            <Show when=move || shop.get().is_some()>
                <ShopSettings shop/>
            </Show>
        </Transition>
        <a class="log-link" href="/spesa2">"‹ Torna alla lista"</a>
    }
}

/// A text field and its button: adds something, or renames it if `initial` is given.
#[component]
fn NameForm(
    class: &'static str,
    placeholder: &'static str,
    #[prop(optional)] initial: Option<String>,
    on_save: Callback<String>,
) -> impl IntoView {
    let renaming = initial.is_some();
    let name = RwSignal::new(initial.unwrap_or_default());
    let submit = move |ev: SubmitEvent| {
        ev.prevent_default();
        let typed = name.get_untracked().trim().to_string();
        if typed.is_empty() {
            return;
        }
        on_save.run(typed);
        if !renaming {
            name.set(String::new());
        }
    };
    let label = if renaming { "Salva il nome" } else { "Aggiungi" };
    view! {
        <form class=format!("input-group input-group-sm row-item {class}") on:submit=submit>
            <input
                type="text"
                class="form-control"
                placeholder=placeholder
                aria-label=placeholder
                autocomplete="off"
                value=name.get_untracked()
                bind:value=name
            />
            <button class="btn btn-outline-secondary btn-icon btn-add" type="submit" title=label aria-label=label>
                {if renaming { view! { <IconCheck/> }.into_any() } else { view! { <IconPlus/> }.into_any() }}
            </button>
        </form>
    }
}

/// An area: the handle to drag it to another place, the name (tapping it opens the
/// area) and the arrows.
#[component]
fn AreaRow(
    id: i64,
    data: Signal<Areas>,
    shop: Signal<Option<Shop>>,
    order: Signal<Vec<i64>>,
    open: RwSignal<Open>,
    sorting: Sorting,
) -> impl IntoView {
    let ctx = ctx();
    let area = move || data.get().areas.into_iter().find(|a| a.id == id);
    let name = Memo::new(move |_| area().map(|a| a.name).unwrap_or_default());
    let count = move || area().map_or(0, |a| a.products);
    // (place from 0, how many)
    let place = Memo::new(move |_| {
        shop.get()?;
        order.with(|o| Some((o.iter().position(|a| *a == id)?, o.len())))
    });
    let at = move || place.get().map(|(at, _)| at);
    let dragged = move || sorting.drag.with(|d| d.as_ref().is_some_and(|d| Some(d.from) == at()));
    let transform = move || {
        sorting.drag.with(|d| Some(format!("translateY({}px)", d.as_ref()?.shift(at()?))))
    };
    let shift = move |by: i64| {
        if let Some(s) = shop.get_untracked() {
            ctx.mutate(move_area(s.id, id, by));
        }
    };
    let is_open = move || open.get() == Some(Some(id));
    let rename = Callback::new(move |name: String| ctx.mutate(save_area(Some(id), name)));
    let delete = move |_| {
        if confirmed(&format!("Eliminare l'area \"{}\"?", name.get_untracked())) {
            ctx.mutate(delete_area(id));
        }
    };
    view! {
        <div
            class="input-group input-group-sm row-item area"
            class:sorting=move || sorting.drag.with(Option::is_some)
            class:dragged=dragged
            style:transform=transform
        >
            <Show when=move || place.get().is_some()>
                <span
                    class="input-group-text area-grip"
                    title="Trascina per spostare l'area"
                    aria-hidden="true"
                    on:pointerdown=move |ev| {
                        if let Some(at) = place.get_untracked().map(|(at, _)| at) {
                            open.set(None); // only the rows, while they move
                            sorting.down(&ev, at);
                        }
                    }
                    on:pointermove=move |ev| sorting.moved(&ev)
                    on:pointerup=move |_| sorting.up()
                    on:pointercancel=move |_| sorting.end()
                    on:lostpointercapture=move |_| sorting.end()
                >
                    <IconGrip/>
                </span>
            </Show>
            <button
                type="button"
                class="form-control name row-btn"
                aria-expanded=move || is_open().to_string()
                on:click=move |_| open.set(if is_open() { None } else { Some(Some(id)) })
            >
                {name}
            </button>
            <Show when=move || place.get().is_some()>
                <button
                    type="button"
                    class="btn btn-outline-secondary btn-icon area-up"
                    title="Prima"
                    aria-label="Prima"
                    disabled=move || place.get().is_some_and(|(at, _)| at == 0)
                    on:click=move |_| shift(-1)
                >
                    <IconUp/>
                </button>
                <button
                    type="button"
                    class="btn btn-outline-secondary btn-icon area-down"
                    title="Dopo"
                    aria-label="Dopo"
                    disabled=move || place.get().is_some_and(|(at, len)| at + 1 == len)
                    on:click=move |_| shift(1)
                >
                    <IconDown/>
                </button>
            </Show>
        </div>
        {move || is_open().then(|| view! {
            <div class="area-open">
                <NameForm class="rename-area" placeholder="Nome dell'area" initial=name.get() on_save=rename/>
                <AreaProducts area=Some(id) data/>
                // an area with products cannot be deleted
                <Show when=move || count() == 0>
                    <button type="button" class="btn btn-sm btn-outline-danger m-1 delete-area" on:click=delete>
                        <IconClose/> " Elimina l'area"
                    </button>
                </Show>
            </div>
        })}
    }
}

/// The products of an area (`None`: without one), each with the choice of its area.
#[component]
fn AreaProducts(area: Option<i64>, data: Signal<Areas>) -> impl IntoView {
    let ctx = ctx();
    // only in the browser: nothing is open when the page is made on the server
    let products = LocalResource::new(move || {
        ctx.refresh.track();
        get_area_products(area)
    });
    let rows = move || products.get().and_then(Result::ok).unwrap_or_default();
    let names = Memo::new(move |_| {
        data.get().areas.into_iter().map(|a| (a.id, a.name)).collect::<Vec<_>>()
    });
    view! {
        {move || match products.get() {
            None => Some("Caricamento…".to_string()),
            Some(Err(e)) => Some(e.to_string()),
            Some(Ok(rows)) => rows.is_empty().then(|| "Nessun prodotto in quest'area.".to_string()),
        }.map(|text| view! { <p class="areas-hint">{text}</p> })}
        <For each=rows key=|p| p.clone() children=move |p| {
            let id = p.id;
            let label = format!("Area di {}", p.name);
            view! {
                <div class="area-product">
                    <span class="product">{p.name}</span>
                    <select
                        class="form-select form-select-sm"
                        aria-label=label
                        on:change=move |ev| {
                            if let Ok(to) = event_target_value(&ev).parse::<i64>() {
                                ctx.mutate(set_product_area(id, to));
                            }
                        }
                    >
                        {area.is_none().then(|| view! { <option value="" selected=true>"—"</option> })}
                        {move || names.get().into_iter().map(|(id, name)| view! {
                            <option value=id.to_string() selected=Some(id) == area>{name}</option>
                        }).collect_view()}
                    </select>
                </div>
            }
        }/>
    }
}

/// Renames or deletes the chosen shop.
#[component]
fn ShopSettings(shop: Signal<Option<Shop>>) -> impl IntoView {
    let ctx = ctx();
    let current = Memo::new(move |_| shop.get().map(|s| (s.id, s.name)));
    move || {
        current.get().map(|(id, name)| {
            let rename = Callback::new(move |name: String| {
                ctx.mutate(async move { save_shop(Some(id), name).await.map(|_| ()) });
            });
            let question = format!("Eliminare il negozio \"{name}\" e la sua sequenza?");
            let delete = move |_| {
                if confirmed(&question) {
                    ctx.mutate(delete_shop(id));
                }
            };
            view! {
                <h2 class="section-title">"Negozio · " {name.clone()}</h2>
                <NameForm class="rename-shop" placeholder="Nome del negozio" initial=name on_save=rename/>
                <button type="button" class="btn btn-sm btn-outline-danger m-1 delete-shop" on:click=delete>
                    <IconClose/> " Elimina il negozio"
                </button>
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_others_make_room_for_the_dragged_row() {
        let rows = vec![(20.0, 40.0), (64.0, 40.0), (108.0, 40.0), (152.0, 40.0)];
        let mut d = Drag { from: 1, to: 1, offset: 0.0, rows };
        let shifts = |d: &Drag| (0..4).map(|i| d.shift(i)).collect::<Vec<_>>();
        d.follow(70.0); // not past the next one yet
        assert_eq!((d.to, shifts(&d)), (1, vec![0.0, 6.0, 0.0, 0.0]));
        d.follow(500.0);
        assert_eq!((d.to, shifts(&d)), (3, vec![0.0, 436.0, -44.0, -44.0]));
        d.follow(-5.0);
        assert_eq!((d.to, shifts(&d)), (0, vec![44.0, -69.0, 0.0, 0.0]));
    }
}
