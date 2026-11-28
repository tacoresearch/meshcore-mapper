//! The page: top bar, dialogs, the four views and hash routing
//! (#map, #map/node/<key>, #chat/..., #telemetry, #telemetry/<prefix>, #settings).

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::auth::{self, fully_logged_in, AuthDialogs};
use crate::chat::{self, ChatView, SenderDialog};
use crate::mapview::{self, MapView};
use crate::settings::{self, SettingsView};
use crate::telemetry::{self, TelemetryView};
use crate::util::*;

thread_local! {
    static VIEW: RwSignal<&'static str> = RwSignal::new("");
}

fn view_sig() -> RwSignal<&'static str> {
    VIEW.with(|v| *v)
}

pub fn current_view() -> &'static str {
    view_sig().get_untracked()
}

fn apply_view() {
    let h = hash();
    let view = if h.starts_with("#chat") {
        "chat"
    } else if h.starts_with("#settings") {
        "settings"
    } else if h.starts_with("#telemetry") {
        "telemetry"
    } else {
        "map"
    };
    let v = view_sig();
    if view == v.get_untracked() {
        match view {
            "chat" => chat::on_hash_change(),
            "map" => mapview::open_node_from_hash(),
            "telemetry" => telemetry::on_hash_change(),
            _ => {}
        }
        return;
    }
    v.set(view);
    if view == "chat" { chat::show() } else { chat::hide() }
    if view == "settings" { settings::show() } else { settings::hide() }
    if view == "telemetry" { telemetry::show() } else { telemetry::hide() }
    if view == "map" {
        mapview::on_show();
    }
}

#[component]
fn App() -> impl IntoView {
    let v = view_sig();
    let hidden = |name: &'static str| Signal::derive(move || v.get() != name);
    // Settings exist only while logged in: leaving the session (logout, expiry) leaves the view.
    Effect::new(move |_| {
        if v.get() == "settings" && auth::auth_known() && !fully_logged_in() {
            set_hash("#map");
        }
    });
    view! {
        <header id="topbar">
            <b>"Mesh reach"</b>
            <nav id="views">
                <a href="#map" data-view="map" class:active=move || v.get() == "map">"Map"</a>
                <a
                    href="#chat"
                    data-view="chat"
                    class:active=move || v.get() == "chat"
                    on:click=move |e| {
                        // Clicking "Chat" while already in a conversation keeps that conversation.
                        if v.get_untracked() == "chat" {
                            e.prevent_default();
                        }
                    }
                >
                    "Chat"
                </a>
                <a href="#telemetry" data-view="telemetry" class:active=move || v.get() == "telemetry">"Telemetry"</a>
                <a href="#settings" data-view="settings" id="nav-settings" class:active=move || v.get() == "settings" hidden=move || !fully_logged_in()>
                    "Settings"
                </a>
            </nav>
            <span id="station" class="muted">{mapview::station}</span>
            <button id="auth-btn" class="btn" on:click=move |_| auth::auth_button_click()>
                {move || if fully_logged_in() { "Log out" } else { "Log in" }}
            </button>
        </header>

        <AuthDialogs/>
        <SenderDialog/>

        <MapView hidden=hidden("map")/>
        <TelemetryView hidden=hidden("telemetry")/>
        <SettingsView hidden=hidden("settings")/>
        <ChatView hidden=hidden("chat")/>
    }
}

/// Fit the page to the area visible above the phone keyboard (works in Firefox, which ignores the
/// viewport meta's interactive-widget, and in Chrome).
fn fit_to_visible_area() {
    let Some(vv) = window().visual_viewport() else { return };
    let bx = by_id::<web_sys::HtmlElement>("chat-messages");
    let at_bottom = bx.as_ref().is_some_and(|b| (b.scroll_height() - b.scroll_top() - b.client_height()) < 40);
    if let Some(root) = document().document_element().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = root.style().set_property("--app-h", &format!("{}px", crate::text::js_round(vv.height())));
    }
    if vv.offset_top() != 0.0 {
        window().scroll_to_with_x_and_y(0.0, 0.0); // keep the top bar in place
    }
    if at_bottom {
        let b = bx.unwrap();
        b.set_scroll_top(b.scroll_height()); // keep the newest message in view while typing
    }
}

fn listen(target: &web_sys::EventTarget, ev: &str, f: impl Fn() + 'static) {
    let cb = Closure::<dyn Fn()>::new(f);
    let _ = target.add_event_listener_with_callback(ev, cb.as_ref().unchecked_ref());
    cb.forget();
}

/// Diagnostics for phone layouts: open the page with ?debug=1 to see what the browser reports.
fn debug_overlay() {
    let search = window().location().search().unwrap_or_default();
    let has = web_sys::UrlSearchParams::new_with_str(&search).map(|p| p.has("debug")).unwrap_or(false);
    if !has {
        return;
    }
    let d: web_sys::HtmlElement = document().create_element("div").unwrap().unchecked_into();
    let _ = d.style().set_css_text(
        "position:fixed;top:0;left:0;z-index:99999;background:#000c;color:#0f0;font:12px monospace;padding:4px 6px;pointer-events:none;white-space:pre",
    );
    let _ = document().body().unwrap().append_child(&d);
    let events = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let show = {
        let d = d.clone();
        let events = events.clone();
        move |why: &str| {
            let w = window();
            let ua = w.navigator().user_agent().unwrap_or_default();
            let browser = ["Firefox/", "Chrome/"]
                .iter()
                .find_map(|k| ua.find(k).map(|i| ua[i..].chars().take_while(|c| !c.is_whitespace()).collect::<String>()))
                .unwrap_or_else(|| "?".into());
            let vv = w.visual_viewport();
            let r = |x: f64| crate::text::js_round(x);
            let vvs = vv
                .as_ref()
                .map(|v| format!("{}x{} top {} scale {}", r(v.width()), r(v.height()), r(v.offset_top()), crate::text::num(v.scale())))
                .unwrap_or_else(|| "none".into());
            let doc = document();
            let root = doc.document_element().unwrap();
            let body_h = doc.body().map(|b| b.get_bounding_client_rect().height()).unwrap_or(0.0);
            let app_h = w
                .get_computed_style(&root)
                .ok()
                .flatten()
                .and_then(|s| s.get_property_value("--app-h").ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".into());
            let compose = by_id::<web_sys::Element>("compose")
                .map(|c| {
                    let b = c.get_bounding_client_rect();
                    format!("{}-{}", r(b.top()), r(b.bottom()))
                })
                .unwrap_or_else(|| "-".into());
            d.set_text_content(Some(&format!(
                "{browser}  ev:{} {why}\ninner {}x{}  client {}\nvv {vvs}\nbody {}  --app-h {app_h}\ncompose {compose}  scrollY {}",
                events.get(),
                w.inner_width().ok().and_then(|x| x.as_f64()).unwrap_or(0.0),
                w.inner_height().ok().and_then(|x| x.as_f64()).unwrap_or(0.0),
                root.client_height(),
                r(body_h),
                r(w.scroll_y().unwrap_or(0.0)),
            )));
        }
    };
    if let Some(vv) = window().visual_viewport() {
        let (s, e) = (show.clone(), events.clone());
        listen(&vv, "resize", move || {
            e.set(e.get() + 1);
            s("vv-resize")
        });
    }
    let (s, e) = (show.clone(), events.clone());
    listen(&window(), "resize", move || {
        e.set(e.get() + 1);
        s("win-resize")
    });
    let tick = Closure::<dyn Fn()>::new(move || show(""));
    let _ = window().set_interval_with_callback_and_timeout_and_arguments_0(tick.as_ref().unchecked_ref(), 500);
    tick.forget();
}

pub fn run() {
    // The app-wide signals live in thread-locals. Create them all here, outside any reactive
    // owner, so they are never disposed with the view that happened to touch them first.
    auth::init_state();
    chat::init_state();
    telemetry::init_state();
    settings::init_state();
    let _ = mapview::ms();
    let _ = view_sig();
    leptos::mount::mount_to_body(App);

    if let Some(vv) = window().visual_viewport() {
        listen(&vv, "resize", fit_to_visible_area);
        listen(&vv, "scroll", fit_to_visible_area);
    }
    fit_to_visible_area();
    debug_overlay();

    listen(&window(), "hashchange", apply_view);
    auth::init();
    telemetry::init();
    apply_view();
    mapview::init();
}
