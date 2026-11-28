//! Settings view (only for a logged-in user; the server refuses /api/settings otherwise).

use std::cell::Cell;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;
use wasm_bindgen::JsCast;
use web_sys::{HtmlFormElement, HtmlInputElement};

use crate::api::{js_str, Import, SettingsData};
use crate::auth::{refresh_auth, NewPassword};
use crate::util::*;

#[derive(Clone, Copy)]
struct Ss {
    data: RwSignal<Option<SettingsData>>,
    import_err: RwSignal<Option<String>>,
    importing: RwSignal<bool>,
    err: RwSignal<Option<String>>,
    ok: RwSignal<Option<String>>,
    saving: RwSignal<bool>,
}

thread_local! {
    static SS: Ss = Ss {
        data: RwSignal::new(None),
        import_err: RwSignal::new(None),
        importing: RwSignal::new(false),
        err: RwSignal::new(None),
        ok: RwSignal::new(None),
        saving: RwSignal::new(false),
    };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    static TIMER: Timer = const { Timer::new() };
}

pub(crate) fn init_state() {
    let _ = ss();
}

fn ss() -> Ss {
    SS.with(|s| *s)
}

fn when(ts: Option<f64>) -> String {
    match ts {
        Some(t) if t != 0.0 => locale_string(t),
        _ => "-".into(),
    }
}

fn import_busy(last: Option<&Import>) -> bool {
    last.is_some_and(|l| l.status == "queued" || l.status == "running")
}

async fn load() {
    let s = ss();
    let (status, d) = match get::<SettingsData>("api/settings").await {
        Ok(x) => x,
        Err(e) => {
            web_sys::console::error_2(&"settings load failed".into(), &e.into());
            return;
        }
    };
    if status == 401 || status == 403 {
        refresh_auth().await; // the view switcher sends logged-out users back to the map
        return;
    }
    let Some(d) = d else { return };
    let busy = import_busy(d.last_import.as_ref());
    s.import_err.set(None);
    s.importing.set(false);
    s.data.set(Some(d));
    TIMER.with(|t| t.clear());
    if VISIBLE.with(|v| v.get()) {
        TIMER.with(|t| t.set(if busy { 1500 } else { 15000 }, || spawn_local(load())));
    }
}

fn form() -> Option<HtmlFormElement> {
    by_id("set-password")
}

fn field(f: &HtmlFormElement, name: &str) -> HtmlInputElement {
    f.query_selector(&format!("input[name={name}]")).unwrap().unwrap().unchecked_into()
}

pub fn show() {
    VISIBLE.with(|v| v.set(true));
    // Never arrive with a password already in the form (a browser may have filled it).
    if let Some(f) = form() {
        f.reset();
        field(&f, "current").set_read_only(true);
    }
    spawn_local(load());
}

pub fn hide() {
    VISIBLE.with(|v| v.set(false));
    TIMER.with(|t| t.clear());
}

fn import_status() -> AnyView {
    let s = ss();
    if let Some(e) = s.import_err.get() {
        return view! { <span class="error-text">{e}</span> }.into_any();
    }
    let Some(d) = s.data.get() else { return ().into_any() };
    let Some(last) = d.last_import else {
        return view! { <span class="muted">"No import yet."</span> }.into_any();
    };
    let r = last.result.clone().unwrap_or_default();
    let g = |k: &str| js_str(r.get(k));
    match last.status.as_str() {
        "queued" => "⏳ Waiting for the radio…".into_any(),
        "running" => {
            let n = match r.get("contacts") {
                None | Some(serde_json::Value::Null) => String::new(),
                v => js_str(v),
            };
            format!("⏳ Reading the contact list… {n}").into_any()
        }
        "done" => {
            let contacts = r.get("contacts").cloned();
            let one = contacts.as_ref().and_then(|v| v.as_f64()) == Some(1.0);
            let expected = r.get("expected").filter(|v| !v.is_null()).cloned();
            let mismatch = expected.as_ref().is_some_and(|e| Some(e) != contacts.as_ref() && e.as_f64() != contacts.as_ref().and_then(|c| c.as_f64()));
            view! {
                "✓ Imported "<b>{g("contacts")}</b>{format!(" contact{} on {}: ", if one { "" } else { "s" }, when(last.done_at))}
                <b>{g("new")}</b>
                {format!(
                    " new on the map, {} updated with newer information, {} already up to date; {} share a location.",
                    g("updated"), g("unchanged"), g("with_location")
                )}
                {mismatch.then(|| view! { " "<span class="error-text">{format!("(the radio announced {})", js_str(expected.as_ref()))}</span> })}
            }
            .into_any()
        }
        _ => view! {
            <span class="error-text">{format!("✗ Import failed: {}", last.error.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| "unknown error".into()))}</span>
        }
        .into_any(),
    }
}

fn on_import() {
    let s = ss();
    s.importing.set(true);
    spawn_local(async move {
        if let Err(e) = post("api/radio/import-contacts", json!({})).await {
            s.import_err.set(Some(e.message));
        }
        load().await;
    });
}

fn on_save(ev: web_sys::SubmitEvent) {
    ev.prevent_default();
    let s = ss();
    let Some(f) = form() else { return };
    s.err.set(None);
    s.ok.set(None);
    let new = field(&f, "new").value();
    if new != field(&f, "confirm").value() {
        s.err.set(Some("The two new passwords do not match.".into()));
        return;
    }
    let current = field(&f, "current").value();
    s.saving.set(true);
    spawn_local(async move {
        match post("api/password", json!({ "current": current, "new": new })).await {
            Ok(_) => {
                f.reset();
                s.ok.set(Some("✓ Password changed. Other browsers have been logged out.".into()));
            }
            Err(e) => s.err.set(Some(e.message)),
        }
        s.saving.set(false);
    });
}

#[component]
pub fn SettingsView(hidden: Signal<bool>) -> impl IntoView {
    let s = ss();
    let radio = move || {
        s.data.get().map(|d| {
            let key: String = d.radio.pubkey.clone().unwrap_or_default().chars().take(16).collect();
            view! {
                <dt>"Node"</dt><dd>{d.radio.name.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| "-".into())}</dd>
                <dt>"Radio"</dt><dd>{d.radio.settings.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| "-".into())}</dd>
                <dt>"Public key"</dt><dd><code>{format!("{key}…")}</code></dd>
            }
        })
    };
    let nodes = move || {
        s.data.get().map(|d| {
            view! {
                <dt>"Nodes in the database"</dt><dd>{js_str(Some(&d.nodes.total))}</dd>
                <dt>"Heard live (adverts)"</dt><dd>{js_str(Some(&d.nodes.heard_live))}</dd>
                <dt>"From the contact list"</dt><dd>{js_str(Some(&d.nodes.from_contacts))}</dd>
                <dt>"…of which never heard live"</dt><dd>{js_str(Some(&d.nodes.contacts_only))}</dd>
            }
        })
    };
    let busy = move || s.data.with(|d| d.as_ref().is_some_and(|d| import_busy(d.last_import.as_ref())));
    // Read-only until the user deliberately taps it, so nothing auto-fills it on page load.
    let unlock = |e: web_sys::Event| {
        if let Some(i) = e.target().and_then(|t| t.dyn_into::<HtmlInputElement>().ok()) {
            i.set_read_only(false);
        }
    };
    view! {
        <main id="view-settings" class="view" hidden=hidden>
            <div class="settings">
                <section class="card">
                    <h2>"Radio"</h2>
                    <dl id="set-radio">{radio}</dl>
                </section>

                <section class="card">
                    <h2>"Contacts"</h2>
                    <p class="muted small">
                        "The radio keeps its own contact list (up to 350 nodes): names, types, locations and the route it uses to reach each one. Importing adds them to the map straight away instead of waiting for their next advert. A contact never overwrites newer information heard live, and the radio's list is only read, not changed."
                    </p>
                    <dl id="set-nodes">{nodes}</dl>
                    <p>
                        <button id="import-contacts" class="btn primary" disabled=move || busy() || s.importing.get() on:click=move |_| on_import()>
                            {move || if busy() { "Importing…" } else { "Import contacts from radio" }}
                        </button>
                    </p>
                    <p id="import-status" class="small">{import_status}</p>
                </section>

                <section class="card">
                    <h2>"Change password"</h2>
                    <form id="set-password" on:submit=on_save>
                        <label>
                            "Current password "
                            <input
                                name="current"
                                type="password"
                                autocomplete="off"
                                readonly
                                data-no-autofill=""
                                required
                                on:pointerdown=move |e: web_sys::PointerEvent| unlock(e.into())
                                on:focus=move |e: web_sys::FocusEvent| unlock(e.into())
                                on:blur=move |e: web_sys::FocusEvent| {
                                    if let Some(i) = e.target().and_then(|t| t.dyn_into::<HtmlInputElement>().ok()) {
                                        if i.value().is_empty() {
                                            i.set_read_only(true);
                                        }
                                    }
                                }
                            />
                        </label>
                        <label>"New password " <NewPassword name="new"/></label>
                        <label>"New password again " <NewPassword name="confirm"/></label>
                        <p class="muted small">"At least 10 characters. Changing it logs out every other browser."</p>
                        <p class="error" hidden=move || s.err.get().is_none()>{move || s.err.get().unwrap_or_default()}</p>
                        <p class="ok" hidden=move || s.ok.get().is_none()>{move || s.ok.get().unwrap_or_default()}</p>
                        <button type="submit" class="btn primary" disabled=move || s.saving.get()>"Save new password"</button>
                    </form>
                </section>
            </div>
        </main>
    }
}
