//! Port of tests/test_contacts.py
mod common;
use common::*;

use meshcore_mapper::auth;
use meshcore_mapper::db::{self, RowExt};
use meshcore_mapper::listener::Handler;
use meshcore_mapper::protocol as P;
use meshcore_mapper::web::api;
use serde_json::{json, Value};

fn pc(c: CF) -> P::Contact {
    P::parse_contact(&contact_frame(c)).unwrap()
}

#[test]
fn test_parse_contact() {
    let c = pc(CF::default());
    assert_eq!(c.name, "Hill Rptr");
    assert_eq!(c.node_type, "repeater");
    assert_eq!(c.out_path_hex().as_deref(), Some("9b26,8867"));
    assert!((c.lat.unwrap() - 41.9).abs() < 1e-6 && (c.lon.unwrap() + 72.5).abs() < 1e-6);
    assert!(pc(CF { path: None, ..Default::default() }).out_path.is_none());
    assert_eq!(pc(CF { path: Some(vec![]), ..Default::default() }).out_path_hex().as_deref(), Some(""));
    assert_eq!(pc(CF { path: Some(vec![vec![0x9b]]), ..Default::default() }).out_path_hex().as_deref(), Some("9b"));
    assert!(pc(CF { lat: None, lon: None, ..Default::default() }).lat.is_none());
}

#[test]
fn test_import_contact_rules() {
    let d = tmp();
    let store = store_at(d.path());
    assert_eq!(store.import_contact(&pc(CF::default()), Some(NOW)).unwrap(), "new");
    let row = db::row(&store.db, "SELECT * FROM nodes", []).unwrap().unwrap();
    assert_eq!((row.s("name"), row.i("from_contacts"), row.s("contact_path"), row.i("receptions")),
               (Some("Hill Rptr"), Some(1), Some("9b26,8867"), Some(0)));
    assert_eq!(row.f("last_heard"), Some(NOW - 600.0));
    // same again: unchanged
    assert_eq!(store.import_contact(&pc(CF::default()), Some(NOW)).unwrap(), "unchanged");
    // a newer contact advert updates name/location
    let c = pc(CF { name: "Hill 2", last_advert: NOW as i64 - 60, lat: Some(42.0), ..Default::default() });
    assert_eq!(store.import_contact(&c, Some(NOW)).unwrap(), "updated");
    let row = db::row(&store.db, "SELECT name, lat FROM nodes", []).unwrap().unwrap();
    assert_eq!((row.s("name"), row.f("lat")), (Some("Hill 2"), Some(42.0)));
}

#[test]
fn test_contact_never_overwrites_newer_live_advert() {
    let d = tmp();
    let store = store_at(d.path());
    let mut h = Handler::passive(&store);
    let live = make_advert(Adv { pubkey: vec![0x42; 32], ts: NOW as u32 - 10, name: "Live name",
                                 latlon: Some((41.5, -72.0)), path: vec![], ..Default::default() });
    h.handle(&rx_frame(&live), Some(NOW - 10.0)).unwrap();
    let out = store.import_contact(&pc(CF { name: "Old name", last_advert: NOW as i64 - 600, ..Default::default() }), Some(NOW)).unwrap();
    assert_eq!(out, "unchanged");
    let row = db::row(&store.db, "SELECT * FROM nodes", []).unwrap().unwrap();
    assert_eq!((row.s("name"), row.f("lat"), row.i("from_contacts"), row.s("contact_path")),
               (Some("Live name"), Some(41.5), Some(1), Some("9b26,8867")));
}

#[test]
fn test_implausible_clock() {
    let d = tmp();
    let store = store_at(d.path());
    store.import_contact(&pc(CF { last_advert: 12345, ..Default::default() }), Some(NOW)).unwrap(); // node with a 1970 clock
    assert_eq!(scalar(&store, "SELECT last_heard FROM nodes").as_f64(), Some(NOW));
}

#[test]
fn test_import_job_flow() {
    let d = tmp();
    let store = store_at(d.path());
    let (_c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    let jid = store.queue_job("import_contacts", None, None, None).unwrap();
    assert_eq!(store.queue_job("import_contacts", None, None, None).unwrap(), jid); // no duplicates while one is waiting
    h.tick().unwrap();
    assert!(last(&sent) == P::get_contacts() && h.busy == Some("contacts"));
    let mut f = vec![P::RESP_CONTACTS_START];
    f.extend(2u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    h.handle(&contact_frame(CF::default()), None).unwrap();
    h.handle(&contact_frame(CF { pubkey: vec![0x43; 32], ntype: 1, name: "Someone", path: None, lat: None, lon: None,
                                 ..Default::default() }), None).unwrap();
    let mut f = vec![P::RESP_END_OF_CONTACTS];
    f.extend(0u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    let job = db::row(&store.db, "SELECT * FROM radio_jobs", []).unwrap().unwrap();
    assert!(job.s("status") == Some("done") && h.busy.is_none());
    let r: Value = serde_json::from_str(job.s("result").unwrap()).unwrap();
    assert_eq!(r, json!({"expected": 2, "contacts": 2, "new": 2, "updated": 0, "unchanged": 0, "with_location": 1, "errors": 0}));
    // stored exactly as Python's json.dumps writes it
    assert_eq!(job.s("result").unwrap(),
               "{\"expected\": 2, \"contacts\": 2, \"new\": 2, \"updated\": 0, \"unchanged\": 0, \"with_location\": 1, \"errors\": 0}");
}

#[test]
fn test_import_job_err_and_timeout() {
    let d = tmp();
    let store = store_at(d.path());
    let (c, now) = clock(NOW);
    let mut h = Handler::new(&store, Some(null_sender()), Some(now), None);
    store.queue_job("import_contacts", None, None, None).unwrap();
    h.tick().unwrap();
    h.handle(&[P::RESP_ERR, 1], None).unwrap();
    assert_eq!(s(&store, "SELECT status FROM radio_jobs"), "failed");
    store.queue_job("import_contacts", None, None, None).unwrap();
    c.set(c.get() + 2.0);
    h.tick().unwrap();
    let mut f = vec![P::RESP_CONTACTS_START];
    f.extend(300u32.to_le_bytes());
    h.handle(&f, None).unwrap();
    c.set(c.get() + 30.0); // radio goes quiet mid-list
    h.tick().unwrap();
    let row = db::row(&store.db, "SELECT status, error FROM radio_jobs ORDER BY id DESC", []).unwrap().unwrap();
    assert!(row.s("status") == Some("failed") && row.s("error").unwrap().contains("stopped answering"));
}

#[test]
fn test_replay_never_runs_jobs() {
    let d = tmp();
    let store = store_at(d.path());
    store.queue_job("import_contacts", None, None, None).unwrap();
    Handler::passive(&store).tick().unwrap();
    assert_eq!(s(&store, "SELECT status FROM radio_jobs"), "queued");
}

#[test]
fn test_map_uses_contact_route() {
    let d = tmp();
    let store = store_at(d.path());
    store.set_meta("home", "41.68,-72.94").unwrap();
    // repeater 9b26... heard live (direct), and a contact-only node routed through it
    let mut k = vec![0x9b, 0x26];
    k.extend([0u8; 30]);
    adv(&mut Handler::passive(&store), Adv { pubkey: k, name: "Near Rptr", latlon: Some((41.7, -72.9)), path: vec![], ..Default::default() });
    store.import_contact(&pc(CF { pubkey: vec![0x55; 32], ntype: 1, name: "Far", ..Default::default() }), Some(NOW)).unwrap();
    store.import_contact(&pc(CF { pubkey: vec![0x66; 32], ntype: 1, name: "NoRoute", path: None, ..Default::default() }), Some(NOW)).unwrap();
    let dd = api::map_data(&store).unwrap();
    let far = dd["nodes"].as_array().unwrap().iter().find(|n| n["name"] == "Far").unwrap();
    // radio-side-first 9b26,8867 -> origin-first 8867,9b26: the last hop is the repeater near home
    assert!(far["source"] == "contacts" && far["path"] == "8867,9b26" && far["min_hops"] == 2);
    assert_eq!(far["route"], json!(["#8867", "Near Rptr"]));
    let noroute = dd["nodes"].as_array().unwrap().iter().find(|n| n["name"] == "NoRoute").unwrap();
    assert!(noroute["route_known"] == false && noroute["path"] == "");
    let nr = api::node_routes(&store, &hex::encode([0x55u8; 32])).unwrap().unwrap();
    let src: Vec<Value> = nr["routes"].as_array().unwrap().iter().map(|r| r["source"].clone()).collect();
    assert_eq!(src, vec![json!("contacts")]);
    let st: Vec<Value> = nr["routes"][0]["hops"].as_array().unwrap().iter().map(|h| h["status"].clone()).collect();
    assert_eq!(st, vec![json!("unknown"), json!("located")]);
}

#[test]
fn test_settings_api_requires_login() {
    let d = tmp();
    {
        let st = store_at(d.path());
        st.set_meta("self_name", "ZingerC3").unwrap();
        st.set_channel(0, Some("Public"), Some("11"), true).unwrap();
    }
    let base = server(d.path().join("t.db"), None, None);
    assert_eq!(get(&base, "/api/settings").status, 401);
    assert_eq!(post(&base, "/api/radio/import-contacts", json!({}), None).status, 401);
    let r = post(&base, "/api/login", json!({"password": auth::DEFAULT_PASSWORD}), None);
    let c = r.cookie.unwrap().split(';').next().unwrap().to_string();
    assert_eq!(call(&base, "/api/settings", None, Some(&c), None, None).status, 403); // must change the default first
    assert_eq!(post(&base, "/api/radio/import-contacts", json!({}), Some(&c)).status, 403);
    post(&base, "/api/password", json!({"current": auth::DEFAULT_PASSWORD, "new": "a much better one"}), Some(&c));
    let s = call(&base, "/api/settings", None, Some(&c), None, None);
    assert!(s.status == 200 && s.json["last_import"].is_null() && s.json["nodes"]["total"] == 0);
    let j = post(&base, "/api/radio/import-contacts", json!({}), Some(&c));
    assert!(j.status == 200 && j.json["status"] == "queued");
    assert_eq!(post(&base, "/api/radio/import-contacts", json!({}), Some(&c)).json["id"], j.json["id"]);
    assert_eq!(call(&base, "/api/settings", None, Some(&c), None, None).json["last_import"]["status"], "queued");
    // cross-site POST still refused
    let h = vec![("Content-Type", "application/json")];
    assert_eq!(call(&base, "/api/radio/import-contacts", Some(json!({})), Some(&c), Some(h), None).status, 403);
}
