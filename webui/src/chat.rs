//! Chat view: every known channel and direct-message conversation, the message box, reply,
//! clickable sender names and the "Send advert" bar.
//!
//! The URL hash keeps the selection: #chat, #chat/ch/<idx>, #chat/dm/<12-hex sender prefix>.

use std::cell::Cell;
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;
use wasm_bindgen::JsCast;
use web_sys::{HtmlDialogElement, HtmlElement, HtmlTextAreaElement};

use crate::api::{ChatList, Msg, SenderNode, Thread};
use crate::auth::{auth, fully_logged_in, open_login_dialog, refresh_auth};
use crate::text::{ago_chat as ago, hops as hops_word, num, sender_color, utf8_len_trimmed, with_mention};
use crate::util::*;

const REFRESH_MS: i32 = 20_000;
const FAST_MS: i32 = 2_000; // while one of our messages is still on its way

const REPLY_ICON: &str = r#"<svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M9 6 L4 11 L9 16 M4 11 H14 A6 6 0 0 1 20 17 V19" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

#[derive(Clone, Default, PartialEq, Debug)]
struct Advert {
    choosing: bool,
    busy: bool,
    msg: String,
    error: bool,
}

#[derive(Clone, PartialEq, Debug)]
struct SenderCard {
    name: String,
    note: String,
    rows: Vec<(String, String)>,
    link: Option<String>,
}

#[derive(Clone, Copy)]
struct Cs {
    list: RwSignal<Option<Arc<ChatList>>>,
    thread: RwSignal<Option<Arc<Thread>>>,
    not_found: RwSignal<bool>,
    has_thread: RwSignal<bool>,
    /// The conversation shown (kind "ch" | "dm", id).
    current: RwSignal<Option<(String, String)>>,
    /// The selection in the hash when the list was last drawn (highlights it).
    sel: RwSignal<Option<(String, String)>>,
    advert: RwSignal<Advert>,
    text: RwSignal<String>,
    send_err: RwSignal<Option<String>>,
    sending: RwSignal<bool>,
    sender: RwSignal<Option<SenderCard>>,
    now: RwSignal<f64>,
}

thread_local! {
    static CS: Cs = Cs {
        list: RwSignal::new(None),
        thread: RwSignal::new(None),
        not_found: RwSignal::new(false),
        has_thread: RwSignal::new(false),
        current: RwSignal::new(None),
        sel: RwSignal::new(None),
        advert: RwSignal::new(Advert::default()),
        text: RwSignal::new(String::new()),
        send_err: RwSignal::new(None),
        sending: RwSignal::new(false),
        sender: RwSignal::new(None),
        now: RwSignal::new(0.0),
    };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    static TIMER: Timer = const { Timer::new() };
}

pub(crate) fn init_state() {
    let _ = cs();
}

fn cs() -> Cs {
    CS.with(|c| *c)
}

fn parse_hash() -> Option<(String, String)> {
    let h = hash();
    let rest = h.strip_prefix("#chat/")?;
    let (kind, id) = rest.split_once('/')?;
    let kind = kind.to_ascii_lowercase();
    if (kind != "ch" && kind != "dm") || id.is_empty() || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((kind, id.to_ascii_lowercase()))
}

fn messages_box() -> Option<HtmlElement> {
    by_id("chat-messages")
}

/// "direct", "2 hops"; like the JS version, a missing hop count reads "null hops".
fn hops_text(h: Option<i64>) -> Option<String> {
    match h {
        Some(h) if h < 0 => None,
        Some(0) => Some("direct".into()),
        Some(h) => Some(hops_word(h as usize)),
        None => Some("null hops".into()),
    }
}

// ------------------------------------------------------------------ loading

async fn load_list() -> Result<(), String> {
    let d: ChatList = get_ok("api/chats").await?;
    let c = cs();
    let sel = parse_hash();
    // Nothing chosen yet: open the busiest channel, else the latest DM. Wide screens open the
    // first conversation; on phones the list itself is the first screen.
    if sel.is_none() && !is_phone() {
        let first = d
            .channels
            .first()
            .map(|ch| format!("#chat/ch/{}", ch.idx))
            .or_else(|| d.dms.first().map(|dm| format!("#chat/dm/{}", dm.prefix)));
        if let Some(f) = first {
            replace_hash(&f); // does not fire hashchange; the caller loads the thread next
        }
    }
    c.sel.set(parse_hash());
    c.now.set(now_s());
    c.list.set(Some(Arc::new(d)));
    Ok(())
}

async fn load_thread() -> Result<(), String> {
    let c = cs();
    let Some(sel) = parse_hash() else {
        schedule(REFRESH_MS);
        return Ok(());
    };
    let bx = messages_box();
    let same = c.current.get_untracked().as_ref() == Some(&sel);
    let at_bottom =
        bx.as_ref().is_some_and(|b| (b.scroll_height() - b.scroll_top() - b.client_height()) < 40);
    c.current.set(Some(sel.clone()));
    let q = if sel.0 == "ch" {
        format!("channel={}", js_sys::encode_uri_component(&sel.1))
    } else {
        format!("dm={}", js_sys::encode_uri_component(&sel.1))
    };
    let (_, t) = get::<Thread>(&format!("api/chat?{q}")).await?;
    let Some(t) = t else {
        c.not_found.set(true);
        c.thread.set(None);
        return Ok(());
    };
    let pending = t.pending;
    c.now.set(now_s());
    c.not_found.set(false);
    c.thread.set(Some(Arc::new(t)));
    tick().await;
    // Jump to the newest message on open; on refresh, only follow if already at the bottom.
    if !same || at_bottom {
        if let Some(b) = messages_box() {
            b.set_scroll_top(b.scroll_height());
        }
    }
    schedule(if pending { FAST_MS } else { REFRESH_MS });
    Ok(())
}

fn schedule(ms: i32) {
    if !VISIBLE.with(|v| v.get()) {
        return;
    }
    TIMER.with(|t| t.set(ms, || spawn_local(refresh())));
}

async fn refresh() {
    // Phones show either the list or one conversation; wide screens show both side by side.
    cs().has_thread.set(parse_hash().is_some());
    let r = async {
        load_list().await?;
        load_thread().await
    }
    .await;
    if let Err(e) = r {
        web_sys::console::error_2(&"chat refresh failed".into(), &e.into());
        schedule(REFRESH_MS);
    }
}

pub fn show() {
    VISIBLE.with(|v| v.set(true));
    spawn_local(refresh());
}

pub fn hide() {
    VISIBLE.with(|v| v.set(false));
    TIMER.with(|t| t.clear());
}

pub fn on_hash_change() {
    spawn_local(refresh());
}

// ------------------------------------------------------------------ sender names
// Each name links to its node: on the map when it has a location, otherwise a card with what is
// known. Channel messages carry only a name, so the server matches it to the node heard most
// recently under that name.

fn type_name(t: &str) -> String {
    match t {
        "chat" => "companion",
        "repeater" => "repeater",
        "room" => "room server",
        "sensor" => "sensor",
        other => other,
    }
    .into()
}

fn show_sender(name: String, node: Option<SenderNode>) {
    if let Some(n) = node.as_ref().filter(|n| n.located) {
        set_hash(&format!("#map/node/{}", n.key));
        return;
    }
    let c = cs();
    let thread = c.thread.get_untracked();
    let is_dm = thread.as_ref().is_some_and(|t| t.kind == "dm");
    let mine: Vec<Msg> = thread
        .as_ref()
        .map(|t| t.messages.iter().filter(|m| !m.mine && (is_dm || m.sender.as_deref() == Some(&name))).cloned().collect())
        .unwrap_or_default();
    let last = mine.last();
    let mut rows: Vec<(String, String)> = vec![];
    if let Some(n) = &node {
        rows.push(("Type".into(), type_name(&n.type_)));
        rows.push(("Key".into(), format!("{}…", n.key.chars().take(12).collect::<String>())));
        let when = ago(n.last_heard, now_s());
        let when = if when == "now" { "just now".to_string() } else { format!("{when} ago") };
        rows.push((
            if n.heard_live { "Last heard" } else { "Last advert" }.into(),
            format!("{when}{}", if n.heard_live { "" } else { " (contact list)" }),
        ));
        if n.matches > 1 {
            rows.push(("Name".into(), format!("used by {} nodes; this is the most recently heard", n.matches)));
        }
    } else if let Some(p) = thread.as_ref().filter(|t| t.kind == "dm").and_then(|t| t.prefix.clone()) {
        rows.push(("Key".into(), format!("starts with {p}")));
    }
    rows.push((if is_dm { "Messages" } else { "Messages here" }.into(), mine.len().to_string()));
    if let Some(l) = last {
        rows.push(("Last message".into(), locale_string(l.received_at)));
        let sig: Vec<String> = [l.snr.map(|s| format!("SNR {}", num(s))), hops_text(l.hops)].into_iter().flatten().collect();
        if !sig.is_empty() {
            rows.push(("Heard".into(), sig.join(" · ")));
        }
    }
    let note = if node.is_some() {
        "Location unknown: this node has not shared its position, so it is not drawn on the map."
    } else {
        "Not on the map: no advert from this name has been heard and it is not in the radio's contact list, so its location is unknown. It will appear once its advert is heard."
    };
    c.sender.set(Some(SenderCard {
        name,
        note: note.into(),
        rows,
        link: node.map(|n| format!("#map/node/{}", n.key)),
    }));
    spawn_local(async {
        tick().await; // the dialog's content and link first, so focus lands where it did in JS
        if let Some(d) = by_id::<HtmlDialogElement>("dlg-sender") {
            let _ = d.show_modal();
        }
    });
}

/// Chat: a sender that is not on the map (no location, or no node known by that name).
#[component]
pub fn SenderDialog() -> impl IntoView {
    let c = cs();
    view! {
        <dialog id="dlg-sender">
            <form method="dialog">
                <div class="sender-body">
                    {move || c.sender.get().map(|s| view! {
                        <h2>{s.name}</h2>
                        <p class="small muted">{format!("📍 {}", s.note)}</p>
                        <dl class="sender-facts">
                            {s.rows.into_iter().map(|(k, v)| view! { <dt>{k}</dt><dd>{v}</dd> }).collect_view()}
                        </dl>
                    })}
                </div>
                <div class="actions">
                    <a
                        class="btn"
                        id="sender-list"
                        hidden=move || c.sender.with(|s| s.as_ref().is_none_or(|s| s.link.is_none()))
                        href=move || c.sender.with(|s| s.as_ref().and_then(|s| s.link.clone()))
                        on:click=move |_| {
                            if let Some(d) = by_id::<HtmlDialogElement>("dlg-sender") {
                                d.close();
                            }
                        }
                    >
                        "Show in node list"
                    </a>
                    <button type="submit" class="btn primary">"Close"</button>
                </div>
            </form>
        </dialog>
    }
}

// ------------------------------------------------------------------ reply
// In a channel it starts the message with "@[Name] ", the mention format MeshCore apps use; in a
// DM the box is already addressed, so it just opens it.

fn compose_box() -> Option<HtmlTextAreaElement> {
    leptos::prelude::document().query_selector("#compose form textarea").ok().flatten().map(|e| e.unchecked_into())
}

fn reply(m: &Msg) {
    let Some(bx) = compose_box() else {
        open_login_dialog(); // read-only until logged in
        return;
    };
    let c = cs();
    if c.thread.get_untracked().is_some_and(|t| t.kind == "channel") {
        bx.set_value(&with_mention(&bx.value(), m.sender.as_deref().unwrap_or("")));
    }
    let _ = bx.focus();
    let n = bx.value().encode_utf16().count() as u32;
    let _ = bx.set_selection_range(n, n);
    c.text.set(bx.value());
}

// ------------------------------------------------------------------ messages

fn status_text(m: &Msg, kind: &str) -> String {
    let st = m.status.clone().unwrap_or_default();
    let mut s = match st.as_str() {
        "queued" => "⏳ waiting to send".to_string(),
        "sending" => "⏳ sending".into(),
        "sent" => "✓ sent".into(),
        "delivered" => "✓✓ delivered".into(),
        "failed" => "✗ not sent".into(),
        other => other.into(),
    };
    if st == "sent" && kind == "dm" {
        let route = m.route.clone().filter(|r| !r.is_empty()).map(|r| format!(" ({r})")).unwrap_or_default();
        s = format!("✓ sent{route}, waiting for confirmation");
    }
    if st == "sent" && kind == "channel" {
        s = "✓ sent (channels have no delivery confirmation)".into();
    }
    if st == "delivered" {
        if let Some(rtt) = m.rtt_ms {
            s += &format!(" · {} ms", num(rtt));
        }
    }
    if st == "failed" {
        if let Some(e) = m.error.clone().filter(|e| !e.is_empty()) {
            s += &format!(": {e}");
        }
    }
    if m.attempts.unwrap_or(0) > 1 && st != "failed" {
        s += &format!(" · try {}", m.attempts.unwrap());
    }
    s
}

fn messages_view() -> AnyView {
    let c = cs();
    let Some(t) = c.thread.get() else { return ().into_any() };
    if t.messages.is_empty() {
        return view! { <p class="muted">"No messages yet."</p> }.into_any();
    }
    let day_fmt = DateFmt::new(&[("weekday", "short"), ("month", "short"), ("day", "numeric"), ("year", "numeric")]);
    let time_fmt = DateFmt::new(&[("hour", "numeric"), ("minute", "2-digit")]);
    let dark = dark();
    let mut last_day = String::new();
    let kind = t.kind.clone();
    t.messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let day = day_fmt.fmt(m.received_at);
            let sep = (day != last_day).then(|| view! { <div class="day">{day.clone()}</div> });
            last_day = day;
            let time = time_fmt.fmt(m.received_at);
            if m.mine {
                let st = m.status.clone().unwrap_or_default();
                let body = view! {
                    <div class=format!("bubble mine {st}") title=format!("sent as {}", m.sender.clone().unwrap_or_default())>
                        <div class="text">{m.text.clone()}</div>
                        <div class="meta">{format!("{time} · {}", status_text(m, &kind))}</div>
                    </div>
                };
                return view! { {sep} {body} }.into_any();
            }
            let who = m.sender.clone().unwrap_or_else(|| "unknown sender".into());
            let meta: Vec<String> =
                [Some(time), m.snr.map(|s| format!("SNR {}", num(s))), hops_text(m.hops)].into_iter().flatten().collect();
            let style = format!("color:{}", sender_color(&who, dark));
            let who_view = match &m.sender {
                None => view! { <div class="who" style=style>{who.clone()}</div> }.into_any(),
                Some(sender) => {
                    let n = m.node.clone();
                    let tip = match &n {
                        None => "Not on the map: tap for details".to_string(),
                        Some(n) if n.located => format!(
                            "Show {who} on the map{}",
                            if n.matches > 1 {
                                format!(" ({} nodes use this name; the most recently heard one)", n.matches)
                            } else {
                                String::new()
                            }
                        ),
                        Some(_) => "Location unknown: tap for details".into(),
                    };
                    let located = n.as_ref().is_some_and(|n| n.located);
                    let (sender, node) = (sender.clone(), n.clone());
                    view! {
                        <div class="who">
                            <button
                                class="who-link"
                                data-who=i.to_string()
                                style=style
                                title=tip
                                on:click=move |_| show_sender(sender.clone(), node.clone())
                            >
                                {who.clone()}
                                {(!located).then(|| view! { " "<span class="who-noloc" aria-hidden="true">"?"</span> })}
                            </button>
                        </div>
                    }
                    .into_any()
                }
            };
            let reply_btn = m.sender.clone().map(|s| {
                let mm = m.clone();
                view! {
                    <button
                        class="reply"
                        data-reply=i.to_string()
                        title=format!("Reply to {s}")
                        aria-label=format!("Reply to {s}")
                        inner_html=REPLY_ICON
                        on:click=move |_| reply(&mm)
                    ></button>
                }
            });
            view! {
                {sep}
                <div class="msg-in">
                    <div class="bubble">
                        {who_view}
                        <div class="text">{m.text.clone()}</div>
                        <div class="meta">{meta.join(" · ")}</div>
                    </div>
                    {reply_btn}
                </div>
            }
            .into_any()
        })
        .collect_view()
        .into_any()
}

fn title_view() -> AnyView {
    let c = cs();
    if c.not_found.get() {
        return view! { <span class="muted">"Conversation not found"</span> }.into_any();
    }
    let Some(t) = c.thread.get() else {
        return view! { <span class="muted">"Pick a channel or conversation"</span> }.into_any();
    };
    let n = t.messages.len();
    let sub = format!(
        "{} · {n} message{}",
        if t.kind == "channel" { "channel" } else { "direct messages" },
        if n == 1 { "" } else { "s" }
    );
    let title = if t.kind == "channel" {
        format!("# {}", t.title).into_any()
    } else {
        let (name, node) = (t.title.clone(), t.node.clone());
        view! {
            <button class="who-link" data-who="title" on:click=move |_| show_sender(name.clone(), node.clone())>
                {t.title.clone()}
            </button>
        }
        .into_any()
    };
    view! {
        <a href="#chat" class="back only-phone" aria-label="Back to conversations">"←"</a>
        <span>{title}</span>
        <span class="sub">{sub}</span>
    }
    .into_any()
}

// ------------------------------------------------------------------ compose

#[derive(Clone, PartialEq, Debug)]
enum Compose {
    None,
    ReadOnly,
    Form(String),
}

fn on_send(ev: web_sys::SubmitEvent) {
    ev.prevent_default();
    let c = cs();
    let Some((kind, id)) = c.current.get_untracked() else { return };
    let Some(bx) = compose_box() else { return };
    c.sending.set(true);
    c.send_err.set(None);
    let text = bx.value().trim().to_string();
    let body = if kind == "ch" {
        json!({ "text": text, "channel": id.parse::<i64>().unwrap_or(-1) })
    } else {
        json!({ "text": text, "dm": id })
    };
    spawn_local(async move {
        match post("api/send", body).await {
            Ok(_) => {
                bx.set_value("");
                c.text.set(String::new());
                let _ = load_thread().await;
                if let Some(b) = messages_box() {
                    b.set_scroll_top(b.scroll_height());
                }
                spawn_local(async {
                    let _ = load_list().await;
                });
            }
            Err(e) => {
                c.send_err.set(Some(e.message));
                if matches!(e.status, Some(401) | Some(403)) {
                    refresh_auth().await;
                }
            }
        }
        c.sending.set(false);
    });
}

fn compose_view(mode: Compose) -> AnyView {
    let c = cs();
    match mode {
        Compose::None => ().into_any(),
        Compose::ReadOnly => view! {
            <span class="muted small">
                "Read-only. "<button class="link" id="compose-login" on:click=move |_| open_login_dialog()>"Log in"</button>" to send."
            </span>
        }
        .into_any(),
        Compose::Form(key) => {
            // A new conversation starts with an empty box (kept across refreshes of the same one).
            c.text.set(String::new());
            c.send_err.set(None);
            let t = c.thread.get_untracked();
            let where_ = t
                .as_ref()
                .map(|t| if t.kind == "channel" { format!("# {} (everyone on this channel)", t.title) } else { t.title.clone() })
                .unwrap_or_default();
            let max = move || c.thread.with(|t| t.as_ref().map_or(0, |t| t.max_bytes));
            let n = move || utf8_len_trimmed(&c.text.get()) as i64;
            view! {
                <form data-key=key on:submit=on_send>
                    <textarea
                        name="text"
                        rows="2"
                        placeholder=format!("Message {where_}")
                        required
                        on:input=move |ev| c.text.set(event_target_value(&ev))
                        on:keydown=move |e: web_sys::KeyboardEvent| {
                            if e.key() == "Enter" && !e.shift_key() {
                                e.prevent_default();
                                if let Some(f) = e
                                    .target()
                                    .and_then(|t| t.dyn_into::<HtmlTextAreaElement>().ok())
                                    .and_then(|t| t.form())
                                {
                                    let _ = f.request_submit();
                                }
                            }
                        }
                    ></textarea>
                    <div class="row">
                        <span class="limit muted small" class:over=move || { n() > max() } data-max=move || max().to_string()>
                            {move || format!("{} / {} bytes", n(), max())}
                        </span>
                        <span class="send-error small" hidden=move || c.send_err.get().is_none()>
                            {move || c.send_err.get().unwrap_or_default()}
                        </span>
                        <button type="submit" class="btn primary" disabled=move || { c.sending.get() || n() == 0 || n() > max() }>
                            "Send"
                        </button>
                    </div>
                </form>
            }
            .into_any()
        }
    }
}

// ------------------------------------------------------------------ advert
// "Advert" announces this node, like the phone app's button: zero hop reaches only radios in
// direct range; flood is passed on by every repeater (the server allows one every 5 minutes).

async fn send_advert(flood: bool) {
    let c = cs();
    c.advert.set(Advert { choosing: false, busy: true, msg: String::new(), error: false });
    let what = if flood { "Flood advert" } else { "Zero-hop advert" };
    let res: Result<(String, bool), String> = async {
        let r = post("api/radio/advert", json!({ "flood": flood })).await.map_err(|e| e.message)?;
        let id = r.get("id").map(|v| crate::api::js_str(Some(v))).unwrap_or_default();
        let mut j = json!({ "status": "queued" });
        for _ in 0..20 {
            let st = j["status"].as_str().unwrap_or("");
            if st != "queued" && st != "running" {
                break;
            }
            sleep(1000).await;
            if let Ok((_, Some(v))) = get::<serde_json::Value>(&format!("api/radio/job?id={id}")).await {
                j = v;
            }
        }
        Ok(match j["status"].as_str().unwrap_or("") {
            "done" => (format!("✓ {what} sent {}", locale_time(now_s())), false),
            "failed" => (format!("✗ {what} failed: {}", crate::api::js_str(j.get("error"))), true),
            _ => (format!("{what} is queued; the radio is busy."), false),
        })
    }
    .await;
    let (msg, error) = res.unwrap_or_else(|e| (format!("✗ {e}"), true));
    c.advert.set(Advert { choosing: false, busy: false, msg, error });
}

fn advert_view() -> AnyView {
    let c = cs();
    if !fully_logged_in() {
        return ().into_any();
    }
    let a = c.advert.get();
    let status = (!a.msg.is_empty())
        .then(|| view! { <p class=if a.error { "small error-text" } else { "small muted" }>{a.msg.clone()}</p> });
    let body = if a.choosing {
        view! {
            <p class="small muted">"Announce this node to:"</p>
            <div class="advert-choices">
                <button class="btn" data-advert="zero" title="Only radios in direct range hear it" on:click=move |_| spawn_local(send_advert(false))>
                    "Zero hop"<span>"nearby only"</span>
                </button>
                <button class="btn" data-advert="flood" title="Every repeater passes it on" on:click=move |_| spawn_local(send_advert(true))>
                    "Flood"<span>"whole network"</span>
                </button>
                <button class="btn" data-advert="cancel" on:click=move |_| c.advert.update(|a| a.choosing = false)>"Cancel"</button>
            </div>
            {status}
        }
        .into_any()
    } else {
        view! {
            <button
                class="btn"
                data-advert="open"
                disabled=a.busy
                on:click=move |_| c.advert.update(|a| {
                    a.choosing = true;
                    a.msg.clear();
                    a.error = false;
                })
            >
                {if a.busy { "Sending advert…" } else { "Send advert" }}
            </button>
            {status}
        }
        .into_any()
    };
    body
}

// ------------------------------------------------------------------ the view

fn list_view() -> AnyView {
    let c = cs();
    let Some(d) = c.list.get() else { return ().into_any() };
    let sel = c.sel.get();
    let now = c.now.get().max(now_s());
    let active = |kind: &str, id: &str| sel.as_ref().is_some_and(|(k, i)| k == kind && i == id);
    let chans = d
        .channels
        .iter()
        .map(|ch| {
            let cls = if active("ch", &ch.idx.to_string()) { "conv active" } else { "conv " };
            view! {
                <a class=cls href=format!("#chat/ch/{}", ch.idx)>
                    <div class="top">
                        <span class="name">{format!("# {}", ch.name)}<span class="count">{ch.messages}</span></span>
                        <span class="when">{ago(ch.last_at, now)}</span>
                    </div>
                    <div class="preview">{ch.last_text.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "no messages yet".into())}</div>
                </a>
            }
        })
        .collect_view();
    let dms = d
        .dms
        .iter()
        .map(|dm| {
            let cls = if active("dm", &dm.prefix) { "conv active" } else { "conv " };
            view! {
                <a class=cls href=format!("#chat/dm/{}", dm.prefix)>
                    <div class="top">
                        <span class="name">{dm.name.clone()}<span class="count">{dm.messages}</span></span>
                        <span class="when">{ago(dm.last_at, now)}</span>
                    </div>
                    <div class="preview">{dm.last_text.clone().unwrap_or_default()}</div>
                </a>
            }
        })
        .collect_view();
    let locked = (!d.encrypted.is_empty()).then(|| {
        view! {
            <h3>"Heard, not readable"</h3>
            <p class="hint muted">"Other channels on the air. Adding their key to the radio would make them readable."</p>
            {d.encrypted.iter().map(|e| view! {
                <div class="conv locked" title="Channel traffic encrypted with a key this radio doesn't have">
                    <div class="top">
                        <span class="name">{format!("🔒 channel ID {}", e.hash)}</span>
                        <span class="when">{ago(e.last_at, now)}</span>
                    </div>
                    <div class="preview">{format!("{} packet{} heard, can't be read", e.packets, if e.packets == 1 { "" } else { "s" })}</div>
                </div>
            }).collect_view()}
        }
    });
    view! {
        <div id="advert-bar">{advert_view}</div>
        <h3>"Channels"</h3>
        {if d.channels.is_empty() {
            view! { <p class="hint muted">"No channels configured on the radio."</p> }.into_any()
        } else {
            chans.into_any()
        }}
        <h3>"Direct messages"</h3>
        {if d.dms.is_empty() {
            view! { <p class="hint muted">"No direct messages to this node yet."</p> }.into_any()
        } else {
            dms.into_any()
        }}
        {locked}
    }
    .into_any()
}

#[component]
pub fn ChatView(hidden: Signal<bool>) -> impl IntoView {
    let c = cs();
    let compose = Memo::new(move |_| {
        let a = auth();
        let cur = c.current.get();
        let has_thread = c.thread.with(|t| t.is_some());
        match cur {
            Some((k, id)) if has_thread => {
                if !a.logged_in || a.must_change {
                    Compose::ReadOnly
                } else {
                    Compose::Form(format!("{k}/{id}"))
                }
            }
            _ => Compose::None,
        }
    });
    view! {
        <main id="view-chat" class="view" class:has-thread=move || c.has_thread.get() hidden=hidden>
            <aside id="chat-list">{list_view}</aside>
            <section id="chat-thread">
                <header id="chat-title">{title_view}</header>
                <div id="chat-messages">{messages_view}</div>
                <footer id="compose">{move || compose_view(compose.get())}</footer>
            </section>
        </main>
    }
}
