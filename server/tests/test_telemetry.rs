//! Port of tests/test_telemetry.py: CayenneLPP parsing, the 10-minute poll, history API,
//! other nodes' telemetry.
mod common;
use common::*;

use meshcore_mapper::db::{self, RowExt};
use meshcore_mapper::listener::{Handler, TELEMETRY_FIRST_DELAY, TELEMETRY_INTERVAL};
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::Store;
use meshcore_mapper::web::api;
use serde_json::{json, Value};

fn self_key() -> Vec<u8> {
    unhex("930d693c1a35")
}

fn lpp(ch: u8, typ: u8, raw: &[u8]) -> Vec<u8> {
    let mut v = vec![ch, typ];
    v.extend(raw);
    v
}

/// What the MeshCore app showed for ZP69 on 2026-11-27.
fn zp69_lpp() -> Vec<u8> {
    [
        lpp(1, 116, &410u16.to_be_bytes()),
        lpp(1, 103, &177u16.to_be_bytes()),
        lpp(2, 103, &177u16.to_be_bytes()),
        lpp(2, 104, &[93]),
        lpp(2, 115, &9808u16.to_be_bytes()),
        lpp(2, 2, &300u16.to_be_bytes()),
        lpp(2, 100, &100u32.to_be_bytes()),
        lpp(2, 121, &273u16.to_be_bytes()),
    ]
    .concat()
}

fn telemetry_push(payload: &[u8], prefix: &[u8]) -> Vec<u8> {
    let mut f = vec![P::PUSH_TELEMETRY_RESPONSE, 0];
    f.extend(prefix);
    f.extend(payload);
    f
}

fn battery(mv: u16, used: u32, total: u32) -> Vec<u8> {
    let mut f = vec![0x0C];
    f.extend(mv.to_le_bytes());
    f.extend(used.to_le_bytes());
    f.extend(total.to_le_bytes());
    f
}

#[test]
fn test_frames() {
    assert_eq!(&P::request_self_telemetry()[3..], &[0x27, 0, 0, 0]);
    assert_eq!(&P::get_battery()[3..], &[0x14]);
    let b = P::parse_battery(&battery(4100, 74, 100)).unwrap();
    assert_eq!((b.millivolts, b.storage_used_kb, b.storage_total_kb), (4100, Some(74), Some(100)));
    let mut f = vec![0x0C];
    f.extend(3900u16.to_le_bytes());
    assert!(P::parse_battery(&f).unwrap().storage_total_kb.is_none());
}

#[test]
fn test_parse_zp69_values() {
    let t = P::parse_telemetry(&telemetry_push(&zp69_lpp(), &self_key()));
    let got: Vec<(u8, &str, f64)> = t.readings.iter().map(|r| (r.channel, r.metric.as_str(), r.value)).collect();
    assert_eq!(got, vec![(1, "voltage", 4.1), (1, "temperature", 17.7), (2, "temperature", 17.7), (2, "humidity", 46.5),
                         (2, "pressure", 980.8), (2, "analog_input", 3.0), (2, "generic", 100.0), (2, "altitude", 273.0)]);
    assert_eq!(t.prefix, self_key());
}

#[test]
fn test_parse_signed_gps_and_unknown() {
    let neg = lpp(3, 103, &((-55i16) as u16).to_be_bytes()); // -5.5 °C
    let gps = lpp(1, 136, &[0u8; 9]);
    let mut acc_raw = 1000u16.to_be_bytes().to_vec();
    acc_raw.extend(((-500i16) as u16).to_be_bytes());
    acc_raw.extend([0, 0]);
    let acc = lpp(4, 113, &acc_raw);
    let payload = [neg, gps, acc, lpp(5, 250, &[1, 2]), lpp(6, 104, &[0x10])].concat();
    let t = P::parse_telemetry(&telemetry_push(&payload, &self_key()));
    let got: Vec<(u8, &str, f64)> = t.readings.iter().map(|r| (r.channel, r.metric.as_str(), r.value)).collect();
    assert_eq!(got, vec![(3, "temperature", -5.5), (4, "accelerometer_x", 1.0), (4, "accelerometer_y", -0.5),
                         (4, "accelerometer_z", 0.0)]);
    // GPS is never kept; parsing stops at the unknown type 250 (its size is unknown)
}

fn poll(h: &mut Handler) {
    h.tick().unwrap();
    assert_eq!(h.busy, Some("telemetry"));
    h.handle(&telemetry_push(&zp69_lpp(), &self_key()), None).unwrap();
    assert_eq!(h.busy, Some("battery"));
    h.handle(&battery(4100, 74, 100), None).unwrap();
    assert!(h.busy.is_none());
}

fn self_store(dir: &std::path::Path) -> Store {
    let store = store_at(dir);
    store.set_meta("self_pubkey", &format!("{}{}", hex::encode(self_key()), "00".repeat(26))).unwrap();
    store
}

#[test]
fn test_poll_cycle() {
    let d = tmp();
    let store = self_store(d.path());
    let (c, now) = clock(NOW);
    let (_sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    h.tick().unwrap();
    assert!(h.busy.is_none()); // nothing in the first minute (start-up work goes first)
    c.set(c.get() + TELEMETRY_FIRST_DELAY);
    poll(&mut h);
    let rows = db::rows(&store.db, "SELECT channel, metric, value, at FROM telemetry ORDER BY id", []).unwrap();
    assert_eq!(rows.len(), 9);
    assert!(rows.iter().all(|r| r.f("at") == Some(c.get())));
    let l = rows.last().unwrap();
    assert_eq!((l.i("channel"), l.s("metric"), l.f("value")), (Some(0), Some("storage_used"), Some(74.0)));
    c.set(c.get() + 30.0);
    h.tick().unwrap();
    assert!(h.busy.is_none()); // not due yet
    c.set(c.get() + TELEMETRY_INTERVAL);
    poll(&mut h);
    assert_eq!(s(&store, "SELECT COUNT(DISTINCT at) FROM telemetry"), "2");
}

#[test]
fn test_refused_and_job() {
    let d = tmp();
    let store = store_at(d.path());
    let (_c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(null_sender()), Some(now), None);
    let jid = store.queue_job("telemetry", None, None, None).unwrap();
    h.tick().unwrap();
    assert_eq!(h.busy, Some("telemetry"));
    h.handle(&[P::RESP_ERR, 1], None).unwrap();
    let row = db::row(&store.db, "SELECT status, error FROM radio_jobs WHERE id = ?", [jid]).unwrap().unwrap();
    assert!(row.s("status") == Some("failed") && row.s("error").unwrap().contains("refused") && h.busy.is_none());
}

#[test]
fn test_history() {
    let d = tmp();
    let store = self_store(d.path());
    let sk = hex::encode(self_key());
    for i in 0..48 {
        // 8 hours, every 10 minutes
        store.record_telemetry(&sk, &[(1, "voltage".into(), "V".into(), 4.0 + i as f64 / 100.0),
                                      (2, "humidity".into(), "%".into(), 50.0)],
                               NOW - (47 - i) as f64 * 600.0).unwrap();
    }
    store.record_telemetry("aaaaaaaaaaaa", &[(1, "voltage".into(), "V".into(), 3.3)], NOW).unwrap(); // someone else
    let dd = api::telemetry_data(&store, "1h", Some(NOW), None).unwrap();
    let volt = dd["series"].as_array().unwrap().iter().find(|s| s["metric"] == "voltage").unwrap();
    assert_eq!(volt["points"].as_array().unwrap().len(), 7); // both ends of the hour
    assert!((volt["latest"]["value"].as_f64().unwrap() - 4.47).abs() < 1e-9);
    assert_eq!(dd["readings"].as_array().unwrap().len(), 30);
    assert_eq!(dd["readings"][0]["at"], json!(NOW));
    let dd = api::telemetry_data(&store, "all", Some(NOW), None).unwrap();
    let hum = dd["series"].as_array().unwrap().iter().find(|s| s["metric"] == "humidity").unwrap();
    assert_eq!(hum["points"].as_array().unwrap().len(), 48);
    assert_eq!(dd["first_at"], json!(NOW - 47.0 * 600.0));
}

fn server_fixture(dir: &std::path::Path) -> String {
    {
        let st = store_at(dir);
        st.set_meta("self_name", "ZingerC3").unwrap();
        st.set_channel(0, Some("Public"), Some("11"), true).unwrap();
    }
    server(dir.join("t.db"), None, None)
}

#[test]
fn test_api() {
    let d = tmp();
    let base = server_fixture(d.path());
    let dd = get(&base, "/api/telemetry?range=1w").json;
    assert!(dd["range"] == "1w" && dd["series"] == json!([]));
    assert_eq!(get(&base, "/api/telemetry?range=5y").status, 400);
    assert_eq!(post(&base, "/api/radio/telemetry", json!({}), None).status, 401);
    let c = login_changed(&base);
    let r = post(&base, "/api/radio/telemetry", json!({}), Some(&c));
    assert!(r.status == 200 && r.json["kind"] == "telemetry");
    assert_eq!(post(&base, "/api/radio/telemetry", json!({}), Some(&c)).status, 429);
    let j = call(&base, &format!("/api/radio/job?id={}", r.json["id"]), None, Some(&c), None, None);
    assert!(j.status == 200 && j.json["status"] == "queued");
}

// ------------------------------------------------------------------ other nodes

fn zing() -> Vec<u8> {
    let mut k = unhex("5a1b2c3d4e5f");
    k.resize(32, 0);
    k
}

fn remote_store(dir: &std::path::Path) -> Store {
    let store = self_store(dir);
    adv(&mut Handler::passive(&store), Adv { pubkey: zing(), name: "ZingerC3", node_type: 1, path: vec![], ..Default::default() });
    store
}

fn run_remote(h: &mut Handler, c: &Clock) {
    h.tick().unwrap();
    assert_eq!(h.busy, Some("route"));
    let mut f = vec![P::RESP_SENT, 0];
    f.extend(77u32.to_le_bytes());
    f.extend(3000u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    c.set(c.get() + 4.0);
    h.handle(&telemetry_push(&zp69_lpp(), &zing()[..6]), None).unwrap();
}

#[test]
fn test_remote_request_shows_but_does_not_log() {
    let mut expect = vec![0x27, 0, 0, 0];
    expect.extend(zing());
    assert_eq!(&P::request_telemetry(&zing()).unwrap()[3..], &expect[..]);
    assert!(P::request_telemetry(&zing()[..6]).is_err());
    let d = tmp();
    let store = remote_store(d.path());
    let zk = hex::encode(zing());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    h.next_telemetry = f64::INFINITY; // own sensors would also fall due during the hour jumps below
    store.queue_job("telemetry_remote", Some("page"), Some(&zk), None).unwrap();
    run_remote(&mut h, &c);
    assert_eq!(&last(&sent)[3..], &expect[..]);
    let job = db::row(&store.db, "SELECT * FROM radio_jobs", []).unwrap().unwrap();
    let v = api::remote_job_view(Some(&job)).unwrap();
    assert_eq!(v["status"], "done");
    assert_eq!(v["readings"][0], json!({"channel": 1, "metric": "voltage", "unit": "V", "value": 4.1}));
    assert_eq!(s(&store, "SELECT COUNT(*) FROM telemetry"), "0"); // not logged: not chosen
    // "Log" keeps the answer just shown, then the listener asks again every hour
    let t = api::set_watch(&store, &zk, true, "page").unwrap();
    assert!(t["watched"] == true && t["logged_readings"] == 1);
    assert_eq!(db::count(&store.db, "SELECT COUNT(*) FROM telemetry WHERE node = ?", [&zk[..12]]).unwrap(), 8);
    c.set(c.get() + 30.0);
    h.tick().unwrap();
    assert!(h.busy.is_none()); // not due yet (the answer counts as the first request)
    c.set(c.get() + api::WATCH_INTERVAL as f64);
    h.tick().unwrap();
    assert_eq!(s(&store, "SELECT client FROM radio_jobs ORDER BY id DESC"), "scheduled");
    run_remote(&mut h, &c);
    assert_eq!(db::count(&store.db, "SELECT COUNT(DISTINCT at) FROM telemetry WHERE node = ?", [&zk[..12]]).unwrap(), 2);
    let dd = api::telemetry_data(&store, "24h", Some(c.get()), Some(&zk[..12])).unwrap();
    assert!(dd["node"]["name"] == "ZingerC3" && dd["node"]["watched"] == true && dd["node"]["self"] == false);
    assert!(dd["profiles"][1]["name"] == "ZingerC3" && dd["profiles"][0]["self"] == true);
    // stop: no more requests, history kept
    assert_eq!(api::set_watch(&store, &zk, false, "page").unwrap()["watched"], false);
    c.set(c.get() + 2.0 * api::WATCH_INTERVAL as f64);
    h.tick().unwrap();
    assert_eq!(s(&store, "SELECT COUNT(*) FROM radio_jobs WHERE status = 'queued'"), "0");
    assert_eq!(api::telemetry_profiles(&store).unwrap()[1]["watched"], false);
}

#[test]
fn test_remote_silence_and_strays() {
    let d = tmp();
    let store = remote_store(d.path());
    let (c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(null_sender()), Some(now), None);
    h.handle(&telemetry_push(&zp69_lpp(), &zing()[..6]), None).unwrap(); // nobody asked: ignored
    assert_eq!(s(&store, "SELECT COUNT(*) FROM telemetry"), "0");
    store.queue_job("telemetry_remote", Some("page"), Some(&hex::encode(zing())), None).unwrap();
    h.tick().unwrap();
    let mut f = vec![P::RESP_SENT, 0];
    f.extend(77u32.to_le_bytes());
    f.extend(3000u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    c.set(c.get() + 25.0);
    h.tick().unwrap();
    let row = db::row(&store.db, "SELECT status, error FROM radio_jobs", []).unwrap().unwrap();
    assert!(row.s("status") == Some("failed") && row.s("error").unwrap().contains("allows telemetry"));
}

#[test]
fn test_one_awaited_request_at_a_time() {
    let d = tmp();
    let store = remote_store(d.path());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    store.queue_job("discover", None, Some(&hex::encode(zing())), None).unwrap();
    h.tick().unwrap();
    let mut f = vec![P::RESP_SENT, 0];
    f.extend(1u32.to_le_bytes());
    f.extend(3000u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    store.queue_job("telemetry_remote", Some("page"), Some(&hex::encode(zing())), None).unwrap();
    c.set(c.get() + 2.0);
    h.tick().unwrap();
    assert_eq!(last(&sent)[3], P::CMD_SEND_PATH_DISCOVERY_REQ); // telemetry waits for the discovery's answer
    assert_eq!(s(&store, "SELECT status FROM radio_jobs WHERE kind = 'telemetry_remote'"), "queued");
}

#[test]
fn test_remote_api() {
    let d = tmp();
    let base = server_fixture(d.path());
    {
        let st = store_at(d.path());
        adv(&mut Handler::passive(&st), Adv { pubkey: zing(), name: "ZingerC3", node_type: 1, path: vec![], ..Default::default() });
    }
    let zk = hex::encode(zing());
    let nd = get(&base, &format!("/api/node?key={zk}")).json;
    assert_eq!(nd["telemetry"], json!({"job": null, "watched": false, "interval_s": null, "in_contacts": false,
                                       "logged_readings": 0}));
    assert_eq!(post(&base, "/api/telemetry/watch", json!({"key": zk, "on": true}), None).status, 401);
    let c = login_changed(&base);
    let r = post(&base, "/api/radio/telemetry", json!({"key": zk}), Some(&c));
    assert!(r.status == 200 && r.json["kind"] == "telemetry_remote");
    assert_eq!(post(&base, "/api/radio/telemetry", json!({"key": zk}), Some(&c)).status, 429);
    assert_eq!(post(&base, "/api/radio/telemetry", json!({"key": "zz"}), Some(&c)).status, 400);
    let j = call(&base, &format!("/api/radio/job?id={}", r.json["id"]), None, Some(&c), None, None);
    assert!(j.status == 200 && j.json["kind"] == "telemetry_remote" && j.json["status"] == "queued");
    let w = post(&base, "/api/telemetry/watch", json!({"key": zk, "on": true}), Some(&c));
    assert!(w.status == 200 && w.json["watched"] == true);
    assert_eq!(post(&base, "/api/telemetry/watch", json!({"key": zk}), Some(&c)).status, 400);
    let dd = get(&base, &format!("/api/telemetry?node={}", &zk[..12])).json;
    assert!(dd["node"]["watched"] == true && dd["series"] == Value::Array(vec![]));
    assert_eq!(get(&base, "/api/telemetry?node=xyz").status, 400);
}
