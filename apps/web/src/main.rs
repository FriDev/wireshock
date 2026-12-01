//! WireShock web app — Leptos CSR PWA.
mod api;
mod js;
mod router;
mod search;
mod state;
mod sync;
mod ui;

use leptos::prelude::*;

fn main() {
    console_error_panic_hook::set_once();
    js::init_sidebar_tooltips();
    if let Some(el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id("boot")) {
        el.remove();
    }
    mount_to_body(|| {
        let app = state::App::new();
        provide_context(app);
        sync::boot(app);
        view! { <ui::shell::Root /> }
    });
}
