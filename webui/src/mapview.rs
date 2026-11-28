//! Map view: MapLibre + self-hosted Protomaps PMTiles basemap, the node browser (search, filters,
//! sort, list; a pull-up sheet on phones) and the node card with its Message | Route | Telemetry
//! tabs, trace / find route and telemetry requests.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{json, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::api::{MapData, MapNode, NodeDetail, NodeInfo, Route, Thread};
use crate::auth::fully_logged_in;
use crate::ml;
use crate::route_layout::{layout_route, Stop, StopKind};
use crate::telem_logic;
use crate::text::{ago_map as ago, esc, hops as hops_word, js_round, num};
use crate::util::*;

const REFRESH_MS: i32 = 60_000;
const BASEMAP: &str = "pmtiles:///tiles/basemap.pmtiles";

#[derive(Clone, Debug, PartialEq)]
pub struct Selected {
    pub key: String,
    pub detail: Arc<NodeDetail>,
    pub route_idx: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DmEntry {
    at: f64,
    thread: Option<Arc<Thread>>,
}

#[derive(Clone, Copy)]
pub struct Ms {
    pub data: RwSignal<Option<Arc<MapData>>>,
    pub selected: RwSignal<Option<Selected>>,
    /// The card opens small (name and one summary line); "…" shows the rest. Stays open across
    /// refreshes of the same node; a new node starts small.
    pub expanded: RwSignal<bool>,
    /// Which tab (message | route | telemetry). Kept across nodes.
    pub tab: RwSignal<&'static str>,
    dms: RwSignal<HashMap<String, DmEntry>>,
    q: RwSignal<String>,
    ftype: RwSignal<String>,
    fsource: RwSignal<String>,
    fsort: RwSignal<String>,
    legend_open: RwSignal<bool>,
    pub sheet_open: RwSignal<bool>,
    loading: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    /// Re-render "time ago" texts.
    now: RwSignal<f64>,
}

struct Colors {
    repeater: String,
    chat: String,
    room: String,
    sensor: String,
    link: String,
    accent: String,
    dark: bool,
}

thread_local! {
    static MS: Ms = Ms {
        data: RwSignal::new(None),
        selected: RwSignal::new(None),
        expanded: RwSignal::new(false),
        tab: RwSignal::new("message"),
        dms: RwSignal::new(HashMap::new()),
        q: RwSignal::new(String::new()),
        ftype: RwSignal::new(String::new()),
        fsource: RwSignal::new(String::new()),
        fsort: RwSignal::new("distance".into()),
        legend_open: RwSignal::new(false),
        sheet_open: RwSignal::new(false),
        loading: RwSignal::new(true),
        error: RwSignal::new(None),
        now: RwSignal::new(0.0),
    };
    static MAP: RefCell<Option<ml::MlMap>> = const { RefCell::new(None) };
    static POPUP: RefCell<Option<ml::Popup>> = const { RefCell::new(None) };
    static COLORS: RefCell<Option<Colors>> = const { RefCell::new(None) };
    static MAP_READY: Cell<bool> = const { Cell::new(false) };
    static PENDING_NODE: RefCell<Option<String>> = const { RefCell::new(None) };
    static TELEM_TIMER: Timer = const { Timer::new() };
    static ROUTE_TIMER: Timer = const { Timer::new() };
    static SWIPE_Y: Cell<Option<f64>> = const { Cell::new(None) };
}

pub fn ms() -> Ms {
    MS.with(|s| *s)
}

fn with_map<R>(f: impl FnOnce(&ml::MlMap) -> R) -> Option<R> {
    MAP.with(|m| m.borrow().as_ref().map(f))
}

fn colors<R>(f: impl FnOnce(&Colors) -> R) -> R {
    COLORS.with(|c| {
        if c.borrow().is_none() {
            *c.borrow_mut() = Some(Colors {
                repeater: css_var("--repeater"),
                chat: css_var("--chat"),
                room: css_var("--room"),
                sensor: css_var("--sensor"),
                link: css_var("--link"),
                accent: css_var("--accent"),
                dark: dark(),
            });
        }
        f(c.borrow().as_ref().unwrap())
    })
}

/// A node type's colour from app.css (`TYPE_COLORS[t] || '#6b7280'`).
pub fn type_color(t: &str) -> String {
    let c = colors(|c| match t {
        "repeater" => c.repeater.clone(),
        "chat" => c.chat.clone(),
        "room" => c.room.clone(),
        "sensor" => c.sensor.clone(),
        _ => String::new(),
    });
    if c.is_empty() {
        "#6b7280".into()
    } else {
        c
    }
}

pub fn type_badge(t: &str) -> impl IntoView {
    view! { <span class="type" style=format!("background:{}", type_color(t))>{t.to_string()}</span> }
}

fn type_badge_html(t: &str) -> String {
    format!(r#"<span class="type" style="background:{}">{}</span>"#, type_color(t), esc(t))
}

fn route_text(n: &MapNode) -> AnyView {
    if n.source == "contacts" && !n.route_known {
        return "from the radio's contact list (route unknown)".into_any();
    }
    let route = if n.route.is_empty() {
        "direct".to_string()
    } else {
        format!("{} → {} → you", n.name, n.route.join(" → "))
    };
    if n.source == "contacts" {
        view! { {route}" "<i>"(contact list)"</i> }.into_any()
    } else if n.route.is_empty() {
        "heard directly".into_any()
    } else {
        route.into_any()
    }
}

// ------------------------------------------------------------------ GeoJSON

fn fc(features: Vec<Value>) -> Value {
    json!({ "type": "FeatureCollection", "features": features })
}

fn node_features(d: &MapData) -> Value {
    fc(d.nodes
        .iter()
        .map(|n| {
            json!({ "type": "Feature", "geometry": { "type": "Point", "coordinates": [n.lon, n.lat] },
                    "properties": { "pubkey": n.pubkey, "name": n.name, "type": n.type_, "color": type_color(&n.type_) } })
        })
        .collect())
}

fn link_features(d: &MapData) -> Value {
    let max = d.links.iter().map(|l| l.count).fold(1.0, f64::max);
    fc(d.links
        .iter()
        .map(|l| {
            json!({ "type": "Feature", "geometry": { "type": "LineString", "coordinates": [l.a, l.b] },
                    "properties": { "count": l.count, "weight": l.count.ln_1p() / max.ln_1p() } })
        })
        .collect())
}

fn home_feature(d: &MapData) -> Value {
    fc(d.home
        .iter()
        .map(|h| json!({ "type": "Feature", "geometry": { "type": "Point", "coordinates": [h.lon, h.lat] }, "properties": {} }))
        .collect())
}

fn set_source(id: &str, data: &Value) {
    with_map(|m| {
        if let Some(s) = m.get_source(id) {
            s.set_data(&to_js(data));
        }
    });
}

// ------------------------------------------------------------------ route view

fn hop_text(status: &str) -> &'static str {
    match status {
        "located" => "repeater",
        "no-location" => "repeater, location not shared",
        "ambiguous" => "several repeaters share this ID",
        "unknown" => "repeater not heard advertising yet",
        _ => "undefined",
    }
}

fn hop_label(h: &crate::api::Hop) -> String {
    if h.status == "ambiguous" {
        return h.names.join(" | ");
    }
    if let Some(n) = h.names.first() {
        return n.clone();
    }
    format!("#{}", h.hash)
}

fn node_name(n: &NodeInfo) -> String {
    n.name.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| n.pubkey.chars().take(12).collect())
}

/// The stops of one route, origin first and home last, laid out.
fn route_stops(detail: &NodeDetail, route: &Route) -> Vec<Stop> {
    let n = &detail.node;
    let mut stops = vec![Stop {
        kind: StopKind::Origin,
        n: 0,
        label: node_name(n),
        sub: if n.lat.is_none() { "location not shared".into() } else { n.node_type.clone().unwrap_or_default() },
        lat: n.lat,
        lon: n.lon,
        placed: false,
    }];
    for (i, h) in route.hops.iter().enumerate() {
        stops.push(Stop {
            kind: StopKind::Hop,
            n: i + 1,
            label: hop_label(h),
            sub: format!("{} · ID {}", hop_text(&h.status), h.hash),
            lat: h.lat,
            lon: h.lon,
            placed: false,
        });
    }
    if let Some(home) = &detail.home {
        stops.push(Stop {
            kind: StopKind::Home,
            n: 0,
            label: "you".into(),
            sub: "listening node".into(),
            lat: Some(home.lat),
            lon: Some(home.lon),
            placed: false,
        });
    }
    layout_route(&stops)
}

fn route_features(stops: &[Stop]) -> (Value, Value) {
    let mut lines = vec![];
    for w in stops.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if a.lat.is_none() || b.lat.is_none() {
            continue;
        }
        lines.push(json!({ "type": "Feature",
            "geometry": { "type": "LineString", "coordinates": [[a.lon, a.lat], [b.lon, b.lat]] },
            // A leg touching a black box is drawn dashed: we know the order, not the geometry.
            "properties": { "dashed": a.placed || b.placed } }));
    }
    let points = stops
        .iter()
        .filter(|s| s.lat.is_some() && s.kind != StopKind::Home)
        .map(|s| {
            let label = if s.kind == StopKind::Hop { format!("{}. {}", s.n, s.label) } else { s.label.clone() };
            json!({ "type": "Feature", "geometry": { "type": "Point", "coordinates": [s.lon, s.lat] },
                    "properties": { "kind": s.kind.as_str(), "placed": s.placed, "label": label } })
        })
        .collect();
    (fc(lines), fc(points))
}

fn draw_route() -> Option<Vec<Stop>> {
    let sel = ms().selected.get_untracked();
    let Some(sel) = sel else {
        set_source("route-lines", &fc(vec![]));
        set_source("route-points", &fc(vec![]));
        return None;
    };
    let route = sel.detail.routes.get(sel.route_idx)?;
    let stops = route_stops(&sel.detail, route);
    let (l, p) = route_features(&stops);
    set_source("route-lines", &l);
    set_source("route-points", &p);
    Some(stops)
}

fn fit_stops(stops: Option<Vec<Stop>>) {
    let pts: Vec<(f64, f64)> = stops.unwrap_or_default().iter().filter_map(|s| Some((s.lon?, s.lat?))).collect();
    if pts.len() < 2 {
        return;
    }
    fit(&pts, json!({ "padding": { "top": 60, "bottom": 60, "left": 60, "right": 60 }, "maxZoom": 13 }));
}

/// fitBounds over (lon, lat) points (as LngLatBounds.extend would collect them).
fn fit(pts: &[(f64, f64)], opts: Value) {
    let (mut w, mut s, mut e, mut n) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (lon, lat) in pts {
        w = w.min(*lon);
        e = e.max(*lon);
        s = s.min(*lat);
        n = n.max(*lat);
    }
    with_map(|m| m.fit_bounds(&to_js(&json!([[w, s], [e, n]])), &to_js(&opts)));
}

// ------------------------------------------------------------------ selection

#[derive(Clone, Copy, Default)]
pub struct SelectOpts {
    pub fly: bool,
    pub keep_route: bool,
    pub center: bool,
}

pub async fn select(key: String, o: SelectOpts) {
    if key.is_empty() {
        return;
    }
    let s = ms();
    let url = format!("api/node?key={}", js_sys::encode_uri_component(&key));
    let detail: NodeDetail = match get_ok(&url).await {
        Ok(d) => d,
        Err(e) => {
            web_sys::console::error_2(&"select failed".into(), &e.into());
            return;
        }
    };
    let prev = s.selected.get_untracked();
    let same = prev.as_ref().is_some_and(|p| p.key == key);
    let route_idx = if o.keep_route && same {
        (prev.unwrap().route_idx as i64).min(detail.routes.len() as i64 - 1)
    } else {
        0
    };
    if !same {
        s.expanded.set(false);
    }
    s.now.set(now_s());
    s.selected.set(Some(Selected { key, detail: Arc::new(detail), route_idx: route_idx.max(0) as usize }));
    let stops = draw_route();
    tick().await; // the card has rendered; centring needs its height
    if o.center {
        if let Some(sel) = s.selected.get_untracked() {
            center_on(&sel.detail.node);
        }
    } else if o.fly {
        fit_stops(stops);
    }
}

fn select_bg(key: String, o: SelectOpts) {
    spawn_local(select(key, o));
}

fn clear_selection() {
    ms().selected.set(None);
    draw_route();
}

/// Centre the map on one node, zoomed in. On phones the card sits at the bottom of the map, so
/// the node is centred in the space above it.
fn center_on(n: &NodeInfo) {
    let (Some(lat), Some(lon)) = (n.lat, n.lon) else { return };
    with_map(|m| {
        m.resize(); // the map may just have come back from being hidden during a search
        let card = by_id::<web_sys::HtmlElement>("route-card");
        let below = match card {
            Some(c) if is_phone() && !c.hidden() => c.offset_height() as f64 + 16.0,
            _ => 0.0,
        };
        m.fly_to(&to_js(&json!({
            "center": [lon, lat], "zoom": m.get_zoom().max(12.0),
            "padding": { "top": 0, "bottom": below, "left": 0, "right": 0 }, "duration": 800
        })));
    });
}

// ------------------------------------------------------------------ trace / find route, telemetry

fn busy(status: &str) -> bool {
    status == "queued" || status == "running"
}

fn poll_route_job(key: String) {
    ROUTE_TIMER.with(|t| t.clear());
    spawn_local(async move {
        if ms().selected.get_untracked().is_none_or(|s| s.key != key) {
            return;
        }
        select(key.clone(), SelectOpts { keep_route: true, ..Default::default() }).await; // refreshes routes and the job
        let running = ms()
            .selected
            .get_untracked()
            .and_then(|s| s.detail.route_job.as_ref().map(|j| busy(&j.status)))
            .unwrap_or(false);
        if running {
            ROUTE_TIMER.with(|t| t.set(1500, move || poll_route_job(key)));
        }
    });
}

fn start_route_job() {
    let Some(sel) = ms().selected.get_untracked() else { return };
    let key = sel.key.clone();
    spawn_local(async move {
        if let Err(e) = post("api/radio/trace", json!({ "key": key })).await {
            ms().selected.update(|s| {
                if let Some(s) = s {
                    let d = Arc::make_mut(&mut s.detail);
                    d.route_job = Some(crate::api::RouteJob {
                        status: "failed".into(),
                        kind: Some(d.node.route_action.clone()),
                        error: Some(e.message),
                        ..Default::default()
                    });
                }
            });
            return;
        }
        poll_route_job(key);
    });
}

fn poll_telemetry(key: String) {
    TELEM_TIMER.with(|t| t.clear());
    spawn_local(async move {
        if ms().selected.get_untracked().is_none_or(|s| s.key != key) {
            return;
        }
        select(key.clone(), SelectOpts { keep_route: true, ..Default::default() }).await;
        let running = ms()
            .selected
            .get_untracked()
            .and_then(|s| s.detail.telemetry.as_ref().and_then(|t| t.job.as_ref().map(|j| busy(&j.status))))
            .unwrap_or(false);
        if running {
            TELEM_TIMER.with(|t| t.set(1500, move || poll_telemetry(key)));
        }
    });
}

fn telemetry_action(ask: bool) {
    let Some(sel) = ms().selected.get_untracked() else { return };
    let key = sel.key.clone();
    let watched = sel.detail.telemetry.as_ref().is_some_and(|t| t.watched);
    spawn_local(async move {
        let r = if ask {
            post("api/radio/telemetry", json!({ "key": key })).await
        } else {
            post("api/telemetry/watch", json!({ "key": key, "on": !watched })).await
        };
        if let Err(e) = r {
            ms().selected.update(|s| {
                if let Some(s) = s {
                    let d = Arc::make_mut(&mut s.detail);
                    if let Some(t) = d.telemetry.as_mut() {
                        t.job = Some(crate::api::RemoteJob { status: "failed".into(), error: Some(e.message), ..Default::default() });
                    }
                }
            });
            return;
        }
        poll_telemetry(key);
    });
}

// ------------------------------------------------------------------ node card

fn snr_class(snr: f64) -> &'static str {
    if snr >= 5.0 {
        "good"
    } else if snr >= -5.0 {
        "ok"
    } else {
        "weak"
    }
}

fn card_tabs(node: &NodeInfo) -> Vec<(&'static str, &'static str)> {
    let mut v = vec![];
    if node.node_type.as_deref() == Some("chat") {
        v.push(("message", "Message"));
    }
    v.push(("route", "Route"));
    v.push(("telemetry", "Telemetry"));
    v
}

fn route_tab_label(r: &Route) -> String {
    let h = if r.hops.is_empty() { "direct".to_string() } else { hops_word(r.hops.len()) };
    let src = if r.source == "contacts" { "contact list".to_string() } else { format!("{}x", r.heard) };
    format!("{h} · {src}")
}

/// Message tab: the last few direct messages with this node, and the way into the conversation.
fn message_view(node: &NodeInfo, now: f64) -> AnyView {
    let s = ms();
    let prefix: String = node.pubkey.chars().take(12).collect();
    let name = node.name.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| "this node".into());
    let cached = s.dms.with(|m| m.get(&node.pubkey).cloned());
    if cached.as_ref().is_none_or(|c| now_ms() - c.at > 20_000.0) {
        let (key, p) = (node.pubkey.clone(), prefix.clone());
        spawn_local(load_dms(key, p));
    }
    let thread = cached.and_then(|c| c.thread);
    let msgs: Vec<crate::api::Msg> = thread
        .as_ref()
        .map(|t| t.messages.iter().skip(t.messages.len().saturating_sub(3)).cloned().collect())
        .unwrap_or_default();
    let list = if thread.is_none() {
        view! { <p class="small muted">"Loading…"</p> }.into_any()
    } else if !msgs.is_empty() {
        let name = name.clone();
        view! {
            <div class="dm-peek">
                {msgs.into_iter().map(|m| {
                    let who = if m.mine { "you".to_string() } else { name.clone() };
                    view! {
                        <div class=if m.mine { "mine" } else { "" }>
                            <span class="muted small">{format!("{who} · {}", ago(Some(m.received_at), now))}</span>
                            <div>{m.text}</div>
                        </div>
                    }
                }).collect_view()}
            </div>
        }
        .into_any()
    } else {
        view! { <p class="small muted">"No direct messages with this node yet."</p> }.into_any()
    };
    let has = thread.as_ref().is_some_and(|t| !t.messages.is_empty());
    let label = if has { "Open conversation".to_string() } else { format!("Message {name}") };
    view! {
        {list}
        <p><a class="btn primary" href=format!("#chat/dm/{prefix}")>{label}</a></p>
    }
    .into_any()
}

async fn load_dms(key: String, prefix: String) {
    let s = ms();
    s.dms.update(|m| {
        let old = m.get(&key).and_then(|e| e.thread.clone());
        m.insert(key.clone(), DmEntry { at: now_ms(), thread: old });
    });
    let thread = match get::<Thread>(&format!("api/chat?dm={prefix}")).await {
        Ok((_, Some(t))) => t,
        _ => Thread::default(), // 404: no conversation yet
    };
    s.dms.update(|m| {
        m.insert(key, DmEntry { at: now_ms(), thread: Some(Arc::new(thread)) });
    });
}

fn route_job_view(detail: &NodeDetail, now: f64) -> AnyView {
    if !fully_logged_in() {
        return ().into_any();
    }
    let trace = detail.node.route_action == "trace"; // repeater with a known route; else discover
    let j = detail.route_job.as_ref();
    let is_busy = j.is_some_and(|j| busy(&j.status));
    let label = match (is_busy, trace) {
        (true, true) => "Tracing…",
        (true, false) => "Finding route…",
        (false, true) => "Trace route",
        (false, false) => "Find route",
    };
    let help = if trace {
        "Sends a probe along the known route and back; each repeater reports how well it heard the previous one."
    } else {
        "Asks the node for its route (flooded request). After that, repeaters can be traced."
    };
    let mut parts: Vec<AnyView> = vec![];
    if let Some(j) = j {
        if is_busy {
            let t = if j.stage.as_deref() == Some("sent") { "Sent, waiting for the answer…" } else { "Waiting for the radio…" };
            parts.push(view! { <p class="small muted">{format!("⏳ {t}")}</p> }.into_any());
        } else if j.status == "failed" {
            let what = if j.kind.as_deref() == Some("trace") { "Trace" } else { "Route search" };
            parts.push(
                view! { <p class="small error-text">{format!("✗ {what} failed: {}", j.error.clone().unwrap_or_default())}</p> }
                    .into_any(),
            );
        } else if j.status == "done" && j.legs.is_some() {
            let legs = j.legs.clone().unwrap();
            parts.push(
                view! {
                    <p class="small muted">{format!("Trace {}: signal per link (SNR, dB)", ago(j.done_at, now))}</p>
                    <ol class="legs">
                        {legs.into_iter().map(|l| {
                            let snr = l.snr.map(num).unwrap_or_else(|| "null".into());
                            view! {
                                <li>
                                    <span>{format!("{} → {}", l.from, l.to)}</span>
                                    <b class=format!("snr {}", snr_class(l.snr.unwrap_or(0.0)))>{snr}</b>
                                </li>
                            }
                        }).collect_view()}
                    </ol>
                }
                .into_any(),
            );
        } else if j.status == "done" && j.kind.as_deref() == Some("discover") {
            let when = ago(j.done_at, now);
            parts.push(match &j.out_path {
                None => view! {
                    <p class="small muted">{format!("Route search {when}: the node answered, but no route was returned.")}</p>
                }
                .into_any(),
                Some(r) => {
                    let text = if r.is_empty() {
                        "direct, no repeaters".to_string()
                    } else {
                        let name = detail.node.name.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| "node".into());
                        format!("you → {} → {name}", r.join(" → "))
                    };
                    view! { <p class="small">{format!("✓ Route found {when}: {text}")}</p> }.into_any()
                }
            });
        }
        if j.status == "done" {
            if let Some(late) = j.late_s.filter(|x| *x != 0.0) {
                parts.push(view! { <p class="small muted">{format!("The answer came late, after {} s.", num(late))}</p> }.into_any());
            }
        }
    }
    view! {
        <div class="route-job">
            <button class="btn primary" data-route-job="" title=help disabled=is_busy on:click=move |_| start_route_job()>{label}</button>
            {parts}
        </div>
    }
    .into_any()
}

/// Asking is a one-off: the answer is shown here and not stored. "Log every hour" stores it
/// (and the answers after it) and adds the node to the Telemetry tab.
fn telemetry_view(detail: &NodeDetail, now: f64) -> AnyView {
    let Some(t) = detail.telemetry.as_ref() else { return ().into_any() };
    let prefix: String = detail.node.pubkey.chars().take(12).collect();
    let j = t.job.as_ref();
    let is_busy = j.is_some_and(|j| busy(&j.status));
    let result: AnyView = match j {
        Some(j) if is_busy => {
            let s = if j.stage.as_deref() == Some("sent") { "Asked, waiting for the answer…" } else { "Waiting for the radio…" };
            view! { <p class="small muted">{format!("⏳ {s}")}</p> }.into_any()
        }
        Some(j) if j.status == "failed" => {
            view! { <p class="small error-text">{format!("✗ {}", j.error.clone().unwrap_or_default())}</p> }.into_any()
        }
        Some(j) if j.status == "done" => {
            let values = j.readings.clone().unwrap_or_default();
            let all: Vec<(i64, &str)> = values.iter().map(|v| (v.channel, v.metric.as_str())).collect();
            let rows: Vec<(String, String)> = values
                .iter()
                .map(|v| {
                    (telem_logic::label(v.channel, &v.metric, &all), telem_logic::fmt(&v.metric, v.unit.as_deref(), v.value, true))
                })
                .collect();
            if rows.is_empty() {
                view! { <p class="small muted">{format!("It answered {}, but shared no readings.", ago(j.done_at, now))}</p> }
                    .into_any()
            } else {
                let late = j.late_s.filter(|x| *x != 0.0).map(|l| format!(" (late, after {} s)", num(l))).unwrap_or_default();
                view! {
                    <p class="small muted">{format!("Answer {}{late}:", ago(j.done_at, now))}</p>
                    <dl class="telem-vals">
                        {rows.into_iter().map(|(k, v)| view! { <dt>{k}</dt><dd>{v}</dd> }).collect_view()}
                    </dl>
                }
                .into_any()
            }
        }
        _ => ().into_any(),
    };
    let logged_in = fully_logged_in();
    let watched = t.watched;
    let buttons = logged_in.then(|| {
        view! {
            <button class="btn" data-telem="ask" disabled=is_busy on:click=move |_| telemetry_action(true)>
                {if is_busy { "Asking…" } else { "Request telemetry" }}
            </button>
            " "
            <button class="btn" data-telem="log" on:click=move |_| telemetry_action(false)>
                {if watched { "Stop logging" } else { "Log every hour" }}
            </button>
        }
    });
    let mut notes = vec![];
    if t.watched {
        notes.push(format!("Logged every {} minutes.", num(js_round(t.interval_s.filter(|x| *x != 0.0).unwrap_or(3600.0) / 60.0))));
    }
    if !t.in_contacts {
        notes.push("Not in the radio's contact list at the last import; the radio can only ask its contacts.".into());
    }
    let link = (t.watched || t.logged_readings != 0).then(|| {
        view! { <p class="small"><a href=format!("#telemetry/{prefix}")>"Open in the Telemetry tab"</a></p> }
    });
    view! {
        <div class="telem-box">
            <p class="small muted">
                "Battery and sensors, if the node shares them. Asking does not store anything; \"Log every hour\" does, and adds it to the Telemetry tab."
            </p>
            <div class="telem-btns">{buttons}</div>
            {(!logged_in).then(|| view! { <p class="small muted">"Log in to ask this node for its telemetry."</p> })}
            {result}
            {notes.into_iter().map(|n| view! { <p class="small muted">{n}</p> }).collect_view()}
            {link}
        </div>
    }
    .into_any()
}

fn card_inner() -> AnyView {
    let s = ms();
    let Some(sel) = s.selected.get() else { return ().into_any() };
    let expanded = s.expanded.get();
    let now = s.now.get().max(now_s());
    let detail = sel.detail.clone();
    let node = &detail.node;
    let routes = &detail.routes;
    let route = routes.get(sel.route_idx);
    let where_ = match node.miles {
        Some(mi) => format!("{} mi {}", num(mi), node.dir.clone().unwrap_or_else(|| "undefined".into())),
        None => "location not shared".into(),
    };
    let hops_text = match route {
        Some(r) if r.hops.is_empty() => "direct".to_string(),
        Some(r) => hops_word(r.hops.len()),
        None => "? hops".into(),
    };
    let contact_only = node.receptions == 0 && node.from_contacts;
    let heard_text =
        if contact_only { "contact list, not heard live yet".to_string() } else { format!("heard {}", ago(node.last_heard, now)) };
    let tabs = card_tabs(node);
    let cur = s.tab.get();
    let tab = if tabs.iter().any(|(k, _)| *k == cur) { cur } else { "route" };
    let node_type = node.node_type.clone().unwrap_or_default();

    let head = view! {
        <div class="card-head">
            <div>
                <b>{node_name(node)}</b>
                {type_badge(&node_type)}
                <div class="muted small">{format!("{where_} · {hops_text} · {heard_text}")}</div>
            </div>
            <div class="card-btns">
                <button
                    class="more"
                    title=if expanded { "Less" } else { "More: messages, route, telemetry" }
                    aria-expanded=expanded.to_string()
                    on:click=move |_| s.expanded.update(|e| *e = !*e)
                >
                    "…"
                </button>
                <button class="close" title="close" on:click=move |_| clear_selection()>"×"</button>
            </div>
        </div>
    };
    if !expanded {
        return head.into_any();
    }
    let since = if contact_only {
        format!("last advert {}", ago(node.last_heard, now))
    } else {
        format!("first heard {}", ago(node.first_heard, now))
    };
    let tab_buttons = tabs
        .iter()
        .map(|(k, l)| {
            let k = *k;
            view! {
                <button
                    role="tab"
                    data-ctab=k
                    aria-selected=(tab == k).to_string()
                    class=if tab == k { "active" } else { "" }
                    on:click=move |_| s.tab.set(k)
                >
                    {*l}
                </button>
            }
        })
        .collect_view();
    let body: AnyView = match tab {
        "message" => message_view(node, now),
        "route" => {
            let route_tabs = (routes.len() > 1).then(|| {
                view! {
                    <div class="route-tabs">
                        {routes.iter().enumerate().map(|(i, r)| {
                            let title = format!("heard {}x, last {}", r.heard, ago(r.last_heard, now));
                            view! {
                                <button
                                    data-route=i.to_string()
                                    class=if i == sel.route_idx { "active" } else { "" }
                                    title=title
                                    on:click=move |_| {
                                        s.selected.update(|x| if let Some(x) = x { x.route_idx = i });
                                        fit_stops(draw_route());
                                    }
                                >
                                    {route_tab_label(r)}
                                </button>
                            }
                        }).collect_view()}
                    </div>
                }
            });
            let body = match route {
                Some(r) => {
                    let stops = route_stops(&detail, r);
                    let foot = if r.source == "contacts" {
                        format!(
                            "The route the radio uses to reach this node, from its contact list (synced {}). Not yet heard live.",
                            ago(r.last_heard, now)
                        )
                    } else {
                        format!(
                            "Heard {}x over this route · best SNR {} · last {}",
                            r.heard,
                            r.best_snr.map(num).unwrap_or_else(|| "-".into()),
                            ago(r.last_heard, now)
                        )
                    };
                    view! {
                        <ol class="hops">
                            {stops.into_iter().map(|st| {
                                let cls = format!("{} {}", st.kind.as_str(), if st.placed { "blackbox" } else { "" });
                                let extra = if st.placed && st.kind != StopKind::Home { " · drawn at a stand-in position" } else { "" };
                                view! {
                                    <li class=cls>
                                        <span class="mark"></span>
                                        <div><b>{st.label}</b><div class="muted">{format!("{}{extra}", st.sub)}</div></div>
                                    </li>
                                }
                            }).collect_view()}
                        </ol>
                        <p class="muted small">{foot}</p>
                    }
                    .into_any()
                }
                None => view! { <p class="muted">"No advert receptions recorded for this node."</p> }.into_any(),
            };
            view! { {route_tabs} {body} {route_job_view(&detail, now)} }.into_any()
        }
        _ => telemetry_view(&detail, now),
    };
    view! {
        {head}
        <div class="muted small">{since}</div>
        <div class="card-tabs" role="tablist">{tab_buttons}</div>
        {body}
    }
    .into_any()
}

// ------------------------------------------------------------------ node browser

fn heard_within(n: &MapNode, secs: f64, now: f64) -> bool {
    n.receptions > 0 && now - n.last_heard.unwrap_or(0.0) <= secs
}

fn filtered_nodes(d: &MapData, q: &str, ftype: &str, fsource: &str, sort: &str, now: f64) -> Vec<MapNode> {
    let q = q.trim().to_lowercase();
    let mut v: Vec<MapNode> = d
        .nodes
        .iter()
        .chain(d.unlocated.iter())
        .filter(|n| q.is_empty() || n.name.to_lowercase().contains(&q))
        .filter(|n| ftype.is_empty() || n.type_ == ftype)
        .filter(|n| match fsource {
            "live" => n.receptions > 0,
            "hour" => heard_within(n, 3600.0, now),
            "day" => heard_within(n, 86400.0, now),
            "contacts" => n.receptions == 0 && n.source == "contacts",
            "noloc" => n.lat.is_none(),
            _ => true,
        })
        .cloned()
        .collect();
    let cmp_f = |a: f64, b: f64| b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal);
    match sort {
        "hops" => v.sort_by(|a, b| {
            cmp_f(a.min_hops.map(|x| x as f64).unwrap_or(-1.0), b.min_hops.map(|x| x as f64).unwrap_or(-1.0))
        }),
        "recent" => v.sort_by(|a, b| {
            let r = |n: &MapNode| if n.receptions != 0 { n.last_heard.unwrap_or(0.0) } else { 0.0 };
            cmp_f(r(a), r(b)).then_with(|| cmp_f(a.last_heard.unwrap_or(0.0), b.last_heard.unwrap_or(0.0)))
        }),
        "name" => v.sort_by(|a, b| locale_compare_base(&a.name, &b.name)),
        _ => v.sort_by(|a, b| cmp_f(a.miles.unwrap_or(-1.0), b.miles.unwrap_or(-1.0))),
    }
    v
}

fn node_meta(n: &MapNode, now: f64) -> String {
    let place = match n.miles {
        Some(mi) => format!("{} mi {}", num(mi), n.dir.clone().unwrap_or_default()),
        None => "no location".into(),
    };
    let h = match n.min_hops {
        Some(h) => hops_word(h as usize),
        None => "? hops".into(),
    };
    let heard = if n.receptions != 0 { format!("heard {}", ago(n.last_heard, now)) } else { "contact list".into() };
    format!("{place} · {h} · {heard}")
}

fn set_sheet(open: bool) {
    let s = ms();
    if s.sheet_open.get_untracked() == open {
        return;
    }
    s.sheet_open.set(open);
    if !open {
        if let (Some(a), Some(i)) = (leptos::prelude::document().active_element(), by_id::<web_sys::HtmlElement>("node-search")) {
            if a == *i.unchecked_ref::<web_sys::Element>() {
                let _ = i.blur();
            }
        }
    }
    spawn_local(async {
        tick().await;
        with_map(|m| m.resize());
    });
}

fn row_click(key: String) {
    if is_phone() {
        set_sheet(false); // show the map before flying to the node
    }
    select_bg(key, SelectOpts { center: true, ..Default::default() }); // centre and zoom on it
}

// ------------------------------------------------------------------ the view

#[component]
pub fn MapView(hidden: Signal<bool>) -> impl IntoView {
    let s = ms();
    let stats = move || {
        s.data.with(|d| {
            d.as_ref()
                .map(|d| {
                    let live = d.nodes.iter().chain(d.unlocated.iter()).filter(|n| n.receptions > 0).count();
                    format!("{} nodes · {live} heard live · {} packets", d.stats.nodes, d.stats.packets)
                })
                .unwrap_or_default()
        })
    };
    let updated = move || s.data.with(|d| d.as_ref().map(|d| format!("updated {}", locale_time(d.generated_at))).unwrap_or_default());
    let on_select = |sig: RwSignal<String>| move |ev: web_sys::Event| sig.set(event_target_value(&ev));
    let (list_summary, node_list) = node_list_parts();

    view! {
        <main id="view-map" class="view" class:sheet-open=move || s.sheet_open.get() hidden=hidden>
            // Height set inline on purpose; see the note in app.css (taco-analyzer lesson).
            <div id="map-wrap">
                <div id="map" style="position:absolute; inset:0; width:100%; height:100%"></div>

                <div id="overlay-loading" class="overlay" hidden=move || !s.loading.get()><p>"Loading offline basemap…"</p></div>
                <div id="overlay-error" class="overlay" hidden=move || s.error.get().is_none()>
                    <div class="card">
                        <h2>"The map could not load"</h2>
                        <p id="error-message">{move || s.error.get().unwrap_or_default()}</p>
                        <p class="muted">"The basemap is served from the tiles directory. If it is missing, run "
                            <code>"deploy/fetch-tiles.sh"</code>"."</p>
                    </div>
                </div>

                <div id="route-card" class="card" class:expanded=move || s.expanded.get() hidden=move || s.selected.with(|x| x.is_none())>
                    {card_inner}
                </div>

                <button
                    id="legend-toggle"
                    class="btn"
                    type="button"
                    aria-expanded=move || s.legend_open.get().to_string()
                    aria-controls="legend"
                    on:click=move |_| s.legend_open.update(|o| *o = !*o)
                >
                    {move || if s.legend_open.get() { "Close legend" } else { "Legend" }}
                </button>
                <div id="legend" class="card" class:open=move || s.legend_open.get()>
                    <div><span class="dot" style="background:var(--repeater)"></span>"repeater"</div>
                    <div><span class="dot" style="background:var(--chat)"></span>"companion"</div>
                    <div><span class="dot" style="background:var(--room)"></span>"room server"</div>
                    <div><span class="dot" style="background:var(--sensor)"></span>"sensor"</div>
                    <div><span class="dot home"></span>"listening node"</div>
                    <div><span class="line"></span>"heard link (thicker = more often)"</div>
                    <div><span class="bbox"></span>"repeater, location unknown"</div>
                    <div class="muted">"click a node to see its route"</div>
                </div>
            </div>

            <aside id="panel">
                <header
                    class="panel-head"
                    on:touchstart=move |e: web_sys::TouchEvent| {
                        SWIPE_Y.with(|y| y.set(e.touches().get(0).map(|t| t.client_y() as f64)))
                    }
                    on:touchend=move |e: web_sys::TouchEvent| {
                        // A swipe on the handle (or the search box area) works too: up opens, down closes.
                        let start = SWIPE_Y.with(|y| y.get());
                        let Some(start) = start else { return };
                        if !is_phone() { return; }
                        let Some(t) = e.changed_touches().get(0) else { return };
                        let dy = t.client_y() as f64 - start;
                        SWIPE_Y.with(|y| y.set(None));
                        if dy.abs() > 40.0 { set_sheet(dy < 0.0); }
                    }
                >
                    // Phones: the node browser is a sheet over the map. Collapsed it shows only this
                    // handle and the search box; the arrow (or a swipe) pulls it up and pushes it down.
                    <button
                        id="sheet-toggle"
                        type="button"
                        aria-expanded=move || s.sheet_open.get().to_string()
                        aria-controls="panel"
                        aria-label=move || if s.sheet_open.get() { "Hide the node list" } else { "Show the node list" }
                        on:click=move |_| set_sheet(!s.sheet_open.get_untracked())
                        inner_html=r#"<svg viewBox="0 0 24 12" width="28" height="14" aria-hidden="true"><path d="M3 10 L12 3 L21 10" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
                    ></button>
                    <input
                        id="node-search"
                        type="search"
                        placeholder="Search nodes by name"
                        autocomplete="off"
                        enterkeyhint="search"
                        aria-label="Search nodes by name"
                        on:input=move |ev| s.q.set(event_target_value(&ev))
                        on:focus=move |_| if is_phone() { set_sheet(true) }
                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                            // Keyboard "search" key on phones: close the keyboard so the list is visible.
                            if ev.key() == "Enter" {
                                if let Some(t) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) {
                                    let _ = t.blur();
                                }
                            }
                        }
                    />
                    <div class="filters">
                        <select id="f-type" aria-label="Node type" on:change=on_select(s.ftype)>
                            <option value="">"All types"</option>
                            <option value="repeater">"Repeaters"</option>
                            <option value="chat">"Companions"</option>
                            <option value="room">"Room servers"</option>
                            <option value="sensor">"Sensors"</option>
                        </select>
                        <select id="f-source" aria-label="Which nodes" on:change=on_select(s.fsource)>
                            <option value="">"All nodes"</option>
                            <option value="live">"Heard live"</option>
                            <option value="hour">"Heard in the last hour"</option>
                            <option value="day">"Heard in the last 24 h"</option>
                            <option value="contacts">"Contact list only"</option>
                            <option value="noloc">"No location"</option>
                        </select>
                        <select id="f-sort" aria-label="Sort" on:change=on_select(s.fsort)>
                            <option value="distance">"Farthest"</option>
                            <option value="hops">"Most hops"</option>
                            <option value="recent">"Most recent"</option>
                            <option value="name">"Name"</option>
                        </select>
                    </div>
                    {list_summary}
                </header>
                {node_list}
                <footer class="muted"><span id="stats">{stats}</span>" · "<span id="updated">{updated}</span>" · map © OpenStreetMap"</footer>
            </aside>
        </main>
    }
}

fn node_list_parts() -> (AnyView, AnyView) {
    let s = ms();
    let rows = Memo::new(move |_| {
        let now = s.now.get().max(now_s());
        s.data.with(|d| {
            d.as_ref().map(|d| {
                filtered_nodes(d, &s.q.get(), &s.ftype.get(), &s.fsource.get(), &s.fsort.get(), now)
                    .into_iter()
                    .map(|n| {
                        let meta = node_meta(&n, now);
                        let k = format!("{}|{}|{meta}|{}|{}|{:?}|{}|{}", n.pubkey, n.name, n.type_, n.source, n.route.join(","), n.route_known, n.min_hops.unwrap_or(-1));
                        (k, n, meta)
                    })
                    .collect::<Vec<_>>()
            })
        })
    });
    let summary = move || {
        s.data.with(|d| {
            let Some(d) = d else { return String::new() };
            let total = d.nodes.len() + d.unlocated.len();
            let shown = rows.with(|r| r.as_ref().map_or(0, |r| r.len()));
            if shown == total {
                format!("{total} nodes")
            } else {
                format!("{shown} of {total} nodes")
            }
        })
    };
    let empty = move || rows.with(|r| r.as_ref().is_some_and(|r| r.is_empty()));
    let a = view! { <div id="list-summary" class="muted small">{summary}</div> }.into_any();
    let b = view! {
        <div id="node-list" class="tab">
            <For
                each=move || rows.get().unwrap_or_default()
                key=|(k, _, _)| k.clone()
                children=move |(_, n, meta)| {
                    let key = n.pubkey.clone();
                    let key2 = key.clone();
                    view! {
                        <button
                            class="row node-row"
                            class:selected=move || s.selected.with(|x| x.as_ref().is_some_and(|x| x.key == key))
                            data-key=n.pubkey.clone()
                            on:click=move |_| row_click(key2.clone())
                        >
                            <span class="nr-main"><span class="nr-name">{n.name.clone()}</span>{type_badge(&n.type_)}</span>
                            <span class="nr-meta">{meta}</span>
                            <span class="route">{route_text(&n)}</span>
                        </button>
                    }
                }
            />
            {move || empty().then(|| view! { <p class="empty">"No nodes match."</p> })}
        </div>
    }
    .into_any();
    (a, b)
}

// ------------------------------------------------------------------ map setup

fn show_error(msg: String) {
    let s = ms();
    s.loading.set(false);
    s.error.set(Some(msg.clone()));
    web_sys::console::error_2(&"Map failed to initialise:".into(), &msg.into());
}

/// A dark square with a white dot: a repeater whose location we do not know.
fn black_box_image() -> Result<JsValue, JsValue> {
    let px = 44.0; // drawn at 2x for sharpness
    let c: web_sys::HtmlCanvasElement = leptos::prelude::document().create_element("canvas")?.unchecked_into();
    c.set_width(px as u32);
    c.set_height(px as u32);
    let g: web_sys::CanvasRenderingContext2d = c.get_context("2d")?.ok_or("no 2d")?.unchecked_into();
    g.set_fill_style_str("#111827");
    g.set_stroke_style_str(&colors(|c| c.accent.clone()));
    g.set_line_width(4.0);
    g.begin_path();
    let round_rect: js_sys::Function = js_sys::Reflect::get(&g, &"roundRect".into())?.unchecked_into();
    let args = js_sys::Array::of5(&4.0.into(), &4.0.into(), &(px - 8.0).into(), &(px - 8.0).into(), &6.0.into());
    round_rect.apply(&g, &args)?;
    g.fill();
    g.stroke();
    g.set_fill_style_str("#ffffff");
    g.begin_path();
    g.arc(px / 2.0, px / 2.0, 5.0, 0.0, std::f64::consts::PI * 2.0)?;
    g.fill();
    Ok(g.get_image_data(0.0, 0.0, px, px)?.into())
}

async fn refresh(first: bool) -> Result<(), String> {
    let d: MapData = get_ok("api/map").await?;
    set_source("nodes", &node_features(&d));
    set_source("links", &link_features(&d));
    set_source("home", &home_feature(&d));
    let s = ms();
    s.now.set(now_s());
    let home = d.home.clone();
    let pts: Vec<(f64, f64)> = d.nodes.iter().filter_map(|n| Some((n.lon?, n.lat?))).collect();
    s.data.set(Some(Arc::new(d)));
    if let Some(sel) = s.selected.get_untracked() {
        select_bg(sel.key, SelectOpts { keep_route: true, ..Default::default() });
    }
    if first {
        // Open on the radio's location: the downloaded basemap is centered there, and a few
        // far-away nodes (from the radio's contact list) would otherwise zoom out to a continent.
        if let Some(h) = home {
            with_map(|m| m.jump_to(&to_js(&json!({ "center": [h.lon, h.lat], "zoom": 8 }))));
        } else if pts.len() > 1 {
            fit(&pts, json!({ "padding": 60, "maxZoom": 11, "duration": 0 }));
        }
    }
    Ok(())
}

fn add_layers(m: &ml::MlMap) {
    let (link, accent, dark) = colors(|c| (c.link.clone(), c.accent.clone(), c.dark));
    let halo = if dark { "#0f172a" } else { "#ffffff" };
    let layers = [
        json!({ "id": "links", "type": "line", "source": "links", "layout": { "line-cap": "round" },
            "paint": { "line-color": link, "line-opacity": 0.55, "line-width": ["interpolate", ["linear"], ["get", "weight"], 0, 1.2, 1, 6] } }),
        json!({ "id": "route-solid", "type": "line", "source": "route-lines", "filter": ["==", ["get", "dashed"], false],
            "layout": { "line-cap": "round", "line-join": "round" }, "paint": { "line-color": accent, "line-width": 4 } }),
        json!({ "id": "route-dashed", "type": "line", "source": "route-lines", "filter": ["==", ["get", "dashed"], true],
            "layout": { "line-join": "round" }, "paint": { "line-color": accent, "line-width": 3, "line-dasharray": [2, 1.5] } }),
        json!({ "id": "nodes", "type": "circle", "source": "nodes",
            "paint": { "circle-color": ["get", "color"], "circle-stroke-color": "#ffffff", "circle-stroke-width": 2,
                       "circle-radius": ["interpolate", ["linear"], ["zoom"], 5, 5, 10, 8, 14, 11] } }),
        // Located stops on the selected route: an orange ring around the node dot.
        json!({ "id": "route-rings", "type": "circle", "source": "route-points", "filter": ["==", ["get", "placed"], false],
            "paint": { "circle-color": "rgba(0,0,0,0)", "circle-stroke-color": accent, "circle-stroke-width": 3,
                       "circle-radius": ["interpolate", ["linear"], ["zoom"], 5, 9, 10, 12, 14, 15] } }),
        json!({ "id": "node-labels", "type": "symbol", "source": "nodes", "minzoom": 8,
            "layout": { "text-field": ["get", "name"], "text-font": ["Noto Sans Medium"], "text-size": 12, "text-offset": [0, 1.2], "text-anchor": "top" },
            "paint": { "text-color": if dark { "#e5e7eb" } else { "#111827" }, "text-halo-color": halo, "text-halo-width": 1.5 } }),
        json!({ "id": "home", "type": "circle", "source": "home",
            "paint": { "circle-color": "#111827", "circle-stroke-color": "#facc15", "circle-stroke-width": 3, "circle-radius": 8 } }),
        // Black boxes and route labels on top of everything.
        json!({ "id": "route-blackboxes", "type": "symbol", "source": "route-points", "filter": ["==", ["get", "placed"], true],
            "layout": { "icon-image": "blackbox", "icon-allow-overlap": true, "icon-ignore-placement": true } }),
        json!({ "id": "route-labels", "type": "symbol", "source": "route-points",
            "layout": { "text-field": ["get", "label"], "text-font": ["Noto Sans Medium"], "text-size": 12, "text-offset": [0, 1.5],
                        "text-anchor": "top", "text-optional": true },
            "paint": { "text-color": accent, "text-halo-color": halo, "text-halo-width": 1.5 } }),
    ];
    for l in layers {
        m.add_layer(&to_js(&l));
    }
}

fn feature_prop(e: &JsValue, path: &[&str]) -> JsValue {
    let mut v = js_sys::Reflect::get(e, &"features".into()).unwrap_or(JsValue::UNDEFINED);
    v = js_sys::Reflect::get(&v, &0.into()).unwrap_or(JsValue::UNDEFINED);
    for p in path {
        if v.is_undefined() || v.is_null() {
            return JsValue::UNDEFINED;
        }
        v = js_sys::Reflect::get(&v, &(*p).into()).unwrap_or(JsValue::UNDEFINED);
    }
    v
}

fn popup_html(n: &MapNode, now: f64) -> String {
    let heard = if n.receptions != 0 {
        format!("heard {}x · {}", n.receptions, ago(n.last_heard, now))
    } else {
        format!("contact list · last advert {}", ago(n.last_heard, now))
    };
    format!(
        r#"<div>{}{}</div><div class="popup-sub">{} mi {} · {} hops · {heard}</div><div class="popup-sub">click to show its route</div>"#,
        esc(&n.name),
        type_badge_html(&n.type_),
        n.miles.map(num).unwrap_or_else(|| "?".into()),
        esc(n.dir.as_deref().unwrap_or("")),
        n.min_hops.map(|h| h.to_string()).unwrap_or_else(|| "?".into()),
    )
}

fn on_load() {
    spawn_local(async {
        let Some(()) = with_map(|m| {
            match black_box_image() {
                Ok(img) => m.add_image("blackbox", &img, &to_js(&json!({ "pixelRatio": 2 }))),
                Err(e) => web_sys::console::error_1(&e),
            }
            for id in ["links", "route-lines", "route-points", "nodes", "home"] {
                m.add_source(id, &to_js(&json!({ "type": "geojson", "data": fc(vec![]) })));
            }
            add_layers(m);

            let popup = ml::Popup::new(&to_js(&json!({ "closeButton": false, "closeOnClick": false, "offset": 12 })));
            POPUP.with(|p| *p.borrow_mut() = Some(popup));
            // Touch screens have no hover: a popup opened by a tap never closed. A tap selects instead.
            let can_hover = media("(hover: hover)");
            let enter = Closure::<dyn Fn(JsValue)>::new(move |e: JsValue| {
                let key = feature_prop(&e, &["properties", "pubkey"]);
                if key.is_undefined() || !can_hover {
                    return;
                }
                with_map(|m| {
                    let _ = m.get_canvas().style().set_property("cursor", "pointer");
                });
                let key = key.as_string().unwrap_or_default();
                let node = ms().data.with_untracked(|d| d.as_ref().and_then(|d| d.nodes.iter().find(|x| x.pubkey == key).cloned()));
                let Some(n) = node else { return };
                let coords = feature_prop(&e, &["geometry", "coordinates"]);
                POPUP.with(|p| {
                    if let (Some(p), Some(())) = (p.borrow().as_ref(), Some(())) {
                        with_map(|m| {
                            p.set_lng_lat(&coords).set_html(&popup_html(&n, now_s())).add_to(m);
                        });
                    }
                });
            });
            m.on_layer("mouseenter", "nodes", enter.as_ref().unchecked_ref());
            enter.forget();
            let leave = Closure::<dyn Fn(JsValue)>::new(move |_e: JsValue| {
                with_map(|m| {
                    let _ = m.get_canvas().style().set_property("cursor", "");
                });
                POPUP.with(|p| {
                    if let Some(p) = p.borrow().as_ref() {
                        p.remove();
                    }
                });
            });
            m.on_layer("mouseleave", "nodes", leave.as_ref().unchecked_ref());
            leave.forget();
            let click = Closure::<dyn Fn(JsValue)>::new(move |e: JsValue| {
                let key = feature_prop(&e, &["properties", "pubkey"]).as_string().unwrap_or_default();
                select_bg(key, SelectOpts { fly: true, ..Default::default() });
            });
            m.on_layer("click", "nodes", click.as_ref().unchecked_ref());
            click.forget();
        }) else {
            return;
        };

        match refresh(true).await {
            Ok(()) => {
                ms().loading.set(false);
                MAP_READY.with(|r| r.set(true));
                // opened via #map/node/<key>
                if let Some(k) = PENDING_NODE.with(|p| p.borrow_mut().take()) {
                    select_bg(k, SelectOpts { center: true, ..Default::default() });
                }
            }
            Err(e) => {
                show_error(e);
                return;
            }
        }
        let tick_cb = Closure::<dyn Fn()>::new(|| {
            spawn_local(async {
                if let Err(e) = refresh(false).await {
                    web_sys::console::error_2(&"refresh failed".into(), &e.into());
                }
            })
        });
        let _ = leptos::prelude::window()
            .set_interval_with_callback_and_timeout_and_arguments_0(tick_cb.as_ref().unchecked_ref(), REFRESH_MS);
        tick_cb.forget();
    });
}

fn init_map() -> Result<(), JsValue> {
    // MapLibre v6 loads its worker relative to its own bundle unless told otherwise. Must be set
    // before the first Map is constructed.
    let base = leptos::prelude::document().base_uri()?.unwrap_or_default();
    let worker = web_sys::Url::new_with_base("vendor/maplibre-gl-worker.mjs", &base)?.href();
    ml::set_worker_url(&worker);
    // Teaches MapLibre to read pmtiles:// URLs with HTTP range requests, so only the tiles in view
    // are downloaded.
    let protocol = ml::PmProtocol::new();
    let tile = js_sys::Reflect::get(&protocol, &"tile".into())?;
    ml::add_protocol("pmtiles", &tile);
    let dark = colors(|c| c.dark);
    let flavor = ml::named_flavor(if dark { "dark" } else { "light" });
    let layers = ml::basemap_layers("protomaps", &flavor, &to_js(&json!({ "lang": "en" })));
    let origin = leptos::prelude::window().location().origin()?;
    // Everything is served from this host: basemap, glyphs, sprites.
    let style = to_js(&json!({
        "version": 8,
        "glyphs": format!("{origin}/tiles/fonts/{{fontstack}}/{{range}}.pbf"),
        "sprite": format!("{origin}/tiles/sprites/{}", if dark { "dark" } else { "light" }),
        "sources": { "protomaps": { "type": "vector", "url": BASEMAP,
            "attribution": "<a href=\"https://openstreetmap.org/copyright\">&copy; OpenStreetMap</a>" } },
    }));
    js_sys::Reflect::set(&style, &"layers".into(), &layers)?;
    let opts = to_js(&json!({ "container": "map", "center": [-72.7, 42.3], "zoom": 6, "maxZoom": 18,
                              "attributionControl": { "compact": true } }));
    js_sys::Reflect::set(&opts, &"style".into(), &style)?;
    let m = ml::MlMap::new(&opts)?;
    m.add_control(&ml::NavigationControl::new(&to_js(&json!({ "showCompass": false }))), "top-right");
    m.add_control(&ml::ScaleControl::new(&to_js(&json!({ "unit": "imperial" }))), "bottom-right");
    // Style and tile errors otherwise fail silently and just look like an empty grey map.
    let on_err = Closure::<dyn Fn(JsValue)>::new(|e: JsValue| {
        let err = js_sys::Reflect::get(&e, &"error".into()).unwrap_or(JsValue::UNDEFINED);
        web_sys::console::error_2(&"MapLibre error:".into(), &err);
    });
    m.on("error", on_err.as_ref().unchecked_ref());
    on_err.forget();
    let load = Closure::<dyn Fn()>::new(on_load);
    m.on("load", load.as_ref().unchecked_ref());
    load.forget();
    MAP.with(|x| *x.borrow_mut() = Some(m));
    Ok(())
}

pub fn init() {
    if let Err(e) = init_map() {
        show_error(js_err(e));
    }
    // Escape closes the node card.
    let key = Closure::<dyn Fn(web_sys::KeyboardEvent)>::new(|e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" && crate::app::current_view() == "map" {
            clear_selection();
        }
    });
    let _ = leptos::prelude::document().add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
    key.forget();
}

/// The map was laid out while hidden (zero size); let it measure again.
pub fn on_show() {
    spawn_local(async {
        tick().await;
        with_map(|m| m.resize());
    });
    open_node_from_hash();
}

/// #map/node/<key>: open a node (from a name in the chat). Centres the map on it when it has a
/// location. The hash then goes back to #map, so a reload does not fly there again; the
/// browser's back button still returns to the chat.
pub fn open_node_from_hash() {
    let h = hash();
    let Some(k) = h.strip_prefix("#map/node/") else { return };
    if k.len() != 64 || !k.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return;
    }
    let k = k.to_string();
    replace_hash("#map");
    if MAP_READY.with(|r| r.get()) {
        select_bg(k, SelectOpts { center: true, ..Default::default() });
    } else {
        PENDING_NODE.with(|p| *p.borrow_mut() = Some(k));
    }
}

/// Settings exist only while logged in; the card's trace button follows the login state.
pub fn station() -> String {
    ms().data.with(|d| {
        d.as_ref()
            .and_then(|d| d.self_.as_ref())
            .and_then(|s| s.name.clone().filter(|n| !n.is_empty()).map(|n| format!("{n} · {}", s.radio.clone().unwrap_or_default())))
            .unwrap_or_default()
    })
}

