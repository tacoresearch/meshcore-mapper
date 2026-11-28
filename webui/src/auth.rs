//! Login for the send features. Viewing needs no login.
//!
//! The server decides everything (the session cookie is HttpOnly); this module only shows state
//! and the two dialogs. A login with the default password must change it before sending: the
//! change dialog cannot be skipped except by logging out again.

use std::cell::RefCell;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{HtmlDialogElement, HtmlFormElement, HtmlInputElement};

use crate::util::{by_id, get, post, tick};

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Debug)]
#[serde(default)]
pub struct AuthState {
    pub logged_in: bool,
    pub must_change: bool,
}

#[derive(Clone, Copy)]
struct St {
    auth: RwSignal<AuthState>,
    login_err: RwSignal<Option<String>>,
    login_busy: RwSignal<bool>,
    pw_err: RwSignal<Option<String>>,
    pw_busy: RwSignal<bool>,
    pw_forced: RwSignal<bool>,
    pw_need_current: RwSignal<bool>,
    /// The dialog has been opened at least once (until then it keeps its initial markup).
    pw_opened: RwSignal<bool>,
    /// The server has answered at least once (before that, "logged out" is only a default).
    known: RwSignal<bool>,
}

thread_local! {
    static ST: St = St {
        auth: RwSignal::new(AuthState::default()),
        login_err: RwSignal::new(None),
        login_busy: RwSignal::new(false),
        pw_err: RwSignal::new(None),
        pw_busy: RwSignal::new(false),
        pw_forced: RwSignal::new(false),
        pw_need_current: RwSignal::new(true),
        pw_opened: RwSignal::new(false),
        known: RwSignal::new(false),
    };
    /// Kept only until the forced change completes.
    static LOGIN_PASSWORD: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(crate) fn init_state() {
    let _ = st();
}

fn st() -> St {
    ST.with(|s| *s)
}

/// Tracked: views that call this re-render when the login state changes.
pub fn auth() -> AuthState {
    st().auth.get()
}

pub fn fully_logged_in() -> bool {
    let a = st().auth.get();
    a.logged_in && !a.must_change
}

/// Tracked: true once the login state has come from the server.
pub fn auth_known() -> bool {
    st().known.get()
}

pub fn fully_logged_in_untracked() -> bool {
    let a = st().auth.get_untracked();
    a.logged_in && !a.must_change
}

pub async fn refresh_auth() {
    let s = match get::<AuthState>("api/auth").await {
        Ok((_, Some(s))) => s,
        _ => AuthState::default(),
    };
    st().auth.set(s);
    st().known.set(true);
    // Logged in earlier with the default password and closed the page: finish the change now.
    if s.logged_in && s.must_change {
        open_password_dialog(true);
    }
}

fn input(form: &HtmlFormElement, name: &str) -> HtmlInputElement {
    form.query_selector(&format!("input[name={name}]")).unwrap().unwrap().unchecked_into()
}

pub fn open_login_dialog() {
    let Some(dlg) = by_id::<HtmlDialogElement>("dlg-login") else { return };
    let form: HtmlFormElement = dlg.query_selector("form").unwrap().unwrap().unchecked_into();
    form.reset();
    st().login_err.set(None);
    let _ = dlg.show_modal();
    let _ = input(&form, "password").focus();
}

pub fn open_password_dialog(forced: bool) {
    let Some(dlg) = by_id::<HtmlDialogElement>("dlg-password") else { return };
    let form: HtmlFormElement = dlg.query_selector("form").unwrap().unwrap().unchecked_into();
    form.reset();
    let s = st();
    s.pw_err.set(None);
    s.pw_forced.set(forced);
    s.pw_opened.set(true);
    // In the forced flow the user just typed the current password; don't ask again.
    let need_current = !(forced && LOGIN_PASSWORD.with(|p| !p.borrow().is_empty()));
    s.pw_need_current.set(need_current);
    spawn_local(async move {
        tick().await; // let the label show or hide first
        if !dlg.open() {
            let _ = dlg.show_modal();
        }
        let _ = input(&form, if need_current { "current" } else { "new" }).focus();
    });
}

async fn logout() {
    let _ = post("api/logout", json!({})).await;
    LOGIN_PASSWORD.with(|p| p.borrow_mut().clear());
    refresh_auth().await;
}

fn close(id: &str) {
    if let Some(d) = by_id::<HtmlDialogElement>(id) {
        d.close();
    }
}

// ------------------------------------------------------------------ show/hide password

const EYE: &str = r#"<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="2" d="M1 12s4-7 11-7 11 7 11 7-4 7-11 7S1 12 1 12z"/><circle cx="12" cy="12" r="3" fill="none" stroke="currentColor" stroke-width="2"/></svg>"#;
const EYE_OFF: &str = r#"<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="2" d="M1 12s4-7 11-7c2.2 0 4.1.7 5.7 1.7M23 12s-4 7-11 7c-2.2 0-4.1-.7-5.7-1.7"/><circle cx="12" cy="12" r="3" fill="none" stroke="currentColor" stroke-width="2"/><path stroke="currentColor" stroke-width="2" d="M3 3l18 18"/></svg>"#;

/// A *new* password input with an eye button that shows/hides what was typed. Not used on
/// current-password fields: a password manager fills those, and an eye there would reveal the
/// stored password to anyone looking at the screen.
#[component]
pub fn NewPassword(name: &'static str) -> impl IntoView {
    let shown = RwSignal::new(false);
    let input_ref = NodeRef::<leptos::html::Input>::new();
    let hooked = StoredValue::new(false);
    // Hide again whenever the form is reset (after a save, or when a dialog reopens).
    Effect::new(move |_| {
        if let Some(i) = input_ref.get() {
            if !hooked.get_value() {
                hooked.set_value(true);
                // While visible, stop the phone keyboard from "correcting" the password.
                let _ = i.set_attribute("autocapitalize", "off");
                let _ = i.set_attribute("autocorrect", "off");
                if let Some(f) = i.form() {
                    let cb = Closure::<dyn Fn()>::new(move || shown.set(false));
                    let _ = f.add_event_listener_with_callback("reset", cb.as_ref().unchecked_ref());
                    cb.forget();
                }
            }
        }
    });
    let label = move || if shown.get() { "Hide password" } else { "Show password" };
    view! {
        <span class="pw-wrap">
            <input
                name=name
                type=move || if shown.get() { "text" } else { "password" }
                autocomplete="new-password"
                minlength="10"
                required
                data-pw-toggle="1"
                spellcheck="false"
                node_ref=input_ref
            />
            <button
                type="button"
                class="pw-eye"
                inner_html=move || if shown.get() { EYE_OFF } else { EYE }
                aria-label=label
                aria-pressed=move || shown.get().to_string()
                title=label
                on:click=move |_| {
                    shown.update(|s| *s = !*s);
                    if let Some(i) = input_ref.get_untracked() {
                        let _ = i.focus();
                    }
                }
            ></button>
        </span>
    }
}

// ------------------------------------------------------------------ dialogs

#[component]
pub fn AuthDialogs() -> impl IntoView {
    let s = st();

    let on_login = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let form: HtmlFormElement = ev.target().unwrap().unchecked_into();
        let pw = input(&form, "password").value();
        s.login_busy.set(true);
        spawn_local(async move {
            match post("api/login", json!({ "password": pw })).await {
                Ok(r) => {
                    LOGIN_PASSWORD.with(|p| *p.borrow_mut() = pw);
                    close("dlg-login");
                    let must_change = r.get("must_change").and_then(|v| v.as_bool()).unwrap_or(false);
                    s.auth.set(AuthState { logged_in: true, must_change });
                    if must_change {
                        open_password_dialog(true);
                    } else {
                        LOGIN_PASSWORD.with(|p| p.borrow_mut().clear());
                    }
                }
                Err(e) => s.login_err.set(Some(e.message)),
            }
            s.login_busy.set(false);
        });
    };

    let on_password = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let form: HtmlFormElement = ev.target().unwrap().unchecked_into();
        let new = input(&form, "new").value();
        if new != input(&form, "confirm").value() {
            s.pw_err.set(Some("The two new passwords do not match.".into()));
            return;
        }
        let current = if s.pw_need_current.get_untracked() {
            input(&form, "current").value()
        } else {
            LOGIN_PASSWORD.with(|p| p.borrow().clone())
        };
        s.pw_busy.set(true);
        spawn_local(async move {
            match post("api/password", json!({ "current": current, "new": new })).await {
                Ok(_) => {
                    LOGIN_PASSWORD.with(|p| p.borrow_mut().clear());
                    close("dlg-password");
                    refresh_auth().await;
                }
                Err(e) => s.pw_err.set(Some(e.message)),
            }
            s.pw_busy.set(false);
        });
    };

    view! {
        <dialog id="dlg-login">
            <form method="dialog" on:submit=on_login>
                <h2>"Log in to send messages"</h2>
                <p class="muted small">"Viewing needs no login. Sending posts to the mesh as this node."</p>
                <label>"Password " <input name="password" type="password" autocomplete="current-password" required/></label>
                <p class="error" hidden=move || s.login_err.get().is_none()>{move || s.login_err.get().unwrap_or_default()}</p>
                <div class="actions">
                    <button type="button" class="cancel" on:click=move |_| close("dlg-login")>"Cancel"</button>
                    <button type="submit" class="btn primary" disabled=move || s.login_busy.get()>"Log in"</button>
                </div>
            </form>
        </dialog>

        <dialog
            id="dlg-password"
            data-forced=move || s.pw_opened.get().then(|| if s.pw_forced.get() { "1" } else { "" })
            on:cancel=move |_: web_sys::Event| {
                // Esc on the forced dialog also counts as giving up.
                if s.pw_forced.get_untracked() {
                    spawn_local(logout());
                }
            }
        >
            <form method="dialog" on:submit=on_password>
                <h2>"Change password"</h2>
                <p class="forced-note small" hidden=move || s.pw_opened.get() && !s.pw_forced.get()>
                    "You logged in with the default password. Choose a new one before sending anything."
                </p>
                <label hidden=move || !s.pw_need_current.get()>
                    "Current password "
                    <input name="current" type="password" autocomplete="current-password" required=move || s.pw_opened.get() && s.pw_need_current.get()/>
                </label>
                <label>"New password " <NewPassword name="new"/></label>
                <label>"New password again " <NewPassword name="confirm"/></label>
                <p class="muted small">"At least 10 characters."</p>
                <p class="error" hidden=move || s.pw_err.get().is_none()>{move || s.pw_err.get().unwrap_or_default()}</p>
                <div class="actions">
                    <button
                        type="button"
                        class="cancel"
                        on:click=move |_| {
                            close("dlg-password");
                            // can't keep a default-password session
                            if s.pw_forced.get_untracked() {
                                spawn_local(logout());
                            }
                        }
                    >
                        {move || if s.pw_forced.get() { "Log out" } else { "Cancel" }}
                    </button>
                    <button type="submit" class="btn primary" disabled=move || s.pw_busy.get()>"Save"</button>
                </div>
            </form>
        </dialog>
    }
}

/// The top bar's Log in / Log out button.
pub fn auth_button_click() {
    if fully_logged_in_untracked() {
        spawn_local(logout());
    } else {
        open_login_dialog();
    }
}

pub fn init() {
    spawn_local(refresh_auth());
}
