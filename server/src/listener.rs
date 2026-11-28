//! Long-running listener: reads the companion radio, decodes, stores, and sends the outbox.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use log::{info, warn};
use rusqlite::types::Value as SqlValue;
use rusqlite::params;
use serde_json::{json, Map, Value};

use crate::db::{self, Row, RowExt};
use crate::link::Link;
use crate::packets::decode_packet;
use crate::protocol::{self as P, RxLog};
use crate::pyfmt::{self, fmt_g, jf, py_repr, round_int, round_to};
use crate::store::{sv_int, sv_real, sv_text, Store};

pub const MAX_DM_ATTEMPTS: i64 = 3;
pub const COMMAND_TIMEOUT: f64 = 15.0; // s without a reply before a command is given up on
pub const MIN_ACK_WAIT: f64 = 10.0;
pub const ROUTE_MIN_WAIT: f64 = 20.0; // s to wait for a trace/discovery result (radio's estimate x2, at least this)
pub const LATE_ANSWER_WINDOW: f64 = 120.0; // s after a time-out during which a late answer is still recorded
pub const OUTBOX_POLL: f64 = 1.0; // s
/// Own sensors (battery, temperature, ...): read over the existing link, no radio airtime.
pub const TELEMETRY_INTERVAL: f64 = 600.0; // s
pub const TELEMETRY_FIRST_DELAY: f64 = 60.0; // s after the listener starts
/// Jobs whose answer arrives later as a push. Only one of these is in flight at once.
pub const AWAITED_KINDS: [&str; 3] = ["trace", "discover", "telemetry_remote"];
pub const WATCH_CHECK: f64 = 60.0; // s between checks for logged nodes that are due a request

pub fn err_text(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "radio does not support this command",
        2 => "recipient is not in the radio's contact list",
        3 => "radio's send queue is full",
        4 => "radio file error",
        5 => "illegal argument",
        _ => return None,
    })
}

/// Key of a sent trace/discovery/telemetry request waiting for its result push.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RKey {
    Trace(u32),
    Telem(String),
    Discover(String),
}

impl RKey {
    fn kind(&self) -> &'static str {
        match self {
            RKey::Trace(_) => "trace",
            RKey::Telem(_) => "telem",
            RKey::Discover(_) => "discover",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ImportJob {
    id: i64,
    expected: Option<i64>,
    contacts: i64,
    new: i64,
    updated: i64,
    unchanged: i64,
    with_location: i64,
    errors: i64,
}

impl ImportJob {
    fn result(&self) -> Value {
        json!({"expected": self.expected, "contacts": self.contacts, "new": self.new, "updated": self.updated,
               "unchanged": self.unchanged, "with_location": self.with_location, "errors": self.errors})
    }
}

/// `bytes.fromhex()`; error text like Python's.
pub fn fromhex(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let hi = chars[i].to_digit(16).filter(|_| chars[i].is_ascii());
        let Some(hi) = hi else {
            return Err(format!("non-hexadecimal number found in fromhex() arg at position {i}"));
        };
        let lo = chars.get(i + 1).and_then(|c| if c.is_ascii() { c.to_digit(16) } else { None });
        let Some(lo) = lo else {
            return Err(format!("non-hexadecimal number found in fromhex() arg at position {}", i + 1));
        };
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Ok(out)
}

pub type SendFn = Box<dyn FnMut(&[u8])>;
pub type NowFn = Box<dyn Fn() -> f64>;

/// Turns companion frames into database rows and drives the radio's request/reply commands.
///
/// The radio answers commands in order, and several replies (OK, ERR) look the same whatever
/// the command was. So exactly one command is "busy" at a time; everything else waits its turn:
/// set clock -> channel scan -> message download -> outbox sends.
pub struct Handler<'a> {
    pub store: &'a Store,
    send: SendFn,
    now: NowFn,
    pub outbox_enabled: bool,
    pub stats: IndexMap<&'static str, i64>,

    pub busy: Option<&'static str>,
    pub busy_since: f64,
    advert_job: Option<i64>,
    want_telemetry: bool,
    pub next_telemetry: f64,
    telemetry_job: Option<i64>,
    telemetry_at: Option<f64>,
    last_watch_check: f64,
    want_time: Option<u32>,
    want_scan: u8,
    want_sync: bool,
    pub scan_next: Option<u8>,
    scan_max: u8,
    pub sending: Option<i64>,
    awaiting_ack: IndexMap<String, (i64, f64)>,
    last_outbox_poll: f64,
    job: Option<ImportJob>,
    job_sending: Option<i64>,
    job_args: Map<String, Value>,
    pub awaiting_result: IndexMap<RKey, (i64, f64, Map<String, Value>)>,
    late_ok: IndexMap<RKey, (i64, f64, f64)>,
}

fn rows_to_readings(rows: &[(i64, String, String, f64)]) -> Value {
    Value::Array(rows.iter().map(|(c, m, u, v)| json!({"channel": c, "metric": m, "unit": u, "value": jf(*v)})).collect())
}

impl<'a> Handler<'a> {
    /// `send` None = replay/tests without a radio: frames go nowhere and the outbox and jobs
    /// are never run (unless `outbox` says otherwise).
    pub fn new(store: &'a Store, send: Option<SendFn>, now: Option<NowFn>, outbox: Option<bool>) -> Self {
        let outbox_enabled = outbox.unwrap_or(send.is_some());
        let now = now.unwrap_or_else(|| Box::new(crate::store::now));
        let start = now();
        let mut stats = IndexMap::new();
        for k in ["packets", "adverts", "messages", "decode_errors", "sent"] {
            stats.insert(k, 0);
        }
        Handler {
            store,
            send: send.unwrap_or_else(|| Box::new(|_f: &[u8]| {})),
            now,
            outbox_enabled,
            stats,
            busy: None,
            busy_since: 0.0,
            advert_job: None,
            want_telemetry: false,
            next_telemetry: start + TELEMETRY_FIRST_DELAY, // first reading after start-up work
            telemetry_job: None,
            telemetry_at: None,
            last_watch_check: 0.0,
            want_time: None,
            want_scan: 0,
            want_sync: false,
            scan_next: None,
            scan_max: 0,
            sending: None,
            awaiting_ack: IndexMap::new(),
            last_outbox_poll: 0.0,
            job: None,
            job_sending: None,
            job_args: Map::new(),
            awaiting_result: IndexMap::new(),
            late_ok: IndexMap::new(),
        }
    }

    /// A handler without a radio (replay, tests).
    pub fn passive(store: &'a Store) -> Self {
        Self::new(store, None, None, None)
    }

    fn now(&self) -> f64 {
        (self.now)()
    }

    fn send(&mut self, frame: &[u8]) {
        (self.send)(frame)
    }

    // -------------------------------------------------------------- scheduling
    pub fn request_time(&mut self, epoch: u32) -> Result<()> {
        self.want_time = Some(epoch);
        self.next()
    }

    pub fn start_channel_scan(&mut self, max_channels: u8) -> Result<()> {
        self.want_scan = max_channels;
        self.next()
    }

    pub fn start_sync(&mut self) -> Result<()> {
        self.want_sync = true;
        self.next()
    }

    pub fn syncing(&self) -> bool {
        self.busy == Some("sync")
    }

    fn begin(&mut self, what: &'static str, frame: &[u8]) {
        self.busy = Some(what);
        self.busy_since = self.now();
        self.send(frame);
    }

    fn done(&mut self) -> Result<()> {
        self.busy = None;
        self.sending = None;
        self.next()
    }

    fn next(&mut self) -> Result<()> {
        if self.busy.is_some() {
            return Ok(());
        }
        if let Some(t) = self.want_time.take() {
            self.begin("time", &P::set_device_time(t));
            return Ok(());
        }
        if self.want_scan != 0 {
            self.scan_max = self.want_scan;
            self.want_scan = 0;
            self.scan_next = Some(0);
            self.begin("scan", &P::get_channel(0));
            return Ok(());
        }
        if self.want_sync {
            self.want_sync = false;
            self.begin("sync", &P::sync_next_message());
            return Ok(());
        }
        if self.want_telemetry {
            self.want_telemetry = false;
            self.telemetry_at = Some(self.now());
            self.begin("telemetry", &P::request_self_telemetry());
            return Ok(());
        }
        if self.outbox_enabled {
            // i.e. a real radio is attached (not replay/tests)
            if let Some(job) = self.store.next_job()? {
                let kind = job.s("kind").unwrap_or("");
                if !(AWAITED_KINDS.contains(&kind) && !self.awaiting_result.is_empty()) {
                    return self.start_job(job);
                }
            }
            if let Some(row) = self.store.next_outbox()? {
                self.send_outbox(row)?;
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------- radio jobs
    fn start_job(&mut self, job: Row) -> Result<()> {
        let kind = job.s("kind").unwrap_or("").to_string();
        let id = job.i("id").unwrap_or(0);
        let now = self.now();
        if AWAITED_KINDS.contains(&kind.as_str()) {
            return self.start_route_job(job);
        }
        if kind == "telemetry" {
            self.telemetry_job = Some(id);
            self.store.job_update(id, &[("status", sv_text("running")), ("started_at", sv_real(now))])?;
            self.next_telemetry = now + TELEMETRY_INTERVAL;
            self.telemetry_at = Some(now);
            self.begin("telemetry", &P::request_self_telemetry());
            return Ok(());
        }
        if kind == "advert" {
            let args: Value = serde_json::from_str(job.s("args").filter(|s| !s.is_empty()).unwrap_or("{}"))?;
            let flood = args.get("flood").map(db::truthy).unwrap_or(false);
            self.advert_job = Some(id);
            self.store.job_update(id, &[("status", sv_text("running")), ("started_at", sv_real(now))])?;
            info!("sending {} advert (job {})", if flood { "flood" } else { "zero-hop" }, id);
            self.begin("advert", &P::send_self_advert(flood));
            return Ok(());
        }
        if kind != "import_contacts" {
            self.store.job_update(id, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                        ("error", sv_text(format!("unknown job {kind}")))])?;
            return self.next();
        }
        self.job = Some(ImportJob { id, ..Default::default() });
        self.store.job_update(id, &[("status", sv_text("running")), ("started_at", sv_real(now))])?;
        info!("importing contacts from the radio (job {})", id);
        self.begin("contacts", &P::get_contacts());
        Ok(())
    }

    fn start_route_job(&mut self, job: Row) -> Result<()> {
        let id = job.i("id").unwrap_or(0);
        let kind = job.s("kind").unwrap_or("").to_string();
        let target = job.s("target").map(|s| s.to_string());
        let mut args: Map<String, Value> =
            match serde_json::from_str::<Value>(job.s("args").filter(|s| !s.is_empty()).unwrap_or("{}"))? {
                Value::Object(m) => m,
                _ => Map::new(),
            };
        let built: Result<Vec<u8>, String> = (|| {
            if kind == "trace" {
                let tag = match rand::random::<u32>() {
                    0 => 1,
                    t => t,
                };
                let path = args.get("path").ok_or_else(|| "'path'".to_string())?;
                let list = path.as_array().ok_or_else(|| "fromhex() argument must be str".to_string())?;
                let mut hops = Vec::new();
                for h in list {
                    let s = h.as_str().ok_or_else(|| "fromhex() argument must be str".to_string())?;
                    hops.push(fromhex(s)?);
                }
                let frame = P::send_trace(tag, &hops).map_err(|e| e.to_string())?;
                args.insert("tag".into(), Value::from(tag));
                Ok(frame)
            } else {
                let t = target.as_deref().ok_or_else(|| "fromhex() argument must be str, not None".to_string())?;
                let key = fromhex(t)?;
                if kind == "telemetry_remote" {
                    P::request_telemetry(&key).map_err(|e| e.to_string())
                } else {
                    P::send_path_discovery(&key).map_err(|e| e.to_string())
                }
            }
        })();
        let now = self.now();
        let frame = match built {
            Ok(f) => f,
            Err(e) => {
                self.store.job_update(id, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                            ("error", sv_text(format!("bad request: {e}")))])?;
                return self.next();
            }
        };
        self.store.job_update(id, &[("status", sv_text("running")), ("started_at", sv_real(now)),
                                    ("args", sv_text(pyfmt::dumps_db(&Value::Object(args.clone()))))])?;
        self.job_sending = Some(id);
        self.job_args = args;
        info!("{} for {} (job {})", kind, db::head(target.as_deref().unwrap_or(""), 12), id);
        self.begin("route", &frame);
        Ok(())
    }

    /// An answer for a route job that already timed out: record it anyway, marked late.
    fn late_result(&mut self, key: &RKey, mut result: Map<String, Value>) -> Result<bool> {
        let entry = self.late_ok.shift_remove(key);
        let now = self.now();
        let Some((jid, sent_at, until)) = entry else { return Ok(false) };
        if now > until {
            return Ok(false);
        }
        let late = round_to(now - sent_at, 1);
        result.insert("late_s".into(), jf(late));
        let r = Value::Object(result);
        self.store.job_update(jid, &[("status", sv_text("done")), ("done_at", sv_real(now)), ("error", SqlValue::Null),
                                     ("result", sv_text(pyfmt::dumps_db(&r)))])?;
        info!("route job {}: late answer after {:.1}s: {}", jid, late, py_repr(&r));
        Ok(true)
    }

    /// RESP_SENT for a trace/discovery: now wait for the result push.
    fn route_sent(&mut self, f: &[u8]) -> Result<()> {
        let jid = self.job_sending.take();
        let mut args = std::mem::take(&mut self.job_args);
        let timeout_ms = P::u32le(f, 6)?;
        let job = db::row(&self.store.db, "SELECT kind, target FROM radio_jobs WHERE id = ?", [jid])?
            .ok_or_else(|| anyhow!("'NoneType' object is not subscriptable"))?;
        let wait = ROUTE_MIN_WAIT.max(2.0 * timeout_ms as f64 / 1000.0);
        let target12 = db::head(job.s("target").unwrap_or(""), 12);
        let key = match job.s("kind") {
            Some("trace") => RKey::Trace(
                args.get("tag").and_then(|v| v.as_u64()).ok_or_else(|| anyhow!("KeyError: 'tag'"))? as u32,
            ),
            Some("telemetry_remote") => RKey::Telem(target12),
            _ => RKey::Discover(target12),
        };
        let now = self.now();
        args.insert("sent_at".into(), jf(now));
        let jid = jid.unwrap_or(0);
        self.awaiting_result.insert(key, (jid, now + wait, args));
        let flood = *f.get(1).ok_or_else(|| anyhow!("index out of range"))? != 0;
        let r = json!({"stage": "sent", "flood": flood, "wait_s": round_int(wait)});
        self.store.job_update(jid, &[("result", sv_text(pyfmt::dumps_db(&r)))])?;
        Ok(())
    }

    fn route_result(&mut self, key: &RKey, result: Value, error: Option<&str>) -> Result<()> {
        let Some((jid, _, _)) = self.awaiting_result.shift_remove(key) else { return Ok(()) };
        let now = self.now();
        match error {
            Some(e) => self.store.job_update(jid, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                                    ("error", sv_text(e))])?,
            None => self.store.job_update(jid, &[("status", sv_text("done")), ("done_at", sv_real(now)),
                                                 ("result", sv_text(pyfmt::dumps_db(&result)))])?,
        }
        info!("route job {}: {}", jid, error.map(|e| e.to_string()).unwrap_or_else(|| py_repr(&result)));
        Ok(())
    }

    fn finish_job(&mut self, error: Option<&str>) -> Result<()> {
        let Some(j) = self.job.take() else { return Ok(()) };
        let result = j.result();
        let now = self.now();
        if let Some(e) = error {
            self.store.job_update(j.id, &[("status", sv_text("failed")), ("done_at", sv_real(now)), ("error", sv_text(e)),
                                          ("result", sv_text(pyfmt::dumps_db(&result)))])?;
            warn!("contact import failed: {} ({})", e, py_repr(&result));
        } else {
            self.store.job_update(j.id, &[("status", sv_text("done")), ("done_at", sv_real(now)),
                                          ("result", sv_text(pyfmt::dumps_db(&result)))])?;
            info!("contact import done: {}", py_repr(&result));
        }
        Ok(())
    }

    /// Call regularly: time-outs, DM retries, and picking up newly queued messages.
    pub fn tick(&mut self) -> Result<()> {
        let now = self.now();
        if let Some(busy) = self.busy {
            if now - self.busy_since > COMMAND_TIMEOUT {
                warn!("radio did not answer {} within {:.0}s; moving on", busy, COMMAND_TIMEOUT);
                if busy == "send" {
                    if let Some(s) = self.sending {
                        self.store.outbox_update(s, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                                      ("error", sv_text("radio did not answer"))])?;
                    }
                }
                if busy == "contacts" {
                    self.finish_job(Some("radio stopped answering during the contact list"))?;
                }
                if busy == "route" {
                    if let Some(j) = self.job_sending.take() {
                        self.store.job_update(j, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                                   ("error", sv_text("radio did not answer"))])?;
                    }
                }
                if busy == "advert" {
                    if let Some(j) = self.advert_job.take() {
                        self.store.job_update(j, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                                   ("error", sv_text("radio did not answer"))])?;
                    }
                }
                if busy == "telemetry" || busy == "battery" {
                    if let Some(j) = self.telemetry_job.take() {
                        let t = busy == "telemetry";
                        self.store.job_update(j, &[
                            ("status", sv_text(if t { "failed" } else { "done" })),
                            ("done_at", sv_real(now)),
                            ("error", if t { sv_text("radio did not answer") } else { SqlValue::Null }),
                        ])?;
                    }
                }
                self.scan_next = None;
                self.done()?;
            }
        }
        let expired: Vec<(RKey, i64, Option<f64>)> = self
            .awaiting_result
            .iter()
            .filter(|(_, (_, deadline, _))| now > *deadline)
            .map(|(k, (jid, _, args))| (k.clone(), *jid, args.get("sent_at").and_then(|v| v.as_f64())))
            .collect();
        for (key, jid, sent_at) in expired {
            self.late_ok.insert(key.clone(), (jid, sent_at.unwrap_or(now), now + LATE_ANSWER_WINDOW));
            let why = match key.kind() {
                "trace" => "no answer: a repeater on the route did not relay it, or is out of range",
                "telem" => "no answer. Companions answer only if their owner allows telemetry requests; repeaters \
                            and room servers only after a login. It may also be out of range or offline.",
                _ => "no answer from the node (it may be out of range or offline)",
            };
            self.route_result(&key, json!({}), Some(why))?;
        }
        let acks: Vec<(String, i64)> = self
            .awaiting_ack
            .iter()
            .filter(|(_, (_, deadline))| now > *deadline)
            .map(|(a, (oid, _))| (a.clone(), *oid))
            .collect();
        for (ack, oid) in acks {
            self.awaiting_ack.shift_remove(&ack);
            let row = db::row(&self.store.db, "SELECT attempts FROM outbox WHERE id = ?", [oid])?;
            if row.as_ref().map(|r| r.i("attempts").unwrap_or(0) < MAX_DM_ATTEMPTS).unwrap_or(false) {
                info!("no delivery confirmation for message {}; retrying", oid);
                self.store.outbox_update(oid, &[("status", sv_text("queued"))])?;
            } else {
                self.store.outbox_update(oid, &[
                    ("status", sv_text("failed")),
                    ("done_at", sv_real(now)),
                    ("error", sv_text(format!("no delivery confirmation after {MAX_DM_ATTEMPTS} tries"))),
                ])?;
            }
        }
        if self.outbox_enabled && now - self.last_watch_check >= WATCH_CHECK {
            self.last_watch_check = now;
            self.queue_watched(now)?;
        }
        if self.outbox_enabled && now >= self.next_telemetry {
            self.next_telemetry = now + TELEMETRY_INTERVAL;
            self.want_telemetry = true;
        }
        if self.outbox_enabled && self.busy.is_none() && now - self.last_outbox_poll >= OUTBOX_POLL {
            self.last_outbox_poll = now;
            self.next()?;
        }
        Ok(())
    }

    // -------------------------------------------------------------- sending
    fn send_outbox(&mut self, row: Row) -> Result<()> {
        let ts = self.now() as i64;
        let id = row.i("id").unwrap_or(0);
        let attempts = row.i("attempts").unwrap_or(0);
        let text = row.s("text").unwrap_or("").to_string();
        let is_dm = row.s("kind") == Some("dm");
        let built: Result<Vec<u8>, String> = if is_dm {
            match row.s("dest") {
                None => Err("fromhex() argument must be str, not None".into()),
                Some(d) => fromhex(&db::head(d, 12))
                    .and_then(|p| P::send_dm(&p, &text, ts as u32, attempts).map_err(|e| e.to_string())),
            }
        } else {
            match row.get("channel_idx").and_then(|v| v.as_i64()) {
                None => Err("'NoneType' object cannot be interpreted as an integer".into()),
                Some(c) if !(0..256).contains(&c) => Err("bytes must be in range(0, 256)".into()),
                Some(c) => Ok(P::send_channel(c as u8, &text, ts as u32)),
            }
        };
        let frame = match built {
            Ok(f) => f,
            Err(e) => {
                self.store.outbox_update(id, &[("status", sv_text("failed")), ("done_at", sv_int(ts)),
                                               ("error", sv_text(format!("bad message: {e}")))])?;
                return self.next();
            }
        };
        self.sending = Some(id);
        self.store.outbox_update(id, &[("status", sv_text("sending")), ("attempts", sv_int(attempts + 1))])?;
        let where_ = if is_dm {
            format!("dm {}", row.s("dest").unwrap_or(""))
        } else {
            format!("ch{}", pyfmt::py_str(&row.v("channel_idx")))
        };
        info!("sending message {} ({}, try {}): {}", id, where_, attempts + 1, text);
        self.begin("send", &frame);
        Ok(())
    }

    fn self_key(&self) -> Result<String> {
        Ok(db::head(&self.store.get_meta("self_pubkey")?.unwrap_or_default(), 12))
    }

    // -------------------------------------------------------------- frames
    pub fn handle(&mut self, f: &[u8], at: Option<f64>) -> Result<()> {
        if f.is_empty() {
            return Ok(());
        }
        let code = f[0];
        let busy = self.busy;
        match code {
            P::PUSH_RX_LOG => {
                let rx = P::parse_rx_log(f)?;
                self.rx_log(rx, at)?;
            }
            P::PUSH_MSG_WAITING => self.start_sync()?,
            P::RESP_CONTACT_MSG | P::RESP_CONTACT_MSG_V3 | P::RESP_CHANNEL_MSG | P::RESP_CHANNEL_MSG_V3 => {
                let msg = P::parse_message(f)?.expect("message code");
                self.store.record_message(&msg, at)?;
                *self.stats.get_mut("messages").unwrap() += 1;
                let where_ = if msg.kind == "channel" {
                    format!("ch{}", msg.channel_idx.unwrap_or(0))
                } else {
                    format!("dm from {}", hex::encode(msg.sender_prefix.as_deref().unwrap_or(&[])))
                };
                info!("message ({}): {}", where_, msg.text);
                if self.busy == Some("sync") {
                    self.busy_since = self.now();
                    self.send(&P::sync_next_message());
                }
            }
            P::PUSH_TELEMETRY_RESPONSE => {
                let t = P::parse_telemetry(f);
                let prefix = hex::encode(&t.prefix);
                let rows: Vec<(i64, String, String, f64)> =
                    t.readings.iter().map(|r| (r.channel as i64, r.metric.clone(), r.unit.clone(), r.value)).collect();
                let desc = t
                    .readings
                    .iter()
                    .map(|r| format!("ch{} {} {}{}", r.channel, r.metric, fmt_g(r.value), r.unit))
                    .collect::<Vec<_>>()
                    .join(", ");
                info!("telemetry from {}: {}", prefix, if desc.is_empty() { "nothing".to_string() } else { desc });
                let self_key = self.self_key()?;
                if prefix != self_key || self.busy != Some("telemetry") {
                    return self.remote_telemetry(&prefix, &rows);
                }
                let when = self.telemetry_at.filter(|x| *x != 0.0).or(at.filter(|x| *x != 0.0)).unwrap_or_else(|| self.now());
                let n = self.store.record_telemetry(&prefix, &rows, when)?;
                if self.busy == Some("telemetry") {
                    *self.stats.entry("telemetry").or_insert(0) += n as i64;
                    self.begin("battery", &P::get_battery()); // storage use, same moment
                }
            }
            P::RESP_BATTERY if busy == Some("battery") => {
                let b = P::parse_battery(f)?;
                let self_key = self.self_key()?;
                if let (Some(total), Some(used)) = (b.storage_total_kb, b.storage_used_kb) {
                    if total != 0 && !self_key.is_empty() {
                        let pct = round_to(100.0 * used as f64 / total as f64, 1);
                        let when = self.telemetry_at.filter(|x| *x != 0.0).unwrap_or_else(|| self.now());
                        self.store.record_telemetry(&self_key, &[(0, "storage_used".into(), "%".into(), pct)], when)?;
                    }
                }
                self.telemetry_done(None)?;
            }
            P::RESP_NO_MORE_MESSAGES => {
                if busy == Some("sync") {
                    self.done()?;
                }
            }
            P::RESP_SELF_INFO => {
                let info = P::parse_self_info(f)?;
                self.store.set_meta("self_pubkey", &hex::encode(&info.pubkey))?;
                self.store.set_meta("self_name", &info.name)?;
                self.store.set_meta(
                    "radio",
                    &format!("{:.3} MHz BW{} SF{} CR{} {} dBm", info.freq_mhz, fmt_g(info.bw_khz), info.sf, info.cr, info.tx_power),
                )?;
                info!(
                    "connected to {} ({}) radio {:.3} MHz BW{} SF{} CR{}",
                    info.name,
                    db::head(&hex::encode(&info.pubkey), 12),
                    info.freq_mhz,
                    fmt_g(info.bw_khz),
                    info.sf,
                    info.cr
                );
            }
            P::RESP_DEVICE_INFO => {
                let info = P::parse_device_info(f)?;
                self.store.set_meta("max_channels", &info.max_channels.to_string())?;
                if info.max_channels != 0 {
                    self.start_channel_scan(info.max_channels)?;
                }
            }
            P::RESP_CURR_TIME => {
                let radio = P::u32le(f, 1)?;
                info!("radio clock is {:+.0} s from this machine", radio as f64 - self.now());
            }
            P::RESP_CONTACTS_START if busy == Some("contacts") => {
                let n = P::u32le(f, 1)?;
                if let Some(j) = self.job.as_mut() {
                    j.expected = Some(n as i64);
                }
                self.busy_since = self.now();
            }
            P::RESP_CONTACT if busy == Some("contacts") => {
                self.busy_since = self.now(); // a long list is fine as long as frames keep coming
                match P::parse_contact(f) {
                    Err(e) => {
                        if let Some(j) = self.job.as_mut() {
                            j.errors += 1;
                        }
                        warn!("bad contact frame: {}", e);
                    }
                    Ok(c) => {
                        let outcome = self.store.import_contact(&c, Some(self.now()))?;
                        if let Some(j) = self.job.as_mut() {
                            j.contacts += 1;
                            match outcome {
                                "new" => j.new += 1,
                                "updated" => j.updated += 1,
                                _ => j.unchanged += 1,
                            }
                            if c.lat.is_some() {
                                j.with_location += 1;
                            }
                        }
                    }
                }
            }
            P::RESP_END_OF_CONTACTS if busy == Some("contacts") => {
                self.finish_job(None)?;
                self.done()?;
            }
            P::RESP_CHANNEL_INFO if busy == Some("scan") => {
                let ch = P::parse_channel_info(f)?;
                self.store.set_channel(ch.idx as i64, Some(&ch.name), ch.hash.as_deref(), ch.configured)?;
                if (ch.idx as u32 + 1) < self.scan_max as u32 {
                    let nx = ch.idx + 1;
                    self.scan_next = Some(nx);
                    self.busy_since = self.now();
                    self.send(&P::get_channel(nx));
                } else {
                    self.scan_done()?;
                }
            }
            P::RESP_SENT if busy == Some("route") => {
                self.route_sent(f)?;
                self.done()?;
            }
            P::PUSH_TRACE_DATA => {
                let t = P::parse_trace_data(f)?;
                let res = json!({
                    "path": t.path.iter().map(hex::encode).collect::<Vec<_>>(),
                    "snrs": t.snrs.iter().map(|x| jf(*x)).collect::<Vec<_>>(),
                    "final_snr": jf(t.final_snr),
                });
                let key = RKey::Trace(t.tag);
                if self.awaiting_result.contains_key(&key) {
                    self.route_result(&key, res, None)?;
                } else if let Value::Object(m) = res {
                    self.late_result(&key, m)?;
                }
            }
            P::PUSH_PATH_DISCOVERY_RESPONSE => {
                let d = P::parse_path_discovery(f)?;
                let prefix = hex::encode(&d.prefix);
                let key = RKey::Discover(prefix.clone());
                if self.awaiting_result.contains_key(&key) || self.late_ok.contains_key(&key) {
                    let out_hex = d.out_path.as_ref().map(|p| P::hex_path(p));
                    let in_hex = d.in_path.as_ref().map(|p| P::hex_path(p));
                    if let Some(o) = &out_hex {
                        // the radio now has (and uses) this route to the node
                        self.store.db.execute(
                            "UPDATE nodes SET contact_path = ?, contact_synced_at = ?, from_contacts = 1 WHERE pubkey LIKE ?",
                            params![o, self.now(), format!("{prefix}%")],
                        )?;
                    }
                    let res = json!({"out_path": out_hex, "in_path": in_hex});
                    if self.awaiting_result.contains_key(&key) {
                        self.route_result(&key, res, None)?;
                    } else if let Value::Object(m) = res {
                        self.late_result(&key, m)?;
                    }
                }
            }
            P::RESP_SENT if busy == Some("send") => {
                let ack = hex::encode(&f[2.min(f.len())..6.min(f.len())]);
                let timeout_ms = P::u32le(f, 6)?;
                let now = self.now();
                let flood = *f.get(1).ok_or_else(|| anyhow!("index out of range"))? != 0;
                if let Some(s) = self.sending {
                    self.store.outbox_update(s, &[
                        ("status", sv_text("sent")),
                        ("sent_at", sv_real(now)),
                        ("expected_ack", sv_text(ack.clone())),
                        ("route", sv_text(if flood { "flood" } else { "direct" })),
                    ])?;
                }
                let sending = self.sending.unwrap_or(0);
                self.awaiting_ack.insert(ack, (sending, now + MIN_ACK_WAIT.max(2.0 * timeout_ms as f64 / 1000.0)));
                *self.stats.get_mut("sent").unwrap() += 1;
                self.done()?;
            }
            P::PUSH_SEND_CONFIRMED => {
                let ack = hex::encode(&f[1.min(f.len())..5.min(f.len())]);
                if self.awaiting_ack.contains_key(&ack) {
                    let (oid, _) = self.awaiting_ack.shift_remove(&ack).unwrap();
                    let rtt = P::u32le(f, 5)?;
                    self.store.outbox_update(oid, &[("status", sv_text("delivered")), ("done_at", sv_real(self.now())),
                                                    ("rtt_ms", sv_int(rtt as i64))])?;
                    info!("message {} delivered ({} ms)", oid, rtt);
                }
            }
            P::RESP_OK => {
                if busy == Some("send") && self.sending.is_some() {
                    // channel message accepted
                    let now = self.now();
                    self.store.outbox_update(self.sending.unwrap(), &[("status", sv_text("sent")), ("sent_at", sv_real(now)),
                                                                      ("done_at", sv_real(now))])?;
                    *self.stats.get_mut("sent").unwrap() += 1;
                    self.done()?;
                } else if busy == Some("time") {
                    info!("radio clock set");
                    self.done()?;
                } else if busy == Some("advert") && self.advert_job.is_some() {
                    let j = self.advert_job.take().unwrap();
                    self.store.job_update(j, &[("status", sv_text("done")), ("done_at", sv_real(self.now()))])?;
                    info!("advert sent (job {})", j);
                    self.done()?;
                }
            }
            P::RESP_ERR => {
                let err = match f.get(1) {
                    Some(c) => err_text(*c).map(|s| s.to_string()).unwrap_or_else(|| format!("radio error {c}")),
                    None => err_text(0).map(|s| s.to_string()).unwrap_or_else(|| "radio error ?".into()),
                };
                let now = self.now();
                if busy == Some("send") && self.sending.is_some() {
                    let s = self.sending.unwrap();
                    self.store.outbox_update(s, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                                  ("error", sv_text(err.clone()))])?;
                    warn!("message {} failed: {}", s, err);
                    self.done()?;
                } else if busy == Some("scan") {
                    self.scan_done()?; // e.g. firmware with fewer slots than reported
                } else if busy == Some("contacts") {
                    self.finish_job(Some(&format!("radio refused the contact list: {err}")))?;
                    self.done()?;
                } else if busy == Some("route") && self.job_sending.is_some() {
                    let j = self.job_sending.take().unwrap();
                    self.store.job_update(j, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                               ("error", sv_text(err))])?;
                    self.done()?;
                } else if busy == Some("time") {
                    info!("radio refused clock set: {}", err);
                    self.done()?;
                } else if busy == Some("advert") && self.advert_job.is_some() {
                    let j = self.advert_job.take().unwrap();
                    self.store.job_update(j, &[("status", sv_text("failed")), ("done_at", sv_real(now)),
                                               ("error", sv_text(err))])?;
                    self.done()?;
                } else if busy == Some("telemetry") {
                    self.telemetry_done(Some(&format!("radio refused the telemetry request: {err}")))?;
                } else if busy == Some("battery") {
                    self.telemetry_done(None)?; // sensors were stored; storage use is optional
                } else if busy == Some("sync") {
                    self.done()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Another node's answer. Stored only if that node is being logged on purpose; the job
    /// keeps the values either way, so the map can show a one-off request.
    fn remote_telemetry(&mut self, prefix: &str, rows: &[(i64, String, String, f64)]) -> Result<()> {
        let key = RKey::Telem(prefix.to_string());
        let mut result = Map::new();
        result.insert("readings".into(), rows_to_readings(rows));
        if self.awaiting_result.contains_key(&key) {
            self.route_result(&key, Value::Object(result), None)?;
        } else if !self.late_result(&key, result)? {
            info!("telemetry from {} not asked for; ignored", prefix);
            return Ok(());
        }
        let node = db::row(&self.store.db, "SELECT pubkey FROM nodes WHERE pubkey LIKE ?", [format!("{prefix}%")])?;
        if let Some(n) = node {
            if self.store.watched(n.s("pubkey").unwrap_or(""))? && !rows.is_empty() {
                self.store.record_telemetry(prefix, rows, self.now())?;
            }
        }
        Ok(())
    }

    /// Logged nodes that are due another request (each at most once per its interval).
    fn queue_watched(&mut self, now: f64) -> Result<()> {
        let due = db::rows(
            &self.store.db,
            "SELECT node FROM telemetry_watch WHERE last_request_at IS NULL OR last_request_at + interval_s <= ?",
            [now],
        )?;
        for r in due {
            let node = r.s("node").unwrap_or("").to_string();
            self.store.queue_job("telemetry_remote", Some("scheduled"), Some(&node), None)?;
            self.store.db.execute("UPDATE telemetry_watch SET last_request_at = ? WHERE node = ?", params![now, node])?;
        }
        Ok(())
    }

    fn telemetry_done(&mut self, error: Option<&str>) -> Result<()> {
        if let Some(j) = self.telemetry_job.take() {
            let now = self.now();
            self.store.job_update(j, &[
                ("status", sv_text(if error.is_some() { "failed" } else { "done" })),
                ("done_at", sv_real(now)),
                ("error", error.map(sv_text).unwrap_or(SqlValue::Null)),
            ])?;
        }
        if let Some(e) = error {
            warn!("{}", e);
        }
        self.done()
    }

    fn scan_done(&mut self) -> Result<()> {
        self.scan_next = None;
        let rows = db::rows(&self.store.db, "SELECT idx, name, hash FROM channels ORDER BY idx", [])?;
        let s = rows
            .iter()
            .map(|r| format!("{}:{} (id {})", pyfmt::py_str(&r.v("idx")), pyfmt::py_str(&r.v("name")), pyfmt::py_str(&r.v("hash"))))
            .collect::<Vec<_>>()
            .join(", ");
        info!("channels: {}", if s.is_empty() { "none".to_string() } else { s });
        self.done()
    }

    fn rx_log(&mut self, rx: RxLog, at: Option<f64>) -> Result<()> {
        *self.stats.get_mut("packets").unwrap() += 1;
        let (pkt, err) = match decode_packet(&rx.raw) {
            Ok(p) => (Some(p), None),
            Err(e) => {
                *self.stats.get_mut("decode_errors").unwrap() += 1;
                (None, Some(e.to_string()))
            }
        };
        self.store.record_packet(&rx, pkt.as_ref(), err.as_deref(), at)?;
        if let Some(p) = &pkt {
            if let Some(a) = &p.advert {
                *self.stats.get_mut("adverts").unwrap() += 1;
                let name = match &a.name {
                    Some(n) if !n.is_empty() => n.clone(),
                    _ => db::head(&a.pubkey_hex(), 12),
                };
                let path = p.path_hex();
                let loc = match (a.lat, a.lon) {
                    (Some(lat), Some(lon)) => format!(" at {lat:.4},{lon:.4}"),
                    _ => String::new(),
                };
                info!(
                    "advert {:<24} {:<8} {} hops via [{}] snr={:.1}{}",
                    name,
                    a.node_type,
                    p.hops(),
                    if path.is_empty() { "direct" } else { &path },
                    rx.snr,
                    loc
                );
            }
        }
        Ok(())
    }

    pub fn stats_value(&self) -> Value {
        Value::Object(self.stats.iter().map(|(k, v)| (k.to_string(), Value::from(*v))).collect())
    }
}

/// Opens a link to the radio (serial path or ble:MAC).
pub type Opener<'o> = dyn FnMut(&str) -> Result<Box<dyn Link>> + 'o;

/// Listen until `stop` is set, reconnecting on errors (after `retry_seconds`, 5 s as in Python).
pub fn run(port: &str, store: &Store, opener: &mut Opener<'_>, retry_seconds: f64, stop: Arc<AtomicBool>) -> Result<()> {
    let n = store.outbox_recover()?;
    if n > 0 {
        warn!("{} message(s) were mid-send when the logger stopped; marked failed", n);
    }
    while !stop.load(Ordering::SeqCst) {
        info!("opening {}", port);
        match session(port, store, opener, &stop) {
            Ok(()) => {}
            Err(e) => warn!("link error: {}; retrying in {:.0}s", e, retry_seconds),
        }
        // sleep in small steps so a stop request is noticed quickly
        let end = std::time::Instant::now() + Duration::from_secs_f64(retry_seconds);
        while std::time::Instant::now() < end && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

fn session(port: &str, store: &Store, opener: &mut Opener<'_>, stop: &AtomicBool) -> Result<()> {
    let link: Rc<RefCell<Box<dyn Link>>> = Rc::new(RefCell::new(opener(port)?));
    let send_err: Rc<RefCell<Option<anyhow::Error>>> = Rc::new(RefCell::new(None));
    let result = (|| -> Result<()> {
        let (l2, e2) = (link.clone(), send_err.clone());
        let send: SendFn = Box::new(move |frame: &[u8]| {
            if e2.borrow().is_some() {
                return;
            }
            if let Err(e) = l2.borrow_mut().send(frame) {
                *e2.borrow_mut() = Some(e);
            }
        });
        let mut handler = Handler::new(store, Some(send), None, None);
        let check = |h: &Rc<RefCell<Option<anyhow::Error>>>| -> Result<()> {
            match h.borrow_mut().take() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        };
        link.borrow_mut().send(&P::app_start())?;
        link.borrow_mut().send(&P::get_device_time())?; // logs how far off the radio clock was
        link.borrow_mut().send(&P::device_query())?; // reply starts the channel-list scan
        let now = crate::store::now() as i64;
        if now > 1_700_000_000 {
            // only if this machine's own clock looks sane
            handler.request_time(now as u32)?;
        }
        handler.start_sync()?; // drain anything queued while we were away
        check(&send_err)?;
        let mut last_stats = crate::store::now();
        while !stop.load(Ordering::SeqCst) {
            let frames = link.borrow_mut().poll()?;
            for f in frames {
                handler.handle(&f, None)?;
                check(&send_err)?;
            }
            handler.tick()?;
            check(&send_err)?;
            if crate::store::now() - last_stats > 600.0 {
                info!("stats: {}", py_repr(&handler.stats_value()));
                last_stats = crate::store::now();
            }
        }
        Ok(())
    })();
    link.borrow_mut().close();
    result
}

/// Feed a capture file (JSON lines with 't' and 'hex') through the handler.
pub fn replay<I: IntoIterator<Item = String>>(lines: I, store: &Store) -> Result<Value> {
    let mut handler = Handler::passive(store);
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let rec: Value = serde_json::from_str(line)?;
        let hx = rec.get("hex").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("KeyError: 'hex'"))?;
        let frame = fromhex(hx).map_err(|e| anyhow!(e))?;
        handler.handle(&frame, rec.get("t").and_then(|v| v.as_f64()))?;
    }
    Ok(handler.stats_value())
}
