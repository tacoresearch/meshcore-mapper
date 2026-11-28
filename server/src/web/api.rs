//! The JSON the web page reads, built exactly as the Python `web.py` builds it (same keys in the
//! same order, same int/float types, same rounding).

use std::collections::HashMap;

use rusqlite::params;
use serde_json::{json, Map, Value};

use crate::auth::{ApiError, AuthFail};
use crate::db::{self, head, or_str, Row, RowExt};
use crate::geo::{bearing_deg, compass, distance_km};
use crate::listener::TELEMETRY_INTERVAL;
use crate::pyfmt::{self, jf, round_to};
use crate::report::{self, join_names, KM_PER_MILE};
use crate::store::{now, Store};

pub type R<T> = Result<T, AuthFail>;

pub const REPEATING_TYPES: [&str; 2] = ["repeater", "room"];

fn send_error(msg: impl Into<String>, status: u16) -> AuthFail {
    AuthFail::Api(ApiError::new(msg, status))
}

fn internal(msg: impl Into<String>) -> AuthFail {
    AuthFail::Other(anyhow::anyhow!(msg.into()))
}

fn json_obj(s: Option<&str>) -> R<Map<String, Value>> {
    let s = s.filter(|x| !x.is_empty()).unwrap_or("{}");
    match serde_json::from_str::<Value>(s).map_err(|e| internal(e.to_string()))? {
        Value::Object(m) => Ok(m),
        _ => Err(internal("'list' object has no attribute 'get'")),
    }
}

/// Maps path hashes to repeaters, built once per request.
pub struct Resolver {
    by_prefix: HashMap<String, Vec<Row>>,
}

impl Resolver {
    pub fn new(store: &Store) -> R<Resolver> {
        let mut by_prefix: HashMap<String, Vec<Row>> = HashMap::new();
        for r in db::rows(&store.db, "SELECT pubkey, name, node_type, lat, lon FROM nodes WHERE node_type IN (?, ?)",
                          params![REPEATING_TYPES[0], REPEATING_TYPES[1]])? {
            let key = r.s("pubkey").unwrap_or("").to_string();
            // Index every prefix length we might see (1-3 byte hashes).
            for n in [2, 4, 6] {
                by_prefix.entry(head(&key, n)).or_default().push(r.clone());
            }
        }
        Ok(Resolver { by_prefix })
    }

    pub fn candidates(&self, h: &str) -> &[Row] {
        self.by_prefix.get(h).map(|v| v.as_slice()).unwrap_or(&[])
    }

    fn names(&self, h: &str) -> Vec<String> {
        self.candidates(h).iter().map(|x| or_str(x.s("name"), &head(x.s("pubkey").unwrap_or(""), 8)).to_string()).collect()
    }

    pub fn name(&self, h: &str) -> String {
        let names = self.names(h);
        if names.is_empty() {
            return format!("#{h}");
        }
        join_names(&names)
    }

    /// (lon, lat) of the hop if exactly one repeater has this hash and it shares a location.
    pub fn point(&self, h: &str) -> Option<(f64, f64)> {
        let c = self.candidates(h);
        if c.len() == 1 && !c[0].is_null("lat") {
            return Some((c[0].f("lon").unwrap_or(f64::NAN), c[0].f("lat").unwrap_or(f64::NAN)));
        }
        None
    }

    /// Everything known about one hop, for the route view.
    pub fn hop(&self, h: &str) -> Value {
        let c = self.candidates(h);
        let mut out = Map::new();
        out.insert("hash".into(), json!(h));
        out.insert("lat".into(), Value::Null);
        out.insert("lon".into(), Value::Null);
        out.insert("pubkey".into(), Value::Null);
        out.insert("names".into(), json!(self.names(h)));
        if c.is_empty() {
            out.insert("status".into(), json!("unknown"));
        } else if c.len() > 1 {
            out.insert("status".into(), json!("ambiguous"));
        } else {
            out.insert("pubkey".into(), c[0].v("pubkey"));
            if c[0].is_null("lat") {
                out.insert("status".into(), json!("no-location"));
            } else {
                out.insert("status".into(), json!("located"));
                out.insert("lat".into(), c[0].v("lat"));
                out.insert("lon".into(), c[0].v("lon"));
            }
        }
        Value::Object(out)
    }
}

fn split_path(p: &str) -> Vec<&str> {
    if p.is_empty() {
        Vec::new()
    } else {
        p.split(',').collect()
    }
}

fn home_json(home: Option<(f64, f64)>) -> Value {
    match home {
        Some((lat, lon)) => json!({"lat": jf(lat), "lon": jf(lon)}),
        None => Value::Null,
    }
}

/// A contact's stored route (radio side first) as an origin-first path like advert paths.
/// None = no known route.
pub fn contact_route(contact_path: Option<&str>) -> Option<String> {
    let p = contact_path?;
    if p.is_empty() {
        return Some(String::new());
    }
    let mut v: Vec<&str> = p.split(',').collect();
    v.reverse();
    Some(v.join(","))
}

fn node_contact_route(node: &Row) -> Option<String> {
    if node.truthy("from_contacts") {
        contact_route(node.s("contact_path"))
    } else {
        None
    }
}

/// One node and every distinct route it has been heard over, hop by hop.
pub fn node_routes(store: &Store, pubkey: &str) -> R<Option<Value>> {
    let Some(node) = db::row(&store.db, "SELECT * FROM nodes WHERE pubkey = ?", [pubkey])? else { return Ok(None) };
    let home = report::get_home(store)?;
    let res = Resolver::new(store)?;
    let mut routes = Vec::new();
    let mut paths = Vec::new();
    for r in db::rows(
        &store.db,
        "SELECT path, MIN(hops) hops, COUNT(*) heard, MAX(snr) best_snr, MAX(heard_at) last_heard,
                  MIN(heard_at) first_heard
           FROM receptions WHERE pubkey = ? GROUP BY path ORDER BY hops, heard DESC",
        [pubkey],
    )? {
        let path = r.s("path").unwrap_or("").to_string();
        let hops: Vec<Value> = split_path(&path).iter().map(|h| res.hop(h)).collect();
        paths.push(path.clone());
        routes.push(json!({
            "path": path, "hops": hops, "heard": r.v("heard"), "best_snr": r.v("best_snr"),
            "first_heard": r.v("first_heard"), "last_heard": r.v("last_heard"), "source": "advert",
        }));
    }
    // The route the radio itself uses to reach this node (from its contact list).
    if let Some(cpath) = node_contact_route(&node) {
        if !paths.contains(&cpath) {
            let hops: Vec<Value> = split_path(&cpath).iter().map(|h| res.hop(h)).collect();
            routes.push(json!({
                "path": cpath, "hops": hops, "heard": 0, "best_snr": null, "first_heard": null,
                "last_heard": node.v("contact_synced_at"), "source": "contacts",
            }));
        }
    }
    let mut n = node.clone();
    if let (Some(h), Some(lat)) = (home, node.f("lat")) {
        let lon = node.f("lon").unwrap_or(f64::NAN);
        let d = distance_km(h.0, h.1, lat, lon);
        n.insert("miles".into(), jf(round_to(d / KM_PER_MILE, 1)));
        n.insert("dir".into(), json!(compass(bearing_deg(h.0, h.1, lat, lon))));
    }
    // What the route button will do, and the last result for this node.
    let action = if node.s("node_type") == Some("repeater") && best_route(store, &node)?.is_some() { "trace" } else { "discover" };
    n.insert("route_action".into(), json!(action));
    let job = latest_route_job(store, pubkey)?;
    Ok(Some(json!({
        "node": n,
        "home": home_json(home),
        "routes": routes,
        "route_job": route_job_view(store, job.as_ref())?,
        "telemetry": node_telemetry(store, &node)?,
    })))
}

type Pt = (f64, f64);
/// Sorted segment (as float bit patterns) -> (a, b, count).
type LinkCounts = indexmap::IndexMap<(u64, u64, u64, u64), (Pt, Pt, i64)>;

fn pt_json(p: Pt) -> Value {
    json!([jf(p.0), jf(p.1)])
}

fn pt_cmp(a: &Pt, b: &Pt) -> std::cmp::Ordering {
    a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
}

pub fn map_data(store: &Store) -> R<Value> {
    let home = report::get_home(store)?;
    let self_key = store.get_meta("self_pubkey")?.unwrap_or_default();
    let res = Resolver::new(store)?;
    let home_pt = home.map(|h| (h.1, h.0));

    let mut best: HashMap<String, String> = HashMap::new();
    for r in db::rows(
        &store.db,
        "SELECT pubkey, path FROM (
                   SELECT pubkey, path, ROW_NUMBER() OVER (PARTITION BY pubkey ORDER BY hops, snr DESC) rn
                   FROM receptions) WHERE rn = 1",
        [],
    )? {
        best.insert(r.s("pubkey").unwrap_or("").to_string(), r.s("path").unwrap_or("").to_string());
    }

    let mut nodes: Vec<Map<String, Value>> = Vec::new();
    let mut unlocated: Vec<Map<String, Value>> = Vec::new();
    let mut located: HashMap<String, Pt> = HashMap::new();
    for r in db::rows(&store.db, "SELECT * FROM nodes WHERE pubkey != ? ORDER BY last_heard DESC", [&self_key])? {
        let key = r.s("pubkey").unwrap_or("").to_string();
        let mut source = "advert";
        let mut min_hops = r.v("min_hops");
        let path: String = match best.get(&key) {
            Some(p) => p.clone(),
            None => {
                // Never heard live: fall back to the route in the radio's contact list, if any.
                source = if r.truthy("from_contacts") { "contacts" } else { "advert" };
                let p = contact_route(r.s("contact_path"));
                if let Some(p) = &p {
                    if min_hops.is_null() {
                        min_hops = json!(if p.is_empty() { 0 } else { p.split(',').count() });
                    }
                }
                p.unwrap_or_default()
            }
        };
        let hops = split_path(&path);
        let mut item = Map::new();
        item.insert("pubkey".into(), json!(key));
        item.insert("name".into(), json!(or_str(r.s("name"), &head(&key, 12))));
        item.insert("type".into(), json!(or_str(r.s("node_type"), "?")));
        item.insert("min_hops".into(), min_hops);
        item.insert("receptions".into(), r.v("receptions"));
        item.insert("last_heard".into(), r.v("last_heard"));
        item.insert("first_heard".into(), r.v("first_heard"));
        item.insert("route".into(), json!(hops.iter().map(|h| res.name(h)).collect::<Vec<_>>()));
        item.insert("path".into(), json!(path));
        item.insert("source".into(), json!(source)); // 'advert' = heard live; 'contacts' = only from the contact list
        item.insert("route_known".into(), json!(source == "advert" || !r.is_null("contact_path")));
        if r.is_null("lat") {
            unlocated.push(item);
            continue;
        }
        let (lat, lon) = (r.f("lat").unwrap_or(f64::NAN), r.f("lon").unwrap_or(f64::NAN));
        item.insert("lat".into(), r.v("lat"));
        item.insert("lon".into(), r.v("lon"));
        if let Some(h) = home {
            let d = distance_km(h.0, h.1, lat, lon);
            item.insert("miles".into(), jf(round_to(d / KM_PER_MILE, 1)));
            item.insert("dir".into(), json!(compass(bearing_deg(h.0, h.1, lat, lon))));
        }
        // Route line: node -> each locatable repeater -> home. Unlocatable hops are skipped,
        // and the line is flagged incomplete so the page can draw it dashed.
        let mut coords = vec![(lon, lat)];
        let mut complete = true;
        for h in &hops {
            match res.point(h) {
                Some(p) => coords.push(p),
                None => complete = false,
            }
        }
        if let Some(hp) = home_pt {
            coords.push(hp);
        }
        item.insert("route_coords".into(), Value::Array(coords.into_iter().map(pt_json).collect()));
        item.insert("route_complete".into(), json!(complete));
        located.entry(key).or_insert((lon, lat));
        nodes.push(item);
    }

    // Links: every hop-to-hop segment seen in any advert reception, where both ends are known.
    let mut links: LinkCounts = indexmap::IndexMap::new();
    for r in db::rows(&store.db, "SELECT path, pubkey, COUNT(*) n FROM receptions GROUP BY path, pubkey", [])? {
        let path = r.s("path").unwrap_or("");
        let n = r.i("n").unwrap_or(0);
        let mut pts: Vec<Option<Pt>> = vec![located.get(r.s("pubkey").unwrap_or("")).copied()];
        pts.extend(split_path(path).iter().map(|h| res.point(h)));
        pts.push(home_pt);
        for w in pts.windows(2) {
            if let (Some(a), Some(b)) = (w[0], w[1]) {
                if a != b {
                    let (x, y) = if pt_cmp(&a, &b) == std::cmp::Ordering::Greater { (b, a) } else { (a, b) };
                    let k = (x.0.to_bits(), x.1.to_bits(), y.0.to_bits(), y.1.to_bits());
                    links.entry(k).or_insert((x, y, 0)).2 += n;
                }
            }
        }
    }
    let mut links: Vec<(Pt, Pt, i64)> = links.into_values().collect();
    links.sort_by_key(|l| std::cmp::Reverse(l.2)); // stable, like Counter.most_common()

    let n_nodes = nodes.len();
    let n_unloc = unlocated.len();
    Ok(json!({
        "generated_at": jf(now()),
        "home": home_json(home),
        "self": {"name": store.get_meta("self_name")?, "radio": store.get_meta("radio")?},
        "nodes": nodes,
        "unlocated": unlocated,
        "links": links.into_iter().map(|(a, b, c)| json!({"a": pt_json(a), "b": pt_json(b), "count": c})).collect::<Vec<_>>(),
        "stats": {
            "nodes": n_nodes + n_unloc,
            "located": n_nodes,
            "packets": db::scalar(&store.db, "SELECT COUNT(*) FROM packets", [])?,
            "since": db::scalar(&store.db, "SELECT MIN(heard_at) FROM packets", [])?,
            "messages": db::scalar(&store.db, "SELECT COUNT(*) FROM messages", [])?,
        },
    }))
}

/// Channel messages arrive as 'SenderName: message' (MeshCore puts the name in the text).
pub fn split_channel_text(text: &str) -> (Option<String>, String) {
    if let Some((name, body)) = text.split_once(": ") {
        if !name.is_empty() && name.chars().count() <= 40 {
            return (Some(name.to_string()), body.to_string());
        }
    }
    (None, text.to_string())
}

fn dm_name(store: &Store, prefix: &str) -> R<String> {
    let m = db::row(&store.db, "SELECT name FROM nodes WHERE pubkey LIKE ?", [format!("{prefix}%")])?;
    Ok(match m.as_ref().and_then(|m| m.s("name")).filter(|s| !s.is_empty()) {
        Some(n) => n.to_string(),
        None => format!("#{}", head(prefix, 8)),
    })
}

/// Which node sent a message, for the clickable names in the chat.
struct SenderLookup<'a> {
    store: &'a Store,
    self_key: String,
    cache: HashMap<(char, String), Value>,
}

impl<'a> SenderLookup<'a> {
    fn new(store: &'a Store) -> R<Self> {
        Ok(SenderLookup { store, self_key: store.get_meta("self_pubkey")?.unwrap_or_default(), cache: HashMap::new() })
    }

    fn info(&self, rows: Vec<Row>) -> Value {
        let rows: Vec<Row> = rows.into_iter().filter(|r| r.s("pubkey") != Some(self.self_key.as_str())).collect();
        let Some(r) = rows.first() else { return Value::Null };
        json!({"key": r.v("pubkey"), "name": r.v("name"), "type": or_str(r.s("node_type"), "?"),
               "located": !r.is_null("lat"), "last_heard": r.v("last_heard"),
               "heard_live": r.i("receptions").unwrap_or(0) > 0, "matches": rows.len()})
    }

    fn by_name(&mut self, name: Option<&str>) -> R<Value> {
        let Some(name) = name.filter(|n| !n.is_empty()) else { return Ok(Value::Null) };
        let k = ('n', name.to_string());
        if !self.cache.contains_key(&k) {
            let rows = db::rows(&self.store.db, "SELECT * FROM nodes WHERE name = ? ORDER BY last_heard DESC", [name])?;
            let v = self.info(rows);
            self.cache.insert(k.clone(), v);
        }
        Ok(self.cache[&k].clone())
    }

    fn by_prefix(&mut self, prefix: &str) -> R<Value> {
        let k = ('p', prefix.to_string());
        if !self.cache.contains_key(&k) {
            let rows = db::rows(&self.store.db, "SELECT * FROM nodes WHERE pubkey LIKE ? ORDER BY last_heard DESC",
                                [format!("{prefix}%")])?;
            let v = self.info(rows);
            self.cache.insert(k.clone(), v);
        }
        Ok(self.cache[&k].clone())
    }
}

/// Every known conversation: radio channels, channels heard but not readable, and DMs.
pub fn chats(store: &Store) -> R<Value> {
    let mut channels = Vec::new();
    let mut known: Vec<Value> = Vec::new();
    for c in db::rows(&store.db, "SELECT * FROM channels ORDER BY idx", [])? {
        known.push(c.v("hash"));
        let idx = c.v("idx");
        let s = db::row(&store.db, "SELECT COUNT(*) n, MAX(received_at) last FROM messages WHERE kind='channel' AND channel_idx=?",
                        [db::to_sql(&idx)])?.unwrap_or_default();
        let last = db::row(&store.db,
                           "SELECT text FROM messages WHERE kind='channel' AND channel_idx=? ORDER BY received_at DESC LIMIT 1",
                           [db::to_sql(&idx)])?;
        let heard = db::scalar(&store.db, "SELECT COUNT(*) FROM packets WHERE channel_hash=?", [db::to_sql(&c.v("hash"))])?;
        channels.push(json!({"idx": idx, "name": c.v("name"), "hash": c.v("hash"), "messages": s.v("n"),
                             "last_at": s.v("last"), "last_text": last.map(|l| l.v("text")).unwrap_or(Value::Null),
                             "packets": heard}));
    }
    // Channel messages stored before the channel list was read (or for a since-removed channel).
    for r in db::rows(
        &store.db,
        "SELECT channel_idx, COUNT(*) n, MAX(received_at) last FROM messages WHERE kind='channel' \
         AND channel_idx NOT IN (SELECT idx FROM channels) GROUP BY channel_idx",
        [],
    )? {
        channels.push(json!({"idx": r.v("channel_idx"), "name": format!("Channel {}", pyfmt::py_str(&r.v("channel_idx"))),
                             "hash": null, "messages": r.v("n"), "last_at": r.v("last"), "last_text": null,
                             "packets": null}));
    }
    let mut encrypted = Vec::new();
    for r in db::rows(
        &store.db,
        "SELECT channel_hash, COUNT(*) n, MAX(heard_at) last FROM packets \
         WHERE channel_hash IS NOT NULL GROUP BY channel_hash ORDER BY n DESC",
        [],
    )? {
        if !known.contains(&r.v("channel_hash")) {
            encrypted.push(json!({"hash": r.v("channel_hash"), "packets": r.v("n"), "last_at": r.v("last")}));
        }
    }
    // DM conversations: received (messages) and sent (outbox), one per 12-hex key prefix.
    let mut dms = Vec::new();
    for r in db::rows(
        &store.db,
        "SELECT prefix, SUM(n) n, MAX(last) last FROM (
               SELECT sender_prefix prefix, COUNT(*) n, MAX(received_at) last FROM messages
                   WHERE kind='dm' GROUP BY sender_prefix
               UNION ALL
               SELECT dest, COUNT(*), MAX(created_at) FROM outbox WHERE kind='dm' GROUP BY dest
           ) WHERE prefix IS NOT NULL GROUP BY prefix ORDER BY last DESC",
        [],
    )? {
        let prefix = r.s("prefix").map(|s| s.to_string()).unwrap_or_else(|| pyfmt::py_str(&r.v("prefix")));
        let last = db::row(
            &store.db,
            "SELECT text, at, mine FROM (
                   SELECT text, received_at at, 0 mine FROM messages WHERE kind='dm' AND sender_prefix=?
                   UNION ALL SELECT text, created_at, 1 FROM outbox WHERE kind='dm' AND dest=?
               ) ORDER BY at DESC LIMIT 1",
            params![db::to_sql(&r.v("prefix")), db::to_sql(&r.v("prefix"))],
        )?;
        let last_text = match last {
            Some(l) => json!(format!("{}{}", if l.truthy("mine") { "You: " } else { "" }, l.s("text").unwrap_or(""))),
            None => Value::Null,
        };
        dms.push(json!({"prefix": r.v("prefix"), "name": dm_name(store, &prefix)?, "messages": r.v("n"),
                        "last_at": r.v("last"), "last_text": last_text}));
    }
    Ok(json!({"channels": channels, "encrypted": encrypted, "dms": dms}))
}

/// MeshCore text payloads are small. 140 bytes is a conservative cap for DMs; channel messages
/// also carry "<our name>: " inside the same payload.
pub const MAX_TEXT_BYTES: i64 = 140;
pub const SEND_MIN_INTERVAL: f64 = 5.0;
pub const SEND_MAX_PER_HOUR: i64 = 30;

pub fn max_text_bytes(store: &Store, channel: bool) -> R<i64> {
    if !channel {
        return Ok(MAX_TEXT_BYTES);
    }
    let name = store.get_meta("self_name")?.unwrap_or_default();
    Ok(40.max(MAX_TEXT_BYTES.min(160 - name.len() as i64 - 2)))
}

pub enum Thread {
    Channel(i64),
    Dm(String),
}

pub fn chat_thread(store: &Store, which: &Thread, limit: i64) -> R<Value> {
    let (title, rows, dm) = match which {
        Thread::Channel(ch) => {
            let c = db::row(&store.db, "SELECT name FROM channels WHERE idx=?", [ch])?;
            let title = match c {
                Some(c) => pyfmt::py_str(&c.v("name")),
                None => format!("Channel {ch}"),
            };
            let rows = db::rows(
                &store.db,
                "SELECT * FROM (SELECT * FROM messages WHERE kind='channel' AND channel_idx=? \
                 ORDER BY received_at DESC LIMIT ?) ORDER BY received_at",
                params![ch, limit],
            )?;
            (title, rows, None)
        }
        Thread::Dm(dm) => {
            let title = dm_name(store, dm)?;
            let rows = db::rows(
                &store.db,
                "SELECT * FROM (SELECT * FROM messages WHERE kind='dm' AND sender_prefix=? \
                 ORDER BY received_at DESC LIMIT ?) ORDER BY received_at",
                params![dm, limit],
            )?;
            (title, rows, Some(dm.clone()))
        }
    };
    let mut out: Vec<Map<String, Value>> = Vec::new();
    let mut who = SenderLookup::new(store)?;
    let dm_node = match &dm {
        Some(d) => who.by_prefix(d)?,
        None => Value::Null,
    };
    for r in rows {
        let (sender, text, node) = if r.s("kind") == Some("channel") {
            let (sender, text) = split_channel_text(r.s("text").unwrap_or(""));
            let node = who.by_name(sender.as_deref())?;
            (sender.map(Value::String).unwrap_or(Value::Null), text, node)
        } else {
            (json!(title), r.s("text").unwrap_or("").to_string(), dm_node.clone())
        };
        let mut hops = r.v("hops");
        if let Some(h) = hops.as_i64() {
            if h >= 0 {
                hops = json!(h & 0x3F); // rows stored before 2026-11-27 kept the raw byte (e.g. 69 = 5 hops)
            }
        }
        let m = json!({"received_at": r.v("received_at"), "sender_ts": r.v("sender_ts"), "sender": sender,
                       "text": text, "snr": r.v("snr"), "hops": hops, "mine": false, "node": node});
        out.push(m.as_object().unwrap().clone());
    }
    // Messages sent from this page, with their delivery status.
    let sent = match which {
        Thread::Channel(ch) => db::rows(&store.db,
                                        "SELECT * FROM outbox WHERE kind='channel' AND channel_idx=? ORDER BY id DESC LIMIT ?",
                                        params![ch, limit])?,
        Thread::Dm(d) => db::rows(&store.db, "SELECT * FROM outbox WHERE kind='dm' AND dest=? ORDER BY id DESC LIMIT ?",
                                  params![d, limit])?,
    };
    let me = or_str(store.get_meta("self_name")?.as_deref(), "this node").to_string();
    for s in sent {
        let m = json!({"received_at": s.v("created_at"), "sender": me, "text": s.v("text"), "mine": true,
                       "id": s.v("id"), "status": s.v("status"), "error": s.v("error"), "rtt_ms": s.v("rtt_ms"),
                       "route": s.v("route"), "attempts": s.v("attempts")});
        out.push(m.as_object().unwrap().clone());
    }
    out.sort_by(|a, b| {
        let x = a.get("received_at").and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
        let y = b.get("received_at").and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
        x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
    });
    let limit = limit.max(0) as usize;
    if out.len() > limit {
        out.drain(..out.len() - limit);
    }
    // Still in flight: queued/sending, or a DM sent but not yet confirmed. The page polls faster then.
    let in_flight: &[&str] = if dm.is_none() { &["queued", "sending"] } else { &["queued", "sending", "sent"] };
    let pending = out.iter().any(|m| {
        m.get("mine").map(db::truthy).unwrap_or(false)
            && m.get("status").and_then(|s| s.as_str()).map(|s| in_flight.contains(&s)).unwrap_or(false)
    });
    let is_channel = dm.is_none();
    Ok(json!({"title": title, "kind": if is_channel { "channel" } else { "dm" }, "messages": out,
              "prefix": dm, "node": dm_node, "pending": pending, "max_bytes": max_text_bytes(store, is_channel)?}))
}

/// Python's `str.strip()` (also strips the ASCII separators \x1c-\x1f).
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn is_hex_n(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn is_key(s: &str) -> bool {
    is_hex_n(s, 64)
}
pub fn is_prefix(s: &str) -> bool {
    is_hex_n(s, 12)
}

/// A JSON int that is not a bool (Python `isinstance(x, int) and not isinstance(x, bool)`).
fn as_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64(),
        _ => None,
    }
}

/// Validate a send request and put it in the outbox.
pub fn queue_send(store: &Store, body: &Map<String, Value>, client: &str) -> R<Value> {
    let text = match body.get("text") {
        Some(Value::String(s)) if !py_strip(s).is_empty() => py_strip(s).to_string(),
        _ => return Err(send_error("Message is empty.", 400)),
    };
    if text.chars().any(|c| (c as u32) < 32 && c != '\n') {
        return Err(send_error("Message contains control characters.", 400));
    }
    let (kind, dest, channel) = if let Some(ch) = as_int(body.get("channel")) {
        if db::row(&store.db, "SELECT 1 FROM channels WHERE idx=?", [ch])?.is_none() {
            return Err(send_error("That channel is not configured on the radio.", 400));
        }
        ("channel", None, Some(ch))
    } else if let Some(Value::String(dm)) = body.get("dm").filter(|d| d.as_str().map(is_prefix).unwrap_or(false)) {
        ("dm", Some(dm.clone()), None)
    } else {
        return Err(send_error("Say where to send: channel (number) or dm (12 hex).", 400));
    };
    let limit = max_text_bytes(store, kind == "channel")?;
    if text.len() as i64 > limit {
        return Err(send_error(format!("Message is {} bytes; the limit is {}.", text.len(), limit), 400));
    }
    let t = now();
    let last = db::scalar(&store.db, "SELECT MAX(created_at) FROM outbox", [])?.as_f64();
    if let Some(l) = last.filter(|l| *l != 0.0) {
        if t - l < SEND_MIN_INTERVAL {
            return Err(send_error(format!("Slow down: one message every {} s (shared airtime).", SEND_MIN_INTERVAL as i64), 429));
        }
    }
    let hour = db::count(&store.db, "SELECT COUNT(*) FROM outbox WHERE created_at > ?", [t - 3600.0])?;
    if hour >= SEND_MAX_PER_HOUR {
        return Err(send_error(format!("Limit of {SEND_MAX_PER_HOUR} messages per hour reached."), 429));
    }
    let oid = store.queue_message(kind, &text, channel, dest.as_deref(), Some(client))?;
    Ok(json!({"id": oid, "status": "queued"}))
}

pub const ROUTE_JOB_MIN_INTERVAL: f64 = 10.0;
pub const ROUTE_JOB_MAX_PER_HOUR: i64 = 30;

/// Origin-first route to a node: fewest-hop advert reception, else the radio's stored route.
pub fn best_route(store: &Store, node: &Row) -> R<Option<String>> {
    let r = db::row(&store.db, "SELECT path FROM receptions WHERE pubkey = ? ORDER BY hops, snr DESC LIMIT 1",
                    [db::to_sql(&node.v("pubkey"))])?;
    if let Some(r) = r {
        return Ok(Some(r.s("path").unwrap_or("").to_string()));
    }
    Ok(node_contact_route(node))
}

/// What the route button does for this node: ('trace', {path}) for a repeater with a known
/// route, otherwise ('discover', {}).
pub fn plan_route_job(store: &Store, key: &str) -> R<(String, Value)> {
    let Some(node) = db::row(&store.db, "SELECT * FROM nodes WHERE pubkey = ?", [key])? else {
        return Err(send_error("Unknown node.", 404));
    };
    let route = best_route(store, &node)?;
    let Some(route) = route.filter(|_| node.s("node_type") == Some("repeater")) else {
        return Ok(("discover".into(), json!({})));
    };
    let hops = split_path(&route); // origin (the repeater) side first
    let size = if hops.is_empty() { 4 } else { hops[0].len() / 2 }; // direct: 4 bytes of its key
    if hops.iter().any(|h| h.len() != size * 2) {
        return Err(send_error("The known route mixes repeater-ID sizes; use Find route first.", 400));
    }
    let out: Vec<String> = hops.iter().rev().map(|s| s.to_string()).collect(); // from us outward
    let target = head(key, size * 2);
    // One way only: go out, through the target, and back, so the result returns to us.
    let mut path = out.clone();
    path.push(target);
    path.extend(out.iter().rev().cloned());
    Ok(("trace".into(), json!({"path": path, "route": route})))
}

pub fn queue_route_job(store: &Store, key: &str, client: &str) -> R<Value> {
    let t = now();
    let last = db::scalar(&store.db, "SELECT MAX(created_at) FROM radio_jobs WHERE kind IN ('trace', 'discover')", [])?.as_f64();
    if let Some(l) = last.filter(|l| *l != 0.0) {
        if t - l < ROUTE_JOB_MIN_INTERVAL {
            return Err(send_error(format!("One route check every {} s (shared airtime).", ROUTE_JOB_MIN_INTERVAL as i64), 429));
        }
    }
    let hour = db::count(&store.db, "SELECT COUNT(*) FROM radio_jobs WHERE kind IN ('trace', 'discover') AND created_at > ?",
                         [t - 3600.0])?;
    if hour >= ROUTE_JOB_MAX_PER_HOUR {
        return Err(send_error(format!("Limit of {ROUTE_JOB_MAX_PER_HOUR} route checks per hour reached."), 429));
    }
    let (kind, args) = plan_route_job(store, key)?;
    let jid = store.queue_job(&kind, Some(client), Some(key), Some(&args))?;
    Ok(json!({"id": jid, "kind": kind}))
}

pub const ADVERT_MIN_INTERVAL: f64 = 30.0;
pub const FLOOD_ADVERT_MIN_INTERVAL: f64 = 300.0;

pub fn queue_advert(store: &Store, flood: bool, client: &str) -> R<Value> {
    queue_advert_at(store, flood, client, now())
}

pub fn queue_advert_at(store: &Store, flood: bool, client: &str, t: f64) -> R<Value> {
    let last = db::scalar(&store.db, "SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'advert'", [])?.as_f64();
    if let Some(l) = last.filter(|l| *l != 0.0) {
        if t - l < ADVERT_MIN_INTERVAL {
            return Err(send_error(format!("One advert every {} s.", ADVERT_MIN_INTERVAL as i64), 429));
        }
    }
    if flood {
        let last = db::scalar(&store.db,
                              "SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'advert' AND args LIKE '%\"flood\": true%'",
                              [])?.as_f64();
        if let Some(l) = last.filter(|l| *l != 0.0) {
            if t - l < FLOOD_ADVERT_MIN_INTERVAL {
                let wait = (FLOOD_ADVERT_MIN_INTERVAL - (t - l)) as i64 + 1;
                return Err(send_error(
                    format!("A flood advert goes to every repeater; one every {} minutes (try again in {} s).",
                            FLOOD_ADVERT_MIN_INTERVAL as i64 / 60, wait),
                    429,
                ));
            }
        }
    }
    let jid = store.queue_job("advert", Some(client), None, Some(&json!({"flood": flood})))?;
    Ok(json!({"id": jid, "kind": "advert", "flood": flood}))
}

pub const TELEMETRY_RANGES: [(&str, Option<i64>); 6] =
    [("1h", Some(3600)), ("24h", Some(86400)), ("1w", Some(7 * 86400)), ("2w", Some(14 * 86400)), ("1m", Some(30 * 86400)), ("all", None)];
pub const TELEMETRY_MAX_POINTS: f64 = 300.0;
pub const TELEMETRY_READ_MIN_INTERVAL: f64 = 30.0;
pub const TELEMETRY_LIST: i64 = 30;

pub fn range_span(rng: &str) -> Option<Option<i64>> {
    TELEMETRY_RANGES.iter().find(|(k, _)| *k == rng).map(|(_, v)| *v)
}

/// A node's sensor history (default: this radio), one series per (channel, metric).
pub fn telemetry_data(store: &Store, rng: &str, now_: Option<f64>, node: Option<&str>) -> R<Value> {
    let now_ = now_.unwrap_or_else(now);
    let self_node = head(&store.get_meta("self_pubkey")?.unwrap_or_default(), 12);
    let node: String = match node {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => self_node.clone(),
    };
    let is_self = node == self_node;
    let span = range_span(rng).ok_or_else(|| internal(format!("KeyError: '{rng}'")))?;
    let first = db::row(&store.db, "SELECT MIN(at), MAX(at) FROM telemetry WHERE node = ?", [&node])?.unwrap_or_default();
    let first_at = first.v("MIN(at)");
    let last_at = first.v("MAX(at)");
    let start: Value = match span {
        Some(s) => jf(now_ - s as f64),
        None => {
            if db::truthy(&first_at) {
                first_at.clone()
            } else {
                jf(now_)
            }
        }
    };
    let start_f = start.as_f64().unwrap_or(now_);
    let bucket = 1.0f64.max((now_ - start_f) / TELEMETRY_MAX_POINTS);
    let mut series: indexmap::IndexMap<(i64, String), Map<String, Value>> = indexmap::IndexMap::new();
    for r in db::rows(
        &store.db,
        "SELECT channel, metric, unit, CAST(at / ? AS INTEGER) b, AVG(at) t, AVG(value) v, COUNT(*) n \
         FROM telemetry WHERE node = ? AND at >= ? GROUP BY channel, metric, b ORDER BY t",
        params![bucket, node, db::to_sql(&start)],
    )? {
        let k = (r.i("channel").unwrap_or(0), r.s("metric").unwrap_or("").to_string());
        let s = series.entry(k).or_insert_with(|| {
            json!({"channel": r.v("channel"), "metric": r.v("metric"), "unit": r.v("unit"), "points": []})
                .as_object()
                .unwrap()
                .clone()
        });
        let p = json!([jf(round_to(r.f("t").unwrap_or(0.0), 1)), jf(round_to(r.f("v").unwrap_or(0.0), 3))]);
        s.get_mut("points").unwrap().as_array_mut().unwrap().push(p);
    }
    let mut latest: HashMap<(i64, String), Value> = HashMap::new();
    for r in db::rows(
        &store.db,
        "SELECT channel, metric, unit, at, value FROM telemetry t WHERE node = ? AND at = \
         (SELECT MAX(at) FROM telemetry WHERE node = t.node AND channel = t.channel AND metric = t.metric)",
        [&node],
    )? {
        latest.insert((r.i("channel").unwrap_or(0), r.s("metric").unwrap_or("").to_string()),
                      json!({"at": r.v("at"), "value": r.v("value")}));
    }
    for (k, s) in series.iter_mut() {
        s.insert("latest".into(), latest.get(k).cloned().unwrap_or(Value::Null));
    }
    // Newest readings, one entry per poll (all values stored at the same moment).
    let times: Vec<Value> = db::rows(&store.db, "SELECT DISTINCT at FROM telemetry WHERE node = ? ORDER BY at DESC LIMIT ?",
                                     params![node, TELEMETRY_LIST])?
        .into_iter()
        .map(|r| r.v("at"))
        .collect();
    let mut readings: Vec<Map<String, Value>> = Vec::new();
    if !times.is_empty() {
        let sql = format!(
            "SELECT at, channel, metric, unit, value FROM telemetry WHERE node = ? AND at IN ({}) ORDER BY at DESC, channel, metric",
            vec!["?"; times.len()].join(",")
        );
        let mut ps: Vec<rusqlite::types::Value> = vec![rusqlite::types::Value::Text(node.clone())];
        ps.extend(times.iter().map(db::to_sql));
        for r in db::rows(&store.db, &sql, rusqlite::params_from_iter(ps))? {
            if readings.last().map(|x| x.get("at") != Some(&r.v("at"))).unwrap_or(true) {
                readings.push(json!({"at": r.v("at"), "values": []}).as_object().unwrap().clone());
            }
            readings.last_mut().unwrap().get_mut("values").unwrap().as_array_mut().unwrap().push(
                json!({"channel": r.v("channel"), "metric": r.v("metric"), "unit": r.v("unit"), "value": r.v("value")}),
            );
        }
    }
    let me = if node.is_empty() { None } else {
        db::row(&store.db, "SELECT name FROM nodes WHERE pubkey LIKE ?", [format!("{node}%")])?
    };
    let full = if node.is_empty() { None } else {
        db::row(&store.db, "SELECT pubkey FROM nodes WHERE pubkey LIKE ?", [format!("{node}%")])?
    };
    let full_key = full.as_ref().and_then(|f| f.s("pubkey")).map(|s| s.to_string());
    let w = match &full_key {
        Some(k) => db::row(&store.db, "SELECT * FROM telemetry_watch WHERE node = ?", [k])?,
        None => None,
    };
    let job = if is_self {
        match db::row(&store.db, "SELECT * FROM radio_jobs WHERE kind = 'telemetry' ORDER BY id DESC LIMIT 1", [])? {
            Some(row) => advert_job_view(&row)?,
            None => Value::Null,
        }
    } else {
        remote_job_view(db::row(
            &store.db,
            "SELECT * FROM radio_jobs WHERE kind = 'telemetry_remote' AND target = ? ORDER BY id DESC LIMIT 1",
            [full_key.clone().unwrap_or_default()],
        )?.as_ref())?
    };
    let self_name = if is_self { store.get_meta("self_name")? } else { None };
    let name = match me.as_ref().and_then(|m| m.s("name")).filter(|s| !s.is_empty()) {
        Some(n) => n.to_string(),
        None => or_str(self_name.as_deref(), &node).to_string(),
    };
    let interval = if is_self {
        jf(TELEMETRY_INTERVAL)
    } else {
        match &w {
            Some(w) => w.v("interval_s"),
            None => json!(WATCH_INTERVAL),
        }
    };
    let mut ser: Vec<Map<String, Value>> = series.into_iter().map(|(_, v)| v).collect();
    ser.sort_by(|a, b| {
        let ka = (a.get("channel").and_then(|v| v.as_i64()).unwrap_or(0), a.get("metric").and_then(|v| v.as_str()).unwrap_or(""));
        let kb = (b.get("channel").and_then(|v| v.as_i64()).unwrap_or(0), b.get("metric").and_then(|v| v.as_str()).unwrap_or(""));
        ka.cmp(&kb)
    });
    Ok(json!({
        "node": {"node": node, "key": full_key, "self": is_self, "name": name, "watched": w.is_some()},
        "profiles": telemetry_profiles(store)?,
        "range": rng, "from": start, "to": jf(now_), "bucket_s": jf(bucket),
        "interval_s": interval,
        "first_at": first_at, "last_at": last_at,
        "series": ser,
        "readings": readings,
        "job": job,
    }))
}

pub fn queue_telemetry_read(store: &Store, client: &str) -> R<Value> {
    let last = db::scalar(&store.db, "SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'telemetry'", [])?.as_f64();
    if let Some(l) = last.filter(|l| *l != 0.0) {
        if now() - l < TELEMETRY_READ_MIN_INTERVAL {
            return Err(send_error(format!("One reading every {} s.", TELEMETRY_READ_MIN_INTERVAL as i64), 429));
        }
    }
    Ok(json!({"id": store.queue_job("telemetry", Some(client), None, None)?, "kind": "telemetry"}))
}

fn base_job_view(job: &Row) -> Map<String, Value> {
    let mut out = Map::new();
    for k in ["id", "kind", "status", "created_at", "done_at", "error"] {
        out.insert(k.into(), job.v(k));
    }
    out
}

pub fn advert_job_view(job: &Row) -> R<Value> {
    let mut out = base_job_view(job);
    let args = json_obj(job.s("args"))?;
    out.insert("flood".into(), json!(args.get("flood").map(db::truthy).unwrap_or(false))); // adverts only
    Ok(Value::Object(out))
}

fn get_idx(list: &[Value], i: i64) -> R<&Value> {
    let n = list.len() as i64;
    let j = if i < 0 { i + n } else { i };
    if j < 0 || j >= n {
        return Err(internal("list index out of range"));
    }
    Ok(&list[j as usize])
}

/// A trace/discovery job with hop names filled in, for the route card.
pub fn route_job_view(store: &Store, job: Option<&Row>) -> R<Value> {
    let Some(job) = job else { return Ok(Value::Null) };
    let res = Resolver::new(store)?;
    let mut out = base_job_view(job);
    let result = json_obj(job.s("result"))?;
    out.insert("stage".into(), result.get("stage").cloned().unwrap_or(Value::Null));
    out.insert("late_s".into(), result.get("late_s").cloned().unwrap_or(Value::Null)); // answered after the wait had timed out
    let status = job.s("status");
    let kind = job.s("kind");
    if status == Some("done") && kind == Some("trace") {
        let node = db::row(&store.db, "SELECT name FROM nodes WHERE pubkey = ?", [db::to_sql(&job.v("target"))])?;
        let args = json_obj(job.s("args"))?;
        let rpath: Vec<Value> = result.get("path").and_then(|v| v.as_array()).cloned().ok_or_else(|| internal("KeyError: 'path'"))?;
        let apath: Vec<Value> = match args.get("path") {
            Some(Value::Array(a)) if !a.is_empty() => a.clone(),
            _ => vec![json!("")],
        };
        let target_hex = get_idx(&apath, (rpath.len() / 2) as i64)?.clone();
        let mut names = vec!["you".to_string()];
        for h in &rpath {
            let hs = h.as_str().unwrap_or("");
            let nm = match (&node, h == &target_hex) {
                (Some(n), true) => pyfmt::py_str(&n.v("name")),
                _ => res.name(hs),
            };
            names.push(nm);
        }
        names.push("you".into());
        let mut snrs: Vec<Value> = result.get("snrs").and_then(|v| v.as_array()).cloned().ok_or_else(|| internal("KeyError: 'snrs'"))?;
        snrs.push(result.get("final_snr").cloned().ok_or_else(|| internal("KeyError: 'final_snr'"))?);
        let mut legs = Vec::new();
        for (i, s) in snrs.iter().enumerate() {
            let from = names.get(i).ok_or_else(|| internal("list index out of range"))?;
            let to = names.get(i + 1).ok_or_else(|| internal("list index out of range"))?;
            legs.push(json!({"from": from, "to": to, "snr": s}));
        }
        out.insert("legs".into(), Value::Array(legs));
    } else if status == Some("done") && kind == Some("discover") {
        for k in ["out_path", "in_path"] {
            let v = match result.get(k) {
                None | Some(Value::Null) => Value::Null,
                Some(p) => {
                    let s = p.as_str().unwrap_or("");
                    json!(split_path(s).iter().map(|h| res.name(h)).collect::<Vec<_>>())
                }
            };
            out.insert(k.into(), v);
        }
    }
    Ok(Value::Object(out))
}

pub fn remote_job_view(job: Option<&Row>) -> R<Value> {
    let Some(job) = job else { return Ok(Value::Null) };
    let mut out = base_job_view(job);
    out.insert("scheduled".into(), json!(job.s("client") == Some("scheduled")));
    let result = json_obj(job.s("result"))?;
    out.insert("stage".into(), result.get("stage").cloned().unwrap_or(Value::Null));
    out.insert("late_s".into(), result.get("late_s").cloned().unwrap_or(Value::Null));
    out.insert("readings".into(), result.get("readings").cloned().unwrap_or(Value::Null));
    Ok(Value::Object(out))
}

/// Telemetry state for one node's card: last request and answer, and whether it is logged.
pub fn node_telemetry(store: &Store, node: &Row) -> R<Value> {
    let key = node.s("pubkey").unwrap_or("").to_string();
    let job = db::row(&store.db, "SELECT * FROM radio_jobs WHERE kind = 'telemetry_remote' AND target = ? ORDER BY id DESC LIMIT 1",
                      [&key])?;
    let w = db::row(&store.db, "SELECT * FROM telemetry_watch WHERE node = ?", [&key])?;
    let logged = db::scalar(&store.db, "SELECT COUNT(DISTINCT at) FROM telemetry WHERE node = ?", [head(&key, 12)])?;
    Ok(json!({"job": remote_job_view(job.as_ref())?, "watched": w.is_some(),
              "interval_s": w.as_ref().map(|w| w.v("interval_s")).unwrap_or(Value::Null),
              "in_contacts": node.truthy("from_contacts"), "logged_readings": logged}))
}

pub const REMOTE_TELEMETRY_MIN_INTERVAL: f64 = 10.0;
pub const REMOTE_TELEMETRY_MAX_PER_HOUR: i64 = 30;
pub const WATCH_INTERVAL: i64 = 3600;

pub fn queue_remote_telemetry(store: &Store, key: &str, client: &str) -> R<Value> {
    if db::row(&store.db, "SELECT 1 FROM nodes WHERE pubkey = ?", [key])?.is_none() {
        return Err(send_error("Unknown node.", 404));
    }
    let t = now();
    let last = db::scalar(&store.db,
                          "SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'telemetry_remote' AND client != 'scheduled'",
                          [])?.as_f64();
    if let Some(l) = last.filter(|l| *l != 0.0) {
        if t - l < REMOTE_TELEMETRY_MIN_INTERVAL {
            return Err(send_error(
                format!("One telemetry request every {} s (shared airtime).", REMOTE_TELEMETRY_MIN_INTERVAL as i64), 429));
        }
    }
    let hour = db::count(&store.db,
                         "SELECT COUNT(*) FROM radio_jobs WHERE kind = 'telemetry_remote' AND created_at > ? AND client != 'scheduled'",
                         [t - 3600.0])?;
    if hour >= REMOTE_TELEMETRY_MAX_PER_HOUR {
        return Err(send_error(format!("Limit of {REMOTE_TELEMETRY_MAX_PER_HOUR} telemetry requests per hour reached."), 429));
    }
    Ok(json!({"id": store.queue_job("telemetry_remote", Some(client), Some(key), None)?, "kind": "telemetry_remote"}))
}

/// Start or stop logging a node. Starting also keeps the answer just requested (if any, and
/// less than an hour old), so the log begins with what was on screen. Stopping keeps history.
pub fn set_watch(store: &Store, key: &str, on: bool, client: &str) -> R<Value> {
    let Some(node) = db::row(&store.db, "SELECT * FROM nodes WHERE pubkey = ?", [key])? else {
        return Err(send_error("Unknown node.", 404));
    };
    let t = now();
    let tx = store.db.unchecked_transaction()?;
    if !on {
        tx.execute("DELETE FROM telemetry_watch WHERE node = ?", [key])?;
    } else {
        let job = db::row(&tx,
                          "SELECT * FROM radio_jobs WHERE kind = 'telemetry_remote' AND target = ? AND status = 'done' \
                           ORDER BY id DESC LIMIT 1", [key])?;
        let done_at = job.as_ref().map(|j| j.v("done_at")).unwrap_or(Value::Null);
        let fresh = job.is_some() && db::truthy(&done_at) && t - done_at.as_f64().unwrap_or(0.0) < 3600.0;
        tx.execute(
            "INSERT OR IGNORE INTO telemetry_watch(node, added_at, client, interval_s, last_request_at) VALUES (?, ?, ?, ?, ?)",
            params![key, t, client, WATCH_INTERVAL, if fresh { db::to_sql(&done_at) } else { rusqlite::types::Value::Null }],
        )?;
        let readings: Vec<Value> = if fresh {
            let r = json_obj(job.as_ref().unwrap().s("result"))?;
            match r.get("readings") {
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        if !readings.is_empty()
            && db::row(&tx, "SELECT 1 FROM telemetry WHERE node = ? AND at = ?", params![head(key, 12), db::to_sql(&done_at)])?.is_none()
        {
            for r in &readings {
                let g = |k: &str| r.get(k).map(db::to_sql).unwrap_or(rusqlite::types::Value::Null);
                tx.execute("INSERT INTO telemetry(at, node, channel, metric, unit, value) VALUES (?, ?, ?, ?, ?, ?)",
                           params![db::to_sql(&done_at), head(key, 12), g("channel"), g("metric"), g("unit"), g("value")])?;
            }
        }
    }
    tx.commit()?;
    node_telemetry(store, &node)
}

/// Whose telemetry can be shown: this radio, then logged nodes, then nodes with history only.
pub fn telemetry_profiles(store: &Store) -> R<Vec<Value>> {
    let self_key = store.get_meta("self_pubkey")?.unwrap_or_default();
    let mut out = vec![json!({"node": head(&self_key, 12), "key": self_key,
                              "name": or_str(store.get_meta("self_name")?.as_deref(), "This radio"),
                              "self": true, "watched": false})];
    let mut seen = vec![head(&self_key, 12)];
    for r in db::rows(
        &store.db,
        "SELECT n.pubkey, n.name, n.node_type, w.node IS NOT NULL watched
           FROM nodes n LEFT JOIN telemetry_watch w ON w.node = n.pubkey
           WHERE w.node IS NOT NULL OR substr(n.pubkey, 1, 12) IN (SELECT DISTINCT node FROM telemetry)
           ORDER BY watched DESC, n.name COLLATE NOCASE",
        [],
    )? {
        let k = r.s("pubkey").unwrap_or("").to_string();
        let p = head(&k, 12);
        if seen.contains(&p) {
            continue;
        }
        seen.push(p.clone());
        out.push(json!({"node": p, "key": k, "name": or_str(r.s("name"), &head(&k, 12)), "type": r.v("node_type"),
                        "self": false, "watched": r.truthy("watched")}));
    }
    Ok(out)
}

pub fn latest_route_job(store: &Store, key: &str) -> R<Option<Row>> {
    Ok(db::row(&store.db, "SELECT * FROM radio_jobs WHERE kind IN ('trace', 'discover') AND target = ? ORDER BY id DESC LIMIT 1",
               [key])?)
}

/// What the Settings tab shows (login required).
pub fn settings_data(store: &Store) -> R<Value> {
    let q = |sql: &str| -> R<Value> { Ok(db::scalar(&store.db, sql, [])?) };
    let job = db::row(&store.db, "SELECT * FROM radio_jobs WHERE kind = 'import_contacts' ORDER BY id DESC LIMIT 1", [])?;
    let last = match job {
        Some(j) => {
            let mut m = Map::new();
            for k in ["id", "status", "created_at", "started_at", "done_at", "error"] {
                m.insert(k.into(), j.v(k));
            }
            let res = match j.s("result").filter(|s| !s.is_empty()) {
                Some(s) => serde_json::from_str(s).map_err(|e| internal(e.to_string()))?,
                None => Value::Null,
            };
            m.insert("result".into(), res);
            Value::Object(m)
        }
        None => Value::Null,
    };
    Ok(json!({
        "radio": {"name": store.get_meta("self_name")?, "pubkey": store.get_meta("self_pubkey")?,
                  "settings": store.get_meta("radio")?},
        "nodes": {
            "total": q("SELECT COUNT(*) FROM nodes")?,
            "heard_live": q("SELECT COUNT(*) FROM nodes WHERE receptions > 0")?,
            "from_contacts": q("SELECT COUNT(*) FROM nodes WHERE from_contacts = 1")?,
            "contacts_only": q("SELECT COUNT(*) FROM nodes WHERE from_contacts = 1 AND receptions = 0")?,
        },
        "last_import": last,
    }))
}

pub fn messages(store: &Store, limit: i64) -> R<Value> {
    let rows = db::rows(&store.db, "SELECT * FROM messages ORDER BY received_at DESC LIMIT ?", [limit])?;
    let mut out = Vec::new();
    for r in rows {
        let mut sender = Value::Null;
        if let Some(p) = r.s("sender_prefix").filter(|p| !p.is_empty()) {
            let m = db::row(&store.db, "SELECT name FROM nodes WHERE pubkey LIKE ?", [format!("{p}%")])?;
            sender = match m {
                Some(m) => m.v("name"),
                None => json!(p),
            };
        }
        let mut o = r.clone();
        o.insert("sender".into(), sender);
        out.push(Value::Object(o));
    }
    Ok(Value::Array(out))
}
