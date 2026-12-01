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
    mount_to_body(|| {
        let app = state::App::new();
        provide_context(app);
        sync::boot(app);
        view! { <ui::shell::Root /> }
    });
    if let Some(el) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("boot"))
    {
        el.remove();
    }
}
