//! Telemetry view: this radio's own sensors (battery, temperatures, humidity, pressure, ...) and
//! those of logged nodes. Time-range buttons, then stat tiles, one small chart per measurement
//! (one scale each, never two units on one axis), then the newest readings as a list.

use std::cell::Cell;
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::api::{Series, TelemData};
use crate::auth::fully_logged_in;
use crate::telem_logic::{self as tl, TickFormat};
use crate::text::ago_telem as ago;
use crate::util::*;

const REFRESH_MS: i32 = 60_000;
const RANGES: [(&str, &str); 6] = [("1h", "1H"), ("24h", "24H"), ("1w", "1W"), ("2w", "2W"), ("1m", "1M"), ("all", "All")];

#[derive(Clone, Default, PartialEq, Debug)]
struct Reading {
    busy: bool,
    msg: String,
    error: bool,
}

#[derive(Clone, Copy)]
struct Ts {
    range: RwSignal<&'static str>,
    /// 12-hex node prefix from #telemetry/<prefix>; None = this radio.
    profile: RwSignal<Option<String>>,
    data: RwSignal<Option<Arc<TelemData>>>,
    reading: RwSignal<Reading>,
    /// Bumped to redraw (resize, view shown again).
    redraw: RwSignal<u32>,
    /// Nothing is drawn until the view is first shown.
    shown: RwSignal<bool>,
}

thread_local! {
    static TS: Ts = Ts {
        range: RwSignal::new("24h"),
        profile: RwSignal::new(None),
        data: RwSignal::new(None),
        reading: RwSignal::new(Reading::default()),
        redraw: RwSignal::new(0),
        shown: RwSignal::new(false),
    };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    static TIMER: Timer = const { Timer::new() };
    static RESIZE_TIMER: Timer = const { Timer::new() };
}

pub(crate) fn init_state() {
    let _ = ts();
}

fn ts() -> Ts {
    TS.with(|t| *t)
}

fn visible() -> bool {
    VISIBLE.with(|v| v.get())
}

/// Width of one chart, measured from the page (so text is never stretched).
fn measure_width() -> f64 {
    let cw = by_id::<web_sys::Element>("telemetry").map_or(0, |e| e.client_width()) as f64;
    tl::chart_width(cw, media("(max-width: 600px)"))
}

async fn load() {
    TIMER.with(|t| t.clear());
    let t = ts();
    let range = t.range.get_untracked();
    let profile = t.profile.get_untracked();
    let url = format!("api/telemetry?range={range}{}", profile.map(|p| format!("&node={p}")).unwrap_or_default());
    match get_ok::<TelemData>(&url).await {
        Ok(d) => t.data.set(Some(Arc::new(d))),
        Err(e) => web_sys::console::error_1(&e.into()),
    }
    if visible() {
        TIMER.with(|tm| tm.set(REFRESH_MS, || spawn_local(load())));
    }
}

async fn read_now() {
    let t = ts();
    t.reading.set(Reading { busy: true, ..Default::default() });
    let data = t.data.get_untracked();
    let remote = data.as_ref().is_some_and(|d| !d.node.self_);
    let body = if remote { json!({ "key": data.as_ref().unwrap().node.key }) } else { json!({}) };
    let r: Result<Reading, String> = async {
        let r = post("api/radio/telemetry", body).await.map_err(|e| e.message)?;
        let id = crate::api::js_str(r.get("id"));
        let mut j = json!({ "status": "queued" });
        // A node elsewhere on the mesh can take a while to answer (the listener waits at least 20 s).
        for _ in 0..(if remote { 60 } else { 20 }) {
            let st = j["status"].as_str().unwrap_or("");
            if st != "queued" && st != "running" {
                break;
            }
            sleep(1000).await;
            if let Ok((_, Some(v))) = get::<serde_json::Value>(&format!("api/radio/job?id={id}")).await {
                j = v;
            }
        }
        let st = j["status"].as_str().unwrap_or("");
        let no_readings = j.get("readings").and_then(|r| r.as_array()).is_none_or(|a| a.is_empty());
        Ok(if st == "done" && remote && no_readings {
            Reading { msg: "It answered, but shared no readings.".into(), ..Default::default() }
        } else if st == "done" {
            Reading { msg: "✓ New reading stored.".into(), ..Default::default() }
        } else if st == "failed" {
            Reading { msg: format!("✗ {}", crate::api::js_str(j.get("error"))), error: true, busy: false }
        } else {
            Reading { msg: "Queued; the radio is busy. It will appear shortly.".into(), ..Default::default() }
        })
    }
    .await;
    t.reading.set(r.unwrap_or_else(|e| Reading { msg: format!("✗ {e}"), error: true, busy: false }));
    load().await;
}

fn toggle_watch() {
    let t = ts();
    let Some(d) = t.data.get_untracked() else { return };
    let Some(key) = d.node.key.clone() else { return };
    let on = !d.node.watched;
    spawn_local(async move {
        match post("api/telemetry/watch", json!({ "key": key, "on": on })).await {
            Ok(_) => load().await,
            Err(e) => t.reading.set(Reading { busy: false, msg: format!("✗ {}", e.message), error: true }),
        }
    });
}

/// #telemetry/<12-hex prefix> picks whose telemetry is shown.
pub fn on_hash_change() {
    let h = hash();
    let next = h
        .strip_prefix("#telemetry/")
        .filter(|p| p.len() == 12 && p.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
        .map(String::from);
    let t = ts();
    if next == t.profile.get_untracked() && t.data.with_untracked(|d| d.is_some()) {
        return;
    }
    t.profile.set(next);
    t.reading.set(Reading::default());
    t.data.set(None);
    spawn_local(load());
}

pub fn show() {
    VISIBLE.with(|v| v.set(true));
    let t = ts();
    t.shown.set(true);
    let had = t.data.with_untracked(|d| d.is_some());
    on_hash_change();
    if had && t.data.with_untracked(|d| d.is_some()) {
        spawn_local(async move {
            tick().await; // measure once the view is visible
            t.redraw.update(|n| *n += 1);
            load().await;
        });
    }
}

pub fn hide() {
    VISIBLE.with(|v| v.set(false));
    TIMER.with(|t| t.clear());
}

pub fn init() {
    let cb = Closure::<dyn Fn()>::new(|| {
        RESIZE_TIMER.with(|t| {
            t.set(150, || {
                if visible() && ts().data.with_untracked(|d| d.is_some()) {
                    ts().redraw.update(|n| *n += 1);
                }
            })
        });
    });
    let _ = window().add_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
    cb.forget();
}

// ------------------------------------------------------------------ chart

#[derive(Clone, PartialEq)]
struct Hover {
    px: f64,
    py: f64,
    value: String,
    when: String,
}

struct ChartCtx {
    t0: f64,
    t1: f64,
    gap: f64,
    w: f64,
    average: bool,
    label: String,
}

fn chart(s: Series, idx: usize, ctx: ChartCtx) -> impl IntoView {
    let unit = s.unit.clone();
    let pts: Vec<(f64, f64)> = s.points.iter().map(|p| (p[0], tl::plot_value(unit.as_deref(), p[1]))).collect();
    let g = tl::chart_geom(&pts, ctx.t0, ctx.t1, ctx.gap, ctx.w, &s.metric);
    let sc = g.scale;
    let w = ctx.w;
    let d0 = tl::decimals(&s.metric).min(2);
    let hover = RwSignal::new(None::<Hover>);
    let fmt_kind = tl::tick_format(ctx.t1 - ctx.t0);
    let tick_fmt = match fmt_kind {
        TickFormat::Time => DateFmt::new(&[("hour", "numeric"), ("minute", "2-digit")]),
        TickFormat::WeekdayHour => DateFmt::new(&[("weekday", "short"), ("hour", "numeric")]),
        TickFormat::MonthDay => DateFmt::new(&[("month", "short"), ("day", "numeric")]),
    };
    let fracs = tl::tick_fracs(w);
    let ticks: Vec<_> = fracs
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let t = ctx.t0 + f * (ctx.t1 - ctx.t0);
            let anchor = if i == 0 {
                "start"
            } else if *f == 1.0 {
                "end"
            } else {
                "middle"
            };
            view! {
                <text class="xlab" x=tl::attr(sc.x(t)) y=tl::attr(tl::H - 6.0) text-anchor=anchor>{tick_fmt.fmt(t)}</text>
            }
        })
        .collect();
    let grid: Vec<_> = g
        .grid
        .iter()
        .map(|(v, y)| {
            view! {
                <line class="grid" x1=tl::attr(tl::PAD_L) x2=tl::attr(w - tl::PAD_R) y1=tl::attr(*y) y2=tl::attr(*y)></line>
                <text class="ylab" x=tl::attr(tl::PAD_L - 6.0) y=tl::attr(y + 4.0) text-anchor="end">{crate::text::to_fixed(*v, d0)}</text>
            }
        })
        .collect();
    let lone: Vec<_> = g
        .lone
        .iter()
        .map(|(t, v)| view! { <circle class="dot" cx=tl::attr(sc.x(*t)) cy=tl::attr(sc.y(*v)) r="3"></circle> })
        .collect();

    // Hover / touch: nearest reading in time, with a crosshair and its value.
    let points = s.points.clone();
    let (metric, unit2) = (s.metric.clone(), s.unit.clone());
    let average = ctx.average;
    let when_fmt = DateFmt::new(&[("month", "short"), ("day", "numeric"), ("hour", "numeric"), ("minute", "2-digit")]);
    let on_pointer = move |e: web_sys::PointerEvent| {
        let Some(svg) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let b = svg.get_bounding_client_rect();
        let fx = ((e.client_x() as f64 - b.left()) / b.width()) * w;
        let Some(best) = tl::nearest(&points, sc.t_at(fx)) else { return };
        hover.set(Some(Hover {
            px: sc.x(best[0]),
            py: sc.y(tl::plot_value(unit2.as_deref(), best[1])),
            value: tl::fmt(&metric, unit2.as_deref(), Some(best[1]), true),
            when: format!("{}{}", when_fmt.fmt(best[0]), if average { " (average)" } else { "" }),
        }));
    };
    let vis = move || if hover.with(|h| h.is_some()) { "visible" } else { "hidden" };
    let hx = move || hover.with(|h| h.as_ref().map(|h| tl::attr(h.px)));
    let hy = move || hover.with(|h| h.as_ref().map(|h| tl::attr(h.py)));
    view! {
        <svg
            class="tchart"
            viewBox=format!("0 0 {} {}", tl::attr(w), tl::attr(tl::H))
            width=tl::attr(w)
            height=tl::attr(tl::H)
            data-i=idx.to_string()
            role="img"
            aria-label=format!("{} over the selected range", ctx.label)
            on:pointermove=on_pointer.clone()
            on:pointerdown=on_pointer
            on:pointerleave=move |_| hover.set(None)
        >
            {grid}
            {ticks}
            <path class="line" d=g.d></path>
            {lone}
            <line class="cross" x1=hx x2=hx y1=tl::attr(tl::PAD_T) y2=tl::attr(tl::H - tl::PAD_B) visibility=vis></line>
            <circle class="hover" r="4" cx=hx cy=hy visibility=vis></circle>
        </svg>
        <div class="ttip small" hidden=move || hover.with(|h| h.is_none())>
            {move || hover.get().map(|h| view! { <b>{h.value}</b>" "<span class="muted">{h.when}</span> })}
        </div>
    }
}

// ------------------------------------------------------------------ page

fn page() -> AnyView {
    let t = ts();
    if !t.shown.get() {
        return ().into_any();
    }
    t.redraw.track();
    let w = measure_width();
    let Some(data) = t.data.get() else {
        return view! { <p class="muted">"Loading…"</p> }.into_any();
    };
    let reading = t.reading.get();
    let logged_in = fully_logged_in();
    let range = t.range.get();
    let now = now_s();
    let series = &data.series;
    let all: Vec<(i64, &str)> = series.iter().map(|s| (s.channel, s.metric.as_str())).collect();
    let label = |s: &Series| tl::label(s.channel, &s.metric, &all);
    let battery = series.iter().position(|s| s.channel == 1 && s.metric == "voltage");
    let n = &data.node;
    let every = crate::text::num(crate::text::js_round(data.interval_s / 60.0));
    let about = if n.self_ {
        format!("This radio's own sensors, read every {every} minutes over the logger's link (no radio airtime).")
    } else if n.watched {
        format!("Logged: asked over the mesh every {every} minutes. It answers only while it allows telemetry requests.")
    } else {
        "Not logged any more; the history below is kept.".into()
    };
    let profiles = (data.profiles.len() > 1).then(|| {
        view! {
            <label class="t-profile">
                <span class="muted small">"Show"</span>" "
                <select
                    id="t-profile"
                    on:change=move |ev| {
                        let v = event_target_value(&ev);
                        set_hash(&if v.is_empty() { "#telemetry".to_string() } else { format!("#telemetry/{v}") });
                    }
                >
                    {data.profiles.iter().map(|p| {
                        let text = format!("{}{}", p.name, if p.self_ { " (this radio)" } else if p.watched { "" } else { " (stopped)" });
                        view! {
                            <option value=if p.self_ { String::new() } else { p.node.clone() } selected=p.node == n.node>{text}</option>
                        }
                    }).collect_view()}
                </select>
            </label>
        }
    });
    let buttons = if !logged_in {
        ().into_any()
    } else if n.self_ {
        view! {
            <button class="btn" id="t-read" disabled=reading.busy on:click=move |_| spawn_local(read_now())>
                {if reading.busy { "Reading…" } else { "Read now" }}
            </button>
        }
        .into_any()
    } else {
        view! {
            <button class="btn" id="t-read" disabled=reading.busy on:click=move |_| spawn_local(read_now())>
                {if reading.busy { "Asking…" } else { "Request now" }}
            </button>
            " "
            <button class="btn" id="t-watch" on:click=move |_| toggle_watch()>
                {if n.watched { "Stop logging" } else { "Log every hour" }}
            </button>
        }
        .into_any()
    };
    let head = view! {
        {profiles}
        <header class="t-head">
            <div>
                <h2>{n.name.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| "This radio".into())}</h2>
                <div class="muted small">{format!("{about} Last reading {}.", ago(data.last_at, now))}</div>
            </div>
            <div class="t-btns">{buttons}</div>
        </header>
        {(!reading.msg.is_empty()).then(|| view! {
            <p class=if reading.error { "small error-text" } else { "small muted" }>{reading.msg.clone()}</p>
        })}
        <div class="t-ranges" role="group" aria-label="Time range">
            {RANGES.iter().map(|(k, l)| {
                let k = *k;
                let on = k == range;
                view! {
                    <button
                        class=if on { "active" } else { "" }
                        data-range=k
                        aria-pressed=on.to_string()
                        on:click=move |_| {
                            t.range.set(k);
                            spawn_local(load());
                        }
                    >
                        {format!("{}{l}", if on { "✓ " } else { "" })}
                    </button>
                }
            }).collect_view()}
        </div>
    };

    if data.last_at.is_none_or(|x| x == 0.0) {
        let msg = if n.self_ {
            format!("No readings yet. The logger reads the radio's sensors every {every} minutes, the first one a minute after it starts.")
        } else {
            "No readings logged yet. The first request goes out within a minute of starting to log; nothing is stored if the node does not answer.".into()
        };
        return view! { {head} <p class="muted">{msg}</p> }.into_any();
    }

    // Most useful first: battery, then the environment, then the radio's own details.
    let rank = |i: usize, s: &Series| -> i64 {
        if Some(i) == battery {
            return 0;
        }
        if let Some(p) = ["temperature", "humidity", "pressure"].iter().position(|m| *m == s.metric) {
            if s.channel > 1 {
                return 1 + p as i64;
            }
        }
        if s.channel == 1 {
            return 10;
        }
        if s.metric == "storage_used" {
            30
        } else {
            20
        }
    };
    let mut order: Vec<usize> = (0..series.len()).collect();
    order.sort_by(|a, b| rank(*a, &series[*a]).cmp(&rank(*b, &series[*b])).then(series[*a].channel.cmp(&series[*b].channel)));

    let tiles = order
        .iter()
        .filter_map(|i| {
            let s = &series[*i];
            let latest = s.latest.as_ref()?;
            let extra = (Some(*i) == battery).then(|| {
                view! { <span class="muted">{format!(" ≈{}%", tl::battery_pct(latest.value.unwrap_or(0.0)))}</span> }
            });
            Some(view! {
                <div class="t-tile">
                    <span class="muted small">{label(s)}</span>
                    <b>{tl::fmt(&s.metric, s.unit.as_deref(), latest.value, false)}</b>
                    {extra}
                </div>
            })
        })
        .collect_view();

    let gap = data.interval_s.max(data.bucket_s) * 2.5;
    let average = data.bucket_s > data.interval_s * 1.5;
    let charts = order
        .iter()
        .map(|i| {
            let s = &series[*i];
            let body = if s.points.is_empty() {
                view! { <p class="muted small">"No readings in this range."</p> }.into_any()
            } else {
                chart(s.clone(), *i, ChartCtx { t0: data.from, t1: data.to, gap, w, average, label: label(s) }).into_any()
            };
            view! {
                <section class="card t-chart">
                    <h3>{label(s)}" "<span class="muted small">{tl::plot_unit(s.unit.as_deref())}</span></h3>
                    {body}
                </section>
            }
        })
        .collect_view();

    let when = DateFmt::new(&[("month", "short"), ("day", "numeric"), ("hour", "numeric"), ("minute", "2-digit")]);
    let list = data
        .readings
        .iter()
        .map(|r| {
            let vals = r
                .values
                .iter()
                .map(|v| {
                    let found = series.iter().find(|o| o.channel == v.channel && o.metric == v.metric);
                    let l = match found {
                        Some(s) => label(s),
                        None => tl::label(v.channel, &v.metric, &all),
                    };
                    view! { <span><span class="muted">{l}</span>" "{tl::fmt(&v.metric, v.unit.as_deref(), v.value, false)}</span> }
                })
                .collect_view();
            view! {
                <div class="card t-reading">
                    <b>{when.fmt(r.at)}</b>
                    <div class="t-vals">{vals}</div>
                </div>
            }
        })
        .collect_view();

    view! {
        {head}
        <div class="t-tiles">{tiles}</div>
        <div class="t-charts">{charts}</div>
        <h3 class="t-sub">"Latest readings"</h3>
        <p class="muted small">"Battery charge (≈%) is estimated from the voltage of a single lithium cell."</p>
        <div class="t-list">{list}</div>
    }
    .into_any()
}

#[component]
pub fn TelemetryView(hidden: Signal<bool>) -> impl IntoView {
    view! {
        <main id="view-telemetry" class="view" hidden=hidden>
            <div id="telemetry">{page}</div>
        </main>
    }
}
