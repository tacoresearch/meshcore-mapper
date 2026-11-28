//! Port of tests/test_send.py
mod common;
use common::*;

use meshcore_mapper::auth::{self, AuthFail, LoginThrottle};
use meshcore_mapper::db::{self, RowExt};
use meshcore_mapper::listener::{Handler, MAX_DM_ATTEMPTS};
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::{sv_text, Store};
use meshcore_mapper::web::api;
use serde_json::{json, Map, Value};

fn store_with_channel(dir: &std::path::Path) -> Store {
    let store = store_at(dir);
    store.set_meta("self_name", "ZingerC3").unwrap();
    store.set_channel(0, Some("Public"), Some("11"), true).unwrap();
    store
}

fn api_err(r: Result<impl std::fmt::Debug, AuthFail>) -> auth::ApiError {
    match r {
        Err(AuthFail::Api(e)) => e,
        other => panic!("expected an API error, got {other:?}"),
    }
}

fn body(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

// ------------------------------------------------------------------ auth

#[test]
fn test_password_hash_roundtrip() {
    let h = auth::hash_password("correct horse battery");
    assert!(h.starts_with("scrypt$") && !h.contains("correct"));
    assert!(auth::check_password("correct horse battery", &h));
    assert!(!auth::check_password("wrong", &h));
    assert!(!auth::check_password("x", "garbage"));
}

#[test]
fn test_python_hash_verifies() {
    // Made with Python's hashlib.scrypt (the parameters and format of auth.hash_password),
    // with a fixed salt.
    let py = "scrypt$16384$8$1$000102030405060708090a0b0c0d0e0f$\
              e96ec6ba8c63a23698220f37c7fc042925d430c7feadec9ceb04af03cabb9f2f";
    assert!(auth::check_password("correct horse battery", py));
    assert!(!auth::check_password("correct horse batter", py));
}

#[test]
fn test_default_login_forces_change() {
    let d = tmp();
    let store = store_at(d.path());
    let th = LoginThrottle::new();
    assert!(auth::login(&store, "nope", "1.1.1.1", &th).is_err());
    let (token, must) = auth::login(&store, auth::DEFAULT_PASSWORD, "1.1.1.1", &th).unwrap();
    assert!(must && auth::session(&store, Some(&token)).unwrap().unwrap().must_change);
    for (bad, msg) in [("short", "at least"), (auth::DEFAULT_PASSWORD, "other than the default")] {
        let e = api_err(auth::change_password(&store, Some(&token), auth::DEFAULT_PASSWORD, bad));
        assert!(e.message.contains(msg), "{}", e.message);
    }
    let e = api_err(auth::change_password(&store, Some(&token), "guess", "a much better one"));
    assert!(e.message.contains("Current password is wrong"));
    auth::change_password(&store, Some(&token), auth::DEFAULT_PASSWORD, "a much better one").unwrap();
    assert!(!auth::session(&store, Some(&token)).unwrap().unwrap().must_change);
    // default no longer works; new one does, without forced change
    assert!(auth::login(&store, auth::DEFAULT_PASSWORD, "1.1.1.1", &th).is_err());
    let (t2, must2) = auth::login(&store, "a much better one", "1.1.1.1", &th).unwrap();
    assert!(!must2);
    // tokens are not stored in clear
    assert!(db::row(&store.db, "SELECT 1 FROM sessions WHERE token_hash = ?", [&t2]).unwrap().is_none());
}

#[test]
fn test_password_change_ends_other_sessions() {
    let d = tmp();
    let store = store_at(d.path());
    let th = LoginThrottle::new();
    let (a, _) = auth::login(&store, auth::DEFAULT_PASSWORD, "1.1.1.1", &th).unwrap();
    let (b, _) = auth::login(&store, auth::DEFAULT_PASSWORD, "2.2.2.2", &th).unwrap();
    auth::change_password(&store, Some(&a), auth::DEFAULT_PASSWORD, "a much better one").unwrap();
    assert!(auth::session(&store, Some(&a)).unwrap().is_some());
    assert!(auth::session(&store, Some(&b)).unwrap().is_none());
}

#[test]
fn test_throttle_locks_out_after_failures() {
    let d = tmp();
    let store = store_at(d.path());
    let th = LoginThrottle::new();
    for _ in 0..auth::MAX_FAILURES {
        assert!(auth::login(&store, "bad", "9.9.9.9", &th).is_err());
    }
    let e = api_err(auth::login(&store, auth::DEFAULT_PASSWORD, "9.9.9.9", &th)); // even the right one
    assert_eq!(e.status, 429);
    auth::login(&store, auth::DEFAULT_PASSWORD, "8.8.8.8", &th).unwrap(); // other clients unaffected
}

#[test]
fn test_reset_password() {
    let d = tmp();
    let store = store_at(d.path());
    let th = LoginThrottle::new();
    let (t, _) = auth::login(&store, auth::DEFAULT_PASSWORD, "1.1.1.1", &th).unwrap();
    auth::change_password(&store, Some(&t), auth::DEFAULT_PASSWORD, "a much better one").unwrap();
    auth::reset_password(&store).unwrap();
    assert!(auth::session(&store, Some(&t)).unwrap().is_none());
    assert!(auth::login(&store, auth::DEFAULT_PASSWORD, "1.1.1.1", &th).unwrap().1);
}

// ------------------------------------------------------------------ queue_send validation

#[test]
fn test_queue_send_validation() {
    let d = tmp();
    let store = store_with_channel(d.path());
    let cases = [
        (json!({"text": "  ", "channel": 0}), "empty"),
        (json!({"text": "hi", "channel": 5}), "not configured"),
        (json!({"text": "hi", "dm": "zz"}), "Say where"),
        (json!({"text": "😀".repeat(36), "dm": ZP69}), "limit is 140"), // 144 bytes
        (json!({"text": "a\u{0}b", "dm": ZP69}), "control"),
    ];
    for (b, msg) in cases {
        let e = api_err(api::queue_send(&store, &body(b), "c"));
        assert!(e.message.contains(msg), "{}", e.message);
    }
    assert_eq!(api::queue_send(&store, &body(json!({"text": "hello", "dm": ZP69})), "c").unwrap()["status"], "queued");
    let e = api_err(api::queue_send(&store, &body(json!({"text": "again", "channel": 0})), "c"));
    assert!(e.message.contains("Slow down"));
    assert_eq!(e.status, 429);
}

// ------------------------------------------------------------------ listener sending

fn outbox(store: &Store) -> meshcore_mapper::db::Row {
    db::row(&store.db, "SELECT * FROM outbox", []).unwrap().unwrap()
}

#[test]
fn test_dm_send_and_delivery() {
    let d = tmp();
    let store = store_with_channel(d.path());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    let oid = store.queue_message("dm", "hello ZP69", None, Some(ZP69), None).unwrap();
    h.tick().unwrap();
    assert_eq!(last(&sent), P::send_dm(&unhex(ZP69), "hello ZP69", c.get() as u32, 0).unwrap());
    assert_eq!(s(&store, "SELECT status FROM outbox"), "sending");
    let mut f = vec![P::RESP_SENT, 0];
    f.extend(unhex("71a5b20b"));
    f.extend(3000u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    let row = outbox(&store);
    assert_eq!((row.s("status"), row.s("route"), row.s("expected_ack")), (Some("sent"), Some("direct"), Some("71a5b20b")));
    let mut f = vec![P::PUSH_SEND_CONFIRMED];
    f.extend(unhex("71a5b20b"));
    f.extend(742u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    let row = outbox(&store);
    assert_eq!((row.s("status"), row.i("rtt_ms")), (Some("delivered"), Some(742)));
    assert_eq!(row.i("id"), Some(oid));
}

#[test]
fn test_dm_retries_then_fails() {
    let d = tmp();
    let store = store_with_channel(d.path());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    h.next_telemetry = f64::INFINITY; // this test reads the last frame sent; keep sensor polls out of it
    store.queue_message("dm", "anyone?", None, Some(ZP69), None).unwrap();
    for attempt in 0..MAX_DM_ATTEMPTS {
        c.set(c.get() + 2.0);
        h.tick().unwrap();
        // frame: '<' len(2) cmd txt_type attempt ...
        let l = last(&sent);
        assert!(l[3] == P::CMD_SEND_TXT_MSG && l[5] as i64 == attempt);
        let mut f = vec![P::RESP_SENT, 1];
        f.extend([attempt as u8; 4]);
        f.extend(1000u32.to_le_bytes());
        h.handle(&f, None).unwrap();
        c.set(c.get() + 60.0); // no ack arrives
        h.tick().unwrap();
    }
    let row = outbox(&store);
    assert_eq!(row.s("status"), Some("failed"));
    assert!(row.s("error").unwrap().contains("no delivery confirmation"));
    assert_eq!(row.i("attempts"), Some(MAX_DM_ATTEMPTS));
}

#[test]
fn test_channel_send_and_err() {
    let d = tmp();
    let store = store_with_channel(d.path());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    store.queue_message("channel", "hello all", Some(0), None, None).unwrap();
    store.queue_message("dm", "to a stranger", None, Some("aabbccddeeff"), None).unwrap();
    h.tick().unwrap();
    assert_eq!(last(&sent), P::send_channel(0, "hello all", c.get() as u32));
    h.handle(&[P::RESP_OK], None).unwrap();
    c.set(c.get() + 2.0);
    h.tick().unwrap(); // next one goes out
    h.handle(&[P::RESP_ERR, 2], None).unwrap();
    let rows = db::rows(&store.db, "SELECT status, error FROM outbox ORDER BY id", []).unwrap();
    let got: Vec<(Option<&str>, Option<&str>)> = rows.iter().map(|r| (r.s("status"), r.s("error"))).collect();
    assert_eq!(got, vec![(Some("sent"), None), (Some("failed"), Some("recipient is not in the radio's contact list"))]);
}

#[test]
fn test_send_waits_for_sync_and_unanswered_command_times_out() {
    let d = tmp();
    let store = store_with_channel(d.path());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    h.start_sync().unwrap();
    store.queue_message("dm", "wait your turn", None, Some(ZP69), None).unwrap();
    c.set(c.get() + 2.0);
    h.tick().unwrap();
    assert_eq!(*sent.borrow(), vec![P::sync_next_message()]); // sync still busy, nothing else sent
    c.set(c.get() + 20.0); // radio never answers the sync
    h.tick().unwrap();
    assert_eq!(h.busy, Some("send"));
    assert_eq!(sent.borrow().len(), 2);
    c.set(c.get() + 20.0); // nor the send
    h.tick().unwrap();
    assert_eq!(outbox(&store).s("error"), Some("radio did not answer"));
}

#[test]
fn test_clock_set_and_recover() {
    let d = tmp();
    let store = store_with_channel(d.path());
    let (sent, send) = sender();
    let (_c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    h.request_time(1_800_000_000).unwrap();
    assert_eq!(last(&sent), P::set_device_time(1_800_000_000));
    h.handle(&[P::RESP_OK], None).unwrap();
    assert!(h.busy.is_none());
    let oid = store.queue_message("dm", "x", None, Some(ZP69), None).unwrap();
    store.outbox_update(oid, &[("status", sv_text("sending"))]).unwrap();
    assert_eq!(store.outbox_recover().unwrap(), 1);
    assert_eq!(s(&store, "SELECT status FROM outbox"), "failed");
}

#[test]
fn test_replay_handler_never_sends() {
    let d = tmp();
    let store = store_with_channel(d.path());
    store.queue_message("dm", "not from replay", None, Some(ZP69), None).unwrap();
    let mut h = Handler::passive(&store); // replay / tests without a radio
    h.tick().unwrap();
    assert_eq!(s(&store, "SELECT status FROM outbox"), "queued");
}

// ------------------------------------------------------------------ HTTP

fn server_fixture(dir: &std::path::Path) -> String {
    drop(store_with_channel(dir));
    server(dir.join("t.db"), None, None)
}

#[test]
fn test_http_login_flow() {
    let d = tmp();
    let base = server_fixture(d.path());
    assert_eq!(get(&base, "/api/auth").json, json!({"logged_in": false, "must_change": false}));
    assert_eq!(post(&base, "/api/send", json!({"text": "hi", "dm": ZP69}), None).status, 401);
    let r = post(&base, "/api/login", json!({"password": auth::DEFAULT_PASSWORD}), None);
    assert!(r.status == 200 && r.json["must_change"] == true);
    let cookie = r.cookie.unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    let c = cookie.split(';').next().unwrap().to_string();
    assert_eq!(call(&base, "/api/auth", None, Some(&c), None, None).json, json!({"logged_in": true, "must_change": true}));
    let r = post(&base, "/api/send", json!({"text": "hi", "dm": ZP69}), Some(&c));
    assert!(r.status == 403 && r.json["error"].as_str().unwrap().contains("default password"));
    assert_eq!(post(&base, "/api/password", json!({"current": auth::DEFAULT_PASSWORD, "new": "a much better one"}), Some(&c)).status, 200);
    let r = post(&base, "/api/send", json!({"text": "hi", "dm": ZP69}), Some(&c));
    assert!(r.status == 200 && r.json["status"] == "queued");
    let t = get(&base, &format!("/api/chat?dm={ZP69}")).json;
    let m = t["messages"].as_array().unwrap().last().unwrap().clone();
    assert!(m["mine"] == true && m["status"] == "queued" && t["pending"] == true);
    assert_eq!(post(&base, "/api/logout", json!({}), Some(&c)).status, 200);
    assert_eq!(call(&base, "/api/auth", None, Some(&c), None, None).json["logged_in"], false);
}

#[test]
fn test_http_cross_site_refused() {
    let d = tmp();
    let base = server_fixture(d.path());
    let pw = json!({"password": auth::DEFAULT_PASSWORD});
    // no custom header (what a cross-site HTML form would send)
    assert_eq!(call(&base, "/api/login", Some(pw.clone()), None, Some(vec![("Content-Type", "application/json")]), None).status, 403);
    // wrong content type
    let h = vec![("Content-Type", "text/plain"), ("X-Requested-With", "meshcore-mapper")];
    assert_eq!(call(&base, "/api/login", Some(json!({"password": "x"})), None, Some(h), None).status, 403);
    // foreign Origin
    assert_eq!(call(&base, "/api/login", Some(pw.clone()), None, None, Some("http://evil.example")).status, 403);
    // matching Origin is fine
    let host = base.split("//").nth(1).unwrap();
    assert_eq!(call(&base, "/api/login", Some(pw), None, None, Some(&format!("http://{host}"))).status, 200);
}
