//! Icons drawn as inline SVG: no image files to ship, sharp at any resolution.
//! They use `currentColor`, so their color comes from the CSS of the button.

use leptos::prelude::*;

/// 24×24 stroked icon made of the given SVG path.
#[component]
fn Icon(path: &'static str) -> impl IntoView {
    view! {
        <svg
            class="icon"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="3"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
        >
            <path d=path/>
        </svg>
    }
}

/// Check mark: confirm.
#[component]
pub fn IconCheck() -> impl IntoView {
    view! { <Icon path="M4 12.5l5 5L20 6.5"/> }
}

/// Cross: dismiss.
#[component]
pub fn IconClose() -> impl IntoView {
    view! { <Icon path="M6.5 6.5l11 11M17.5 6.5l-11 11"/> }
}

/// Pause: put a product on hold ("accantona").
#[component]
pub fn IconPause() -> impl IntoView {
    view! { <Icon path="M8.5 5.5v13M15.5 5.5v13"/> }
}

/// Three lines: the handle to drag a row.
#[component]
pub fn IconGrip() -> impl IntoView {
    view! { <Icon path="M5 7h14M5 12h14M5 17h14"/> }
}

/// Arrow up: earlier in the sequence.
#[component]
pub fn IconUp() -> impl IntoView {
    view! { <Icon path="M5 15l7-7 7 7"/> }
}

/// Arrow down: later in the sequence.
#[component]
pub fn IconDown() -> impl IntoView {
    view! { <Icon path="M5 9l7 7 7-7"/> }
}

/// Plus: add a product.
#[component]
pub fn IconPlus() -> impl IntoView {
    view! { <Icon path="M12 4.5v15M4.5 12h15"/> }
}
