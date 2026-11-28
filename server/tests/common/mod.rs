//! Helpers shared by the tests (ports of the Python test helpers).
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use meshcore_mapper::listener::{Handler, NowFn, SendFn};
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::Store;
use serde_json::Value;

pub const NOW: f64 = 1_800_000_000.0;
pub const ZP69: &str = "930d693c1a35";

pub fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

pub fn store_at(dir: &Path) -> Store {
    Store::open(dir.join("t.db")).unwrap()
}

pub fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

pub struct Adv<'a> {
    pub pubkey: Vec<u8>,
    pub ts: u32,
    pub node_type: u8,
    pub latlon: Option<(f64, f64)>,
    pub name: &'a str,
    pub path: Vec<Vec<u8>>,
    pub route: u8,
}

impl Default for Adv<'_> {
    fn default() -> Self {
        Adv {
            pubkey: (0u8..32).collect(),
            ts: 1_764_150_000,
            node_type: 2,
            latlon: Some((41.7658, -72.6734)),
            name: "Test Rptr",
            path: vec![vec![0xaa], vec![0xbb]],
            route: 1,
        }
    }
}

fn pyround(x: f64) -> i32 {
    x.round_ties_even() as i32
}

pub fn make_advert(a: Adv) -> Vec<u8> {
    let flags = a.node_type | 0x80 | if a.latlon.is_some() { 0x10 } else { 0 };
    let mut app = vec![flags];
    if let Some((lat, lon)) = a.latlon {
        app.extend_from_slice(&pyround(lat * 1e6).to_le_bytes());
        app.extend_from_slice(&pyround(lon * 1e6).to_le_bytes());
    }
    app.extend_from_slice(a.name.as_bytes());
    let mut payload = a.pubkey.clone();
    payload.extend_from_slice(&a.ts.to_le_bytes());
    payload.extend_from_slice(&[0u8; 64]);
    payload.extend_from_slice(&app);
    let header = a.route | (0x04 << 2);
    let mut out = vec![header, a.path.len() as u8];
    for h in &a.path {
        out.extend_from_slice(h);
    }
    out.extend_from_slice(&payload);
    out
}

pub fn rx_frame(raw: &[u8]) -> Vec<u8> {
    rx_frame_snr(raw, 10.0, -80)
}

pub fn rx_frame_snr(raw: &[u8], snr: f64, rssi: i32) -> Vec<u8> {
    let mut f = vec![P::PUSH_RX_LOG, ((snr * 4.0) as i32 & 0xFF) as u8, (rssi & 0xFF) as u8];
    f.extend_from_slice(raw);
    f
}

pub type Sent = Rc<RefCell<Vec<Vec<u8>>>>;

pub fn sender() -> (Sent, SendFn) {
    let sent: Sent = Rc::new(RefCell::new(Vec::new()));
    let s2 = sent.clone();
    (sent, Box::new(move |f: &[u8]| s2.borrow_mut().push(f.to_vec())))
}

pub fn null_sender() -> SendFn {
    Box::new(|_f: &[u8]| {})
}

pub type Clock = Rc<Cell<f64>>;

pub fn clock(t: f64) -> (Clock, NowFn) {
    let c = Rc::new(Cell::new(t));
    let c2 = c.clone();
    (c, Box::new(move || c2.get()))
}

pub fn adv(h: &mut Handler, a: Adv) {
    h.handle(&rx_frame(&make_advert(a)), None).unwrap();
}

pub fn last(sent: &Sent) -> Vec<u8> {
    sent.borrow().last().cloned().unwrap()
}

pub fn scalar(store: &Store, sql: &str) -> Value {
    meshcore_mapper::db::scalar(&store.db, sql, []).unwrap()
}

pub fn s(store: &Store, sql: &str) -> String {
    meshcore_mapper::pyfmt::py_str(&scalar(store, sql))
}

// ------------------------------------------------------------------ HTTP

/// Start the web server on a free port in a background thread; returns its base URL.
pub fn server(db: PathBuf, web: Option<PathBuf>, tiles: Option<PathBuf>) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(l.local_addr().unwrap()).unwrap();
            meshcore_mapper::web::server::serve_on(l, db, web, tiles).await.unwrap();
        });
    });
    let addr = rx.recv().unwrap();
    format!("http://{addr}")
}

pub struct Resp {
    pub status: u16,
    pub json: Value,
    pub cookie: Option<String>,
    pub text: String,
    pub headers: Vec<(String, String)>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

fn to_resp(r: ureq::Response) -> Resp {
    let status = r.status();
    let cookie = r.header("Set-Cookie").map(|s| s.to_string());
    let headers = r.headers_names().iter().map(|n| (n.clone(), r.header(n).unwrap_or("").to_string())).collect();
    let text = r.into_string().unwrap_or_default();
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    Resp { status, json, cookie, text, headers }
}

/// Like the Python tests' `call()`: JSON POST when `body` is given, else GET.
pub fn call(base: &str, path: &str, body: Option<Value>, cookie: Option<&str>, headers: Option<Vec<(&str, &str)>>,
            origin: Option<&str>) -> Resp {
    let mut h: Vec<(String, String)> = match headers {
        Some(v) => v.into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
        None => vec![("Content-Type".into(), "application/json".into()), ("X-Requested-With".into(), "meshcore-mapper".into())],
    };
    if let Some(c) = cookie {
        h.push(("Cookie".into(), c.to_string()));
    }
    if let Some(o) = origin {
        h.push(("Origin".into(), o.to_string()));
    }
    let url = format!("{base}{path}");
    let mut req = if body.is_some() { ureq::post(&url) } else { ureq::get(&url) };
    for (k, v) in &h {
        req = req.set(k, v);
    }
    let r = match body {
        Some(b) => req.send_string(&serde_json::to_string(&b).unwrap()),
        None => req.call(),
    };
    match r {
        Ok(r) => to_resp(r),
        Err(ureq::Error::Status(_, r)) => to_resp(r),
        Err(e) => panic!("request failed: {e}"),
    }
}

pub fn get(base: &str, path: &str) -> Resp {
    call(base, path, None, None, None, None)
}

pub fn post(base: &str, path: &str, body: Value, cookie: Option<&str>) -> Resp {
    call(base, path, Some(body), cookie, None, None)
}

/// Log in with the default password and change it; returns the session cookie ("mm_session=...").
pub fn login_changed(base: &str) -> String {
    let r = post(base, "/api/login", serde_json::json!({"password": meshcore_mapper::auth::DEFAULT_PASSWORD}), None);
    let c = r.cookie.unwrap().split(';').next().unwrap().to_string();
    post(base, "/api/password",
         serde_json::json!({"current": meshcore_mapper::auth::DEFAULT_PASSWORD, "new": "a much better one"}), Some(&c));
    c
}

// ------------------------------------------------------------------ contacts (test_contacts.py)
pub struct CF<'a> {
    pub pubkey: Vec<u8>,
    pub ntype: u8,
    pub name: &'a str,
    pub path: Option<Vec<Vec<u8>>>,
    pub last_advert: i64,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub code: u8,
}

impl Default for CF<'_> {
    fn default() -> Self {
        CF {
            pubkey: vec![0x42; 32],
            ntype: 2,
            name: "Hill Rptr",
            path: Some(vec![vec![0x9b, 0x26], vec![0x88, 0x67]]),
            last_advert: NOW as i64 - 600,
            lat: Some(41.9),
            lon: Some(-72.5),
            code: P::RESP_CONTACT,
        }
    }
}

pub fn contact_frame(c: CF) -> Vec<u8> {
    let (opl, raw) = match &c.path {
        None => (0xFFu8, vec![]),
        Some(p) => {
            let size = if p.is_empty() { 1 } else { p[0].len() };
            ((((size - 1) << 6) | p.len()) as u8, p.concat())
        }
    };
    let mut f = vec![c.code];
    f.extend(&c.pubkey);
    f.extend([c.ntype, 0, opl]);
    let mut r = raw;
    r.resize(64, 0);
    f.extend(r);
    let mut n = c.name.as_bytes().to_vec();
    n.resize(32, 0);
    f.extend(n);
    let enc = |x: Option<f64>| x.filter(|v| *v != 0.0).map(|v| (v * 1e6).round_ties_even() as i32).unwrap_or(0);
    f.extend((c.last_advert as u32).to_le_bytes());
    f.extend(enc(c.lat).to_le_bytes());
    f.extend(enc(c.lon).to_le_bytes());
    f.extend(((c.last_advert + 5) as u32).to_le_bytes());
    assert_eq!(f.len(), 148);
    f
}

