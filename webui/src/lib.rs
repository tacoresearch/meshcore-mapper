//! meshcore-mapper browser UI: Leptos (client-side rendering) compiled to WebAssembly.
//!
//! Pure logic (formatting, route layout, telemetry labels and chart geometry) lives in `text`,
//! `route_layout` and `telem_logic` and is unit tested with plain `cargo test`.

pub mod api;
pub mod route_layout;
pub mod telem_logic;
pub mod text;

mod app;
mod auth;
mod chat;
mod mapview;
mod ml;
mod settings;
mod telemetry;
mod util;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    app::run();
}
