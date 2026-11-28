//! Port of tests/test_trace.py: trace route and path discovery.
mod common;
use common::*;

use meshcore_mapper::auth::{self, AuthFail};
use meshcore_mapper::db::{self, Row, RowExt};
use meshcore_mapper::listener::Handler;
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::Store;
use meshcore_mapper::web::api;
use serde_json::{json, Value};

fn key(prefix: &str) -> Vec<u8> {
    let mut k = unhex(prefix);
    k.resize(32, 0);
    k
}

fn rpt() -> Vec<u8> {
    key("aabbccdd") // target repeater
}
fn near() -> Vec<u8> {
    key("9b26") // repeater next to us
}
fn mid() -> Vec<u8> {
    key("8867")
}

fn trace_push(tag: u32, path: &[Vec<u8>], snrs: &[f64], fin: f64, flags: u8) -> Vec<u8> {
    let pb: Vec<u8> = path.concat();
    let mut f = vec![P::PUSH_TRACE_DATA, 0, pb.len() as u8, flags];
    f.extend(tag.to_le_bytes());
    f.extend(0u32.to_le_bytes());
    f.extend(&pb);
    f.extend(snrs.iter().map(|s| ((s * 4.0) as i32 & 0xFF) as u8));
    f.push(((fin * 4.0) as i32 & 0xFF) as u8);
    f
}

fn sent_frame(flood: u8, tag: u32, timeout: u32) -> Vec<u8> {
    let mut f = vec![P::RESP_SENT, flood];
    f.extend(tag.to_le_bytes());
    f.extend(timeout.to_le_bytes());
    f
}

#[test]
fn test_trace_frame() {
    let f = P::send_trace(0x01020304, &[vec![0x9b, 0x26], vec![0xaa, 0xbb], vec![0x9b, 0x26]]).unwrap();
    let body = &f[3..];
    assert_eq!(body[0], 0x24);
    assert_eq!(u32::from_le_bytes(body[1..5].try_into().unwrap()), 0x01020304);
    assert_eq!(u32::from_le_bytes(body[5..9].try_into().unwrap()), 0);
    assert_eq!(body[9], 1); // flags 1 = 2-byte hashes
    assert_eq!(&body[10..], &unhex("9b26aabb9b26")[..]);
    assert!(P::send_trace(1, &[]).is_err());
    assert!(P::send_trace(1, &[vec![1], vec![1, 2]]).is_err());
}

#[test]
fn test_parse_trace_data() {
    let path = vec![vec![0x9b, 0x26], vec![0xaa, 0xbb], vec![0x9b, 0x26]];
    let t = P::parse_trace_data(&trace_push(7, &path, &[6.25, -3.5, 4.0], 7.75, 1)).unwrap();
    assert!(t.tag == 7 && t.hash_size == 2);
    assert_eq!(t.path.iter().map(hex::encode).collect::<Vec<_>>(), vec!["9b26", "aabb", "9b26"]);
    assert_eq!(t.snrs, vec![6.25, -3.5, 4.0]);
    assert_eq!(t.final_snr, 7.75);
}

fn disc_push(prefix: &[u8], out: (u8, &str), inp: (u8, &str)) -> Vec<u8> {
    let mut f = vec![P::PUSH_PATH_DISCOVERY_RESPONSE, 0];
    f.extend(prefix);
    f.push(out.0);
    f.extend(unhex(out.1));
    f.push(inp.0);
    f.extend(unhex(inp.1));
    f
}

#[test]
fn test_discovery_frames() {
    let f = P::send_path_discovery(&rpt()).unwrap();
    assert_eq!(&f[3..5], b"\x34\x00");
    assert_eq!(&f[5..], &rpt()[..]);
    // out path 2 hops x 2 bytes (byte 0x42), in path 2 hops, prefix of RPT
    let push = disc_push(&rpt()[..6], (0x42, "9b268867"), (0x42, "88679b26"));
    let d = P::parse_path_discovery(&push).unwrap();
    assert_eq!(d.prefix, rpt()[..6].to_vec());
    assert_eq!(d.out_path.unwrap().iter().map(hex::encode).collect::<Vec<_>>(), vec!["9b26", "8867"]);
    assert_eq!(d.in_path.unwrap().iter().map(hex::encode).collect::<Vec<_>>(), vec!["8867", "9b26"]);
    let mut f = vec![0x8D, 0];
    f.extend(&rpt()[..6]);
    f.extend([0xff, 0xff]);
    let none = P::parse_path_discovery(&f).unwrap();
    assert!(none.out_path.is_none() && none.in_path.is_none());
}

/// Advert with 2-byte repeater IDs: path-length byte = (2-1)<<6 | hops.
fn advert2(pubkey: Vec<u8>, name: &str, path: Vec<Vec<u8>>) -> Vec<u8> {
    let n = path.len();
    let mut raw = make_advert(Adv { pubkey, name, path, ..Default::default() });
    raw[1] = (1 << 6) | n as u8;
    raw
}

fn build(dir: &std::path::Path) -> Store {
    let store = store_at(dir);
    {
        let mut h = Handler::passive(&store);
        // near repeater heard direct, mid repeater via near, target via mid,near (origin-first: 8867,9b26)
        adv(&mut h, Adv { pubkey: near(), name: "Near", path: vec![], ..Default::default() });
        h.handle(&rx_frame(&advert2(mid(), "Mid", vec![vec![0x9b, 0x26]])), None).unwrap();
        h.handle(&rx_frame(&advert2(rpt(), "Target", vec![vec![0x88, 0x67], vec![0x9b, 0x26]])), None).unwrap();
    }
    let c = P::parse_contact(&contact_frame(CF { pubkey: vec![0x55; 32], ntype: 1, name: "Phone", path: None, ..Default::default() })).unwrap();
    store.import_contact(&c, Some(NOW)).unwrap();
    store
}

fn job(store: &Store) -> Row {
    db::row(&store.db, "SELECT * FROM radio_jobs", []).unwrap().unwrap()
}

fn tag_of(store: &Store) -> u32 {
    let args: Value = serde_json::from_str(job(store).s("args").unwrap()).unwrap();
    args["tag"].as_u64().unwrap() as u32
}

#[test]
fn test_plan_route_job() {
    let d = tmp();
    let store = build(d.path());
    let (kind, args) = api::plan_route_job(&store, &hex::encode(rpt())).unwrap();
    // out from us: 9b26, 8867; target aabb; back: 8867, 9b26
    assert_eq!(kind, "trace");
    assert_eq!(args["path"], json!(["9b26", "8867", "aabb", "8867", "9b26"]));
    let (kind, args) = api::plan_route_job(&store, &hex::encode(near())).unwrap(); // heard direct: 4 bytes of its key
    assert_eq!(kind, "trace");
    assert_eq!(args["path"], json!(["9b260000"]));
    assert_eq!(api::plan_route_job(&store, &hex::encode([0x55u8; 32])).unwrap().0, "discover"); // companion
    assert!(matches!(api::plan_route_job(&store, &"00".repeat(32)), Err(AuthFail::Api(_))));
}

#[test]
fn test_trace_job_flow() {
    let d = tmp();
    let store = build(d.path());
    let (_c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    let (kind, args) = api::plan_route_job(&store, &hex::encode(rpt())).unwrap();
    let jid = store.queue_job(&kind, None, Some(&hex::encode(rpt())), Some(&args)).unwrap();
    h.tick().unwrap();
    assert!(h.busy == Some("route") && last(&sent)[3] == P::CMD_SEND_TRACE_PATH);
    let tag = tag_of(&store);
    h.handle(&sent_frame(0, tag, 4000), None).unwrap();
    let r: Value = serde_json::from_str(job(&store).s("result").unwrap()).unwrap();
    assert!(h.busy.is_none() && r["stage"] == "sent");
    let path: Vec<Vec<u8>> = args["path"].as_array().unwrap().iter().map(|x| unhex(x.as_str().unwrap())).collect();
    h.handle(&trace_push(tag.wrapping_add(1), &path, &[1.0; 5], 1.0, 1), None).unwrap(); // someone else's trace: ignored
    assert_eq!(s(&store, "SELECT status FROM radio_jobs"), "running");
    h.handle(&trace_push(tag, &path, &[6.25, 2.0, -4.5, 3.0, 8.0], 9.5, 1), None).unwrap();
    let j = job(&store);
    assert_eq!(j.s("status"), Some("done"));
    let v = api::route_job_view(&store, Some(&j)).unwrap();
    let legs: Vec<Value> = v["legs"].as_array().unwrap().iter().map(|l| json!([l["from"], l["to"], l["snr"]])).collect();
    assert_eq!(legs, vec![json!(["you", "Near", 6.25]), json!(["Near", "Mid", 2.0]), json!(["Mid", "Target", -4.5]),
                          json!(["Target", "Mid", 3.0]), json!(["Mid", "Near", 8.0]), json!(["Near", "you", 9.5])]);
    assert_eq!(j.i("id"), Some(jid));
}

#[test]
fn test_trace_timeout_and_err() {
    let d = tmp();
    let store = build(d.path());
    let (c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(null_sender()), Some(now), None);
    let (kind, args) = api::plan_route_job(&store, &hex::encode(rpt())).unwrap();
    store.queue_job(&kind, None, Some(&hex::encode(rpt())), Some(&args)).unwrap();
    h.tick().unwrap();
    let tag = tag_of(&store);
    h.handle(&sent_frame(0, tag, 1000), None).unwrap();
    c.set(c.get() + 30.0);
    h.tick().unwrap();
    let row = job(&store);
    assert!(row.s("status") == Some("failed") && row.s("error").unwrap().contains("did not relay"));
    store.queue_job("discover", None, Some(&hex::encode([0x55u8; 32])), None).unwrap();
    c.set(c.get() + 2.0);
    h.tick().unwrap();
    h.handle(&[P::RESP_ERR, 2], None).unwrap();
    let row = db::row(&store.db, "SELECT status, error FROM radio_jobs ORDER BY id DESC", []).unwrap().unwrap();
    assert!(row.s("status") == Some("failed") && row.s("error").unwrap().contains("contact list"));
}

#[test]
fn test_discover_job_stores_route() {
    let d = tmp();
    let store = build(d.path());
    let (_c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(null_sender()), Some(now), None);
    let k = hex::encode([0x55u8; 32]);
    store.queue_job("discover", None, Some(&k), None).unwrap();
    h.tick().unwrap();
    h.handle(&sent_frame(1, 99, 8000), None).unwrap();
    h.handle(&disc_push(&unhex(&k[..12]), (0x42, "9b268867"), (0x42, "88679b26")), None).unwrap();
    let j = job(&store);
    assert_eq!(j.s("status"), Some("done"));
    assert_eq!(db::scalar(&store.db, "SELECT contact_path FROM nodes WHERE pubkey = ?", [&k]).unwrap(), json!("9b26,8867"));
    let v = api::route_job_view(&store, Some(&j)).unwrap();
    assert_eq!(v["out_path"], json!(["Near", "Mid"]));
    // the map now knows a route to it (origin-first, reversed from the radio-side-first stored path)
    let nd = api::node_routes(&store, &k).unwrap().unwrap();
    let lastr = nd["routes"].as_array().unwrap().last().unwrap().clone();
    assert!(lastr["source"] == "contacts" && lastr["path"] == "8867,9b26");
}

#[test]
fn test_trace_api() {
    let d = tmp();
    {
        let st = store_at(d.path());
        st.set_meta("self_name", "ZingerC3").unwrap();
        st.set_channel(0, Some("Public"), Some("11"), true).unwrap();
        adv(&mut Handler::passive(&st), Adv { pubkey: near(), name: "Near", path: vec![], ..Default::default() });
    }
    let base = server(d.path().join("t.db"), None, None);
    let nk = hex::encode(near());
    assert_eq!(post(&base, "/api/radio/trace", json!({"key": nk}), None).status, 401);
    let r = post(&base, "/api/login", json!({"password": auth::DEFAULT_PASSWORD}), None);
    let c = r.cookie.unwrap().split(';').next().unwrap().to_string();
    post(&base, "/api/password", json!({"current": auth::DEFAULT_PASSWORD, "new": "a much better one"}), Some(&c));
    let r = post(&base, "/api/radio/trace", json!({"key": nk}), Some(&c));
    assert!(r.status == 200 && r.json["kind"] == "trace");
    assert_eq!(post(&base, "/api/radio/trace", json!({"key": nk}), Some(&c)).status, 429); // 10 s between checks
    assert_eq!(post(&base, "/api/radio/trace", json!({"key": "zz"}), Some(&c)).status, 400);
    let j = call(&base, &format!("/api/radio/job?id={}", r.json["id"]), None, Some(&c), None, None);
    assert!(j.status == 200 && j.json["status"] == "queued");
    assert_eq!(get(&base, &format!("/api/radio/job?id={}", r.json["id"])).status, 401);
    let nd = get(&base, &format!("/api/node?key={nk}")).json;
    assert!(nd["node"]["route_action"] == "trace" && nd["route_job"]["id"] == r.json["id"]);
}

#[test]
fn test_late_discovery_answer_is_recorded() {
    let d = tmp();
    let store = build(d.path());
    let (c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(null_sender()), Some(now), None);
    let k = hex::encode([0x55u8; 32]);
    store.queue_job("discover", None, Some(&k), None).unwrap();
    h.tick().unwrap();
    h.handle(&sent_frame(1, 99, 3000), None).unwrap();
    c.set(c.get() + 25.0);
    h.tick().unwrap();
    assert_eq!(s(&store, "SELECT status FROM radio_jobs"), "failed");
    c.set(c.get() + 15.0); // answer 40 s after sending
    let push = disc_push(&unhex(&k[..12]), (0x41, "9b26"), (0x41, "9b26"));
    h.handle(&push, None).unwrap();
    let j = job(&store);
    assert!(j.s("status") == Some("done") && j.is_null("error"));
    let r: Value = serde_json::from_str(j.s("result").unwrap()).unwrap();
    assert_eq!(r["late_s"], json!(40.0));
    // far too late: ignored
    store.queue_job("discover", None, Some(&k), None).unwrap();
    c.set(c.get() + 2.0);
    h.tick().unwrap();
    h.handle(&sent_frame(1, 100, 3000), None).unwrap();
    c.set(c.get() + 25.0);
    h.tick().unwrap();
    c.set(c.get() + 200.0);
    h.handle(&push, None).unwrap();
    assert_eq!(s(&store, "SELECT status FROM radio_jobs ORDER BY id DESC"), "failed");
}
