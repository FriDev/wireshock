mod ai_reply;
mod categories;
mod tags;
mod assistant;
pub mod admin;
pub mod auth;
pub mod compose;
pub mod context_menu;
pub mod list;
pub mod onboarding;
pub mod overlays;
pub mod reader;
pub mod settings;
pub mod shell;
pub mod sidebar;

use crate::state::*;
use leptos::prelude::*;
use wireshock_types::Address;

/// Inline sprite icon.
pub fn icon(name: &'static str) -> impl IntoView {
    view! { <svg class="i" aria-hidden="true" focusable="false"><use href=format!("#i-{name}")></use></svg> }
}

pub fn logo(class: &'static str) -> impl IntoView {
    view! { <svg class=class aria-hidden="true" focusable="false" viewBox="0 0 64 64"><use href="#logo"></use></svg> }
}

#[component]
pub fn Avatar(addr: Address, #[prop(optional)] size: Option<u32>) -> impl IntoView {
    let hue = avatar_hue(&addr.email);
    let s = size.unwrap_or(40);
    let style = format!("--h:{hue};width:{s}px;height:{s}px;font-size:{}px", (s as f32 * 0.38) as u32);
    view! { <span class="avatar" style=style aria-hidden="true">{initials(&addr)}</span> }
}

/// Small colored account dot.
pub fn dot(color: String) -> impl IntoView {
    view! { <span class="dot" style=format!("--c:{color}") aria-hidden="true"></span> }
}

