//! Port of tests/test_chat.py
mod common;
use common::*;

use meshcore_mapper::db::{self, RowExt};
use meshcore_mapper::listener::Handler;
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::Store;
use meshcore_mapper::web::api::{self, Thread};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The well-known MeshCore "Public" channel key. Its sha256 starts with 0x11.
const PUBLIC_KEY: &str = "8b3387e9c5cdea6ac9e5edbaa115cd72";

fn grp_txt(id: u8) -> Vec<u8> {
    let mut v = vec![0x01 | (0x05 << 2), 0x00, id];
    v.extend([0u8; 40]);
    v
}

fn channel_frame(idx: u8, name: &str, key: &[u8]) -> Vec<u8> {
    let mut f = vec![P::RESP_CHANNEL_INFO, idx];
    let mut n = name.as_bytes().to_vec();
    n.resize(32, 0);
    f.extend(n);
    f.extend(key);
    f
}

fn chan_msg(idx: u8, text: &str) -> Vec<u8> {
    let mut f = vec![P::RESP_CHANNEL_MSG_V3, 44, 0, 0, idx, 0xFF, 0];
    f.extend(100u32.to_le_bytes());
    f.extend(text.as_bytes());
    f
}

fn dm_msg(prefix: &[u8], text: &str) -> Vec<u8> {
    let mut f = vec![P::RESP_CONTACT_MSG_V3, 49, 0, 0];
    f.extend(prefix);
    f.extend([0, 0]);
    f.extend(100u32.to_le_bytes());
    f.extend(text.as_bytes());
    f
}

#[test]
fn test_public_channel_hash_matches_air() {
    assert_eq!(Sha256::digest(unhex(PUBLIC_KEY))[0], 0x11);
    let ch = P::parse_channel_info(&channel_frame(0, "Public", &unhex(PUBLIC_KEY))).unwrap();
    assert_eq!((ch.idx, ch.name.as_str(), ch.hash.as_deref(), ch.configured), (0, "Public", Some("11"), true));
    let empty = P::parse_channel_info(&channel_frame(3, "", &[0u8; 16])).unwrap();
    assert!(!empty.configured && empty.hash.is_none());
}

#[test]
fn test_channel_scan_stores_names_not_keys() {
    let d = tmp();
    let store = store_at(d.path());
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), None, None);
    h.handle(&[P::RESP_DEVICE_INFO, 14, 175, 3], None).unwrap();
    assert_eq!(last(&sent), P::get_channel(0));
    h.handle(&channel_frame(0, "Public", &unhex(PUBLIC_KEY)), None).unwrap();
    assert_eq!(last(&sent), P::get_channel(1));
    h.handle(&channel_frame(1, "", &[0u8; 16]), None).unwrap();
    h.handle(&channel_frame(2, "Hikers", &[0x42; 16]), None).unwrap();
    assert!(h.scan_next.is_none() && sent.borrow().len() == 3); // 3 slots asked, then done
    let rows = db::rows(&store.db, "SELECT idx, name, hash FROM channels ORDER BY idx", []).unwrap();
    let hikers = hex::encode(&Sha256::digest([0x42u8; 16])[..1]);
    assert_eq!(Value::Array(rows.into_iter().map(Value::Object).collect()),
               json!([{"idx": 0, "name": "Public", "hash": "11"}, {"idx": 2, "name": "Hikers", "hash": hikers}]));
    drop(h);
    drop(store);
    // the key bytes appear nowhere in the database file
    let mut raw = std::fs::read(d.path().join("t.db")).unwrap();
    if let Ok(w) = std::fs::read(d.path().join("t.db-wal")) {
        raw.extend(w);
    }
    let find = |needle: &[u8]| raw.windows(needle.len()).any(|w| w == needle);
    assert!(!find(&unhex(PUBLIC_KEY)) && !find(&[0x42; 16]));
}

#[test]
fn test_scan_and_sync_take_turns() {
    let d = tmp();
    let store = store_at(d.path());
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), None, None);
    h.start_sync().unwrap(); // sync first (as on connect)
    h.handle(&[P::RESP_DEVICE_INFO, 14, 175, 2], None).unwrap(); // scan must wait
    assert_eq!(*sent.borrow(), vec![P::sync_next_message()]);
    h.handle(&[P::RESP_NO_MORE_MESSAGES], None).unwrap(); // sync done -> scan starts
    assert_eq!(last(&sent), P::get_channel(0));
    h.handle(&[P::PUSH_MSG_WAITING], None).unwrap(); // message arrives mid-scan -> sync waits
    assert_eq!(last(&sent), P::get_channel(0));
    h.handle(&channel_frame(0, "Public", &unhex(PUBLIC_KEY)), None).unwrap();
    h.handle(&channel_frame(1, "", &[0u8; 16]), None).unwrap(); // scan done -> deferred sync runs
    assert_eq!(last(&sent), P::sync_next_message());
    h.handle(&chan_msg(0, "ZP69: hi"), None).unwrap();
    assert_eq!(last(&sent), P::sync_next_message());
    h.handle(&[P::RESP_NO_MORE_MESSAGES], None).unwrap();
    assert!(!h.syncing() && h.scan_next.is_none());
}

#[test]
fn test_err_ends_scan() {
    let d = tmp();
    let store = store_at(d.path());
    let mut h = Handler::new(&store, Some(null_sender()), None, None);
    h.handle(&[P::RESP_DEVICE_INFO, 14, 175, 40], None).unwrap();
    h.handle(&[P::RESP_ERR, 2], None).unwrap();
    assert!(h.scan_next.is_none());
}

#[test]
fn test_migration_fills_channel_hash() {
    let d = tmp();
    let path = d.path().join("old.db");
    {
        let db = rusqlite::Connection::open(&path).unwrap(); // v0.1 packets table, no channel_hash column
        db.execute_batch("CREATE TABLE packets (id INTEGER PRIMARY KEY, heard_at REAL NOT NULL, route TEXT,
            payload_type TEXT, hops INTEGER, path TEXT, snr REAL, rssi INTEGER, raw BLOB NOT NULL, decode_error TEXT);").unwrap();
        db.execute("INSERT INTO packets(heard_at, payload_type, raw) VALUES (1, 'grp_txt', ?)", [grp_txt(0x11)]).unwrap();
        db.execute("INSERT INTO packets(heard_at, payload_type, raw) VALUES (2, 'txt_msg', ?)", [vec![0x09u8, 0x00, 0x15, 0x93]]).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let got: Vec<Value> = db::rows(&store.db, "SELECT channel_hash FROM packets ORDER BY id", []).unwrap()
        .into_iter().map(|r| r.v("channel_hash")).collect();
    assert_eq!(got, vec![json!("11"), Value::Null]);
    drop(store);
    drop(Store::open(&path).unwrap()); // second open: no error, nothing to do
}

fn build(dir: &std::path::Path) -> Store {
    let store = store_at(dir);
    {
        let mut h = Handler::passive(&store);
        let mut k = unhex("930d693c1a35");
        k.extend([0u8; 26]);
        adv(&mut h, Adv { pubkey: k, node_type: 1, name: "ZP69", path: vec![], ..Default::default() });
        h.start_channel_scan(2).unwrap();
        h.handle(&channel_frame(0, "Public", &unhex(PUBLIC_KEY)), None).unwrap();
        h.handle(&channel_frame(1, "", &[0u8; 16]), None).unwrap();
        h.handle(&chan_msg(0, "ZP69: Great Google moogly!"), Some(10.0)).unwrap();
        h.handle(&chan_msg(0, "no colon here"), Some(11.0)).unwrap();
        h.handle(&dm_msg(&unhex("930d693c1a35"), "Hey buddy"), Some(12.0)).unwrap();
        h.handle(&dm_msg(&unhex("aabbccddeeff"), "<script>x</script>"), Some(13.0)).unwrap();
        h.handle(&rx_frame(&grp_txt(0x11)), Some(14.0)).unwrap(); // Public, readable
        h.handle(&rx_frame(&grp_txt(0x7a)), Some(15.0)).unwrap(); // someone else's channel
        h.handle(&rx_frame(&grp_txt(0x7a)), Some(16.0)).unwrap();
    }
    store
}

#[test]
fn test_chats_index() {
    let d = tmp();
    let dd = api::chats(&build(d.path())).unwrap();
    let ch: Vec<Value> = dd["channels"].as_array().unwrap().iter()
        .map(|c| json!([c["name"], c["hash"], c["messages"], c["packets"]])).collect();
    assert_eq!(ch, vec![json!(["Public", "11", 2, 1])]);
    assert_eq!(dd["encrypted"], json!([{"hash": "7a", "packets": 2, "last_at": 16.0}]));
    let dms: Vec<Value> = dd["dms"].as_array().unwrap().iter().map(|x| json!([x["name"], x["messages"]])).collect();
    assert_eq!(dms, vec![json!(["#aabbccdd", 1]), json!(["ZP69", 1])]);
}

#[test]
fn test_chat_thread() {
    let d = tmp();
    let store = build(d.path());
    let t = api::chat_thread(&store, &Thread::Channel(0), 500).unwrap();
    assert_eq!(t["title"], "Public");
    let got: Vec<Value> = t["messages"].as_array().unwrap().iter().map(|m| json!([m["sender"], m["text"]])).collect();
    assert_eq!(got, vec![json!(["ZP69", "Great Google moogly!"]), json!([null, "no colon here"])]);
    let t = api::chat_thread(&store, &Thread::Dm("930d693c1a35".into()), 500).unwrap();
    assert_eq!(t["title"], "ZP69");
    assert_eq!(t["messages"][0]["text"], "Hey buddy");
}

#[test]
fn test_chat_api() {
    let d = tmp();
    drop(build(d.path()));
    let base = server(d.path().join("t.db"), None, None);
    assert_eq!(get(&base, "/api/chats").json["channels"][0]["name"], "Public");
    assert_eq!(get(&base, "/api/chat?channel=0").json["messages"][0]["sender"], "ZP69");
    assert_eq!(get(&base, "/api/chat?dm=930D693C1A35").json["title"], "ZP69");
    for bad in ["", "?channel=x", "?dm=12", "?channel=0;drop"] {
        assert_eq!(get(&base, &format!("/api/chat{bad}")).status, 400, "{bad}");
    }
}

#[test]
fn test_message_hops_decode_hash_size() {
    // Real case from the phone (2026-11-27): path-length byte 0x45 = 2-byte IDs, 5 hops.
    let mut f = vec![P::RESP_CHANNEL_MSG_V3, 0xE0, 0, 0, 0, 0x45, 0];
    f.extend(1u32.to_le_bytes());
    f.extend(b"A: hi");
    assert_eq!(P::parse_message(&f).unwrap().unwrap().hops, 5);
    let mut f = vec![P::RESP_CHANNEL_MSG_V3, 0, 0, 0, 0, 0xFF, 0];
    f.extend(1u32.to_le_bytes());
    f.extend(b"x");
    assert_eq!(P::parse_message(&f).unwrap().unwrap().hops, -1);
    assert!(P::path_hops(0x03) == 3 && P::path_hops(0x43) == 3);
    // rows stored with the raw byte before the fix are decoded when read
    let d = tmp();
    let store = store_at(d.path());
    store.set_channel(0, Some("Public"), Some("11"), true).unwrap();
    store.db.execute("INSERT INTO messages(received_at, kind, channel_idx, sender_ts, hops, text) VALUES (1, 'channel', 0, 1, 69, 'X: old')", []).unwrap();
    assert_eq!(api::chat_thread(&store, &Thread::Channel(0), 500).unwrap()["messages"][0]["hops"], 5);
}

#[test]
fn test_senders_link_to_nodes() {
    let d = tmp();
    let store = build(d.path());
    Handler::passive(&store).handle(&chan_msg(0, "Stranger: who is out there?"), Some(20.0)).unwrap();
    let t = api::chat_thread(&store, &Thread::Channel(0), 500).unwrap();
    let by = |sender: Value| -> Value {
        t["messages"].as_array().unwrap().iter().rev().find(|m| m["sender"] == sender).unwrap()["node"].clone()
    };
    let zp = by(json!("ZP69"));
    assert!(zp["key"].as_str().unwrap().starts_with("930d693c1a35") && zp["matches"] == 1);
    assert_eq!(zp["heard_live"], true);
    assert!(by(json!("Stranger")).is_null() && by(Value::Null).is_null()); // no node by that name; no name at all
    let t = api::chat_thread(&store, &Thread::Dm("930d693c1a35".into()), 500).unwrap();
    assert!(t["node"]["key"].as_str().unwrap().starts_with("930d693c1a35") && t["messages"][0]["node"] == t["node"]);
    assert!(api::chat_thread(&store, &Thread::Dm("aabbccddeeff".into()), 500).unwrap()["node"].is_null());
}
