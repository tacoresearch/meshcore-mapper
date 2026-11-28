//! demo-db (tools/demo_db.py) and capture (tools/capture_raw.py), ported as subcommands.
mod common;
use common::*;

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::Result;
use meshcore_mapper::db::{self, RowExt};
use meshcore_mapper::link::Link;
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::Store;
use meshcore_mapper::tools::{capture, demo_db, demo_key};
use meshcore_mapper::web::api;

const DEMO_NOW: i64 = 1_800_000_000;

#[test]
fn test_demo_db_contents() {
    let d = tmp();
    let out = d.path().join("demo.db");
    std::fs::write(&out, b"old file is replaced").unwrap();
    let line = demo_db(&out, DEMO_NOW).unwrap();
    assert_eq!(line, format!("wrote {}: 20 demo nodes", out.display()));
    let store = Store::open(&out).unwrap();
    let n = |sql: &str| db::count(&store.db, sql, []).unwrap();
    assert_eq!(n("SELECT COUNT(*) FROM nodes"), 20);
    assert_eq!(n("SELECT COUNT(*) FROM nodes WHERE lat IS NOT NULL"), 17);
    assert_eq!(n("SELECT COUNT(*) FROM receptions"), 24);
    assert_eq!(n("SELECT COUNT(*) FROM packets"), 29);
    assert_eq!(n("SELECT COUNT(*) FROM messages"), 11);
    assert_eq!(n("SELECT COUNT(*) FROM messages WHERE kind = 'dm'"), 3);
    assert_eq!(n("SELECT COUNT(*) FROM packets WHERE channel_hash = '7a'"), 4);
    assert_eq!(store.get_meta("home").unwrap().as_deref(), Some("41.679614,-72.940745"));
    assert_eq!(store.get_meta("self_name").unwrap().as_deref(), Some("DEMO listener"));
    // the same keys as Python's random.seed(i); randrange(256) x 32
    let talcott = db::row(&store.db, "SELECT * FROM nodes WHERE name = 'DEMO Talcott Rptr'", []).unwrap().unwrap();
    assert_eq!(talcott.s("pubkey"), Some(hex::encode(demo_key(1)).as_str()));
    assert_eq!((talcott.i("min_hops"), talcott.f("last_heard")), (Some(0), Some((DEMO_NOW - 3600) as f64)));
    let ch = db::rows(&store.db, "SELECT idx, name, hash FROM channels ORDER BY idx", []).unwrap();
    assert_eq!(ch.iter().map(|r| (r.i("idx").unwrap(), r.s("name").unwrap().to_string(), r.s("hash").unwrap().to_string())).collect::<Vec<_>>(),
               vec![(0, "Public".to_string(), "11".to_string()), (1, "DEMO Hikers".to_string(), hex::encode(sha2_first(&[0x42; 16])))]);
    // routes: the Keene base is heard via an ID that never advertised; Portsmouth over two routes
    let keene = hex::encode(demo_key(101));
    let nr = api::node_routes(&store, &keene).unwrap().unwrap();
    let st: Vec<String> = nr["routes"][0]["hops"].as_array().unwrap().iter().map(|h| h["status"].as_str().unwrap().to_string()).collect();
    assert_eq!(st, vec!["located", "unknown", "located", "located"]);
    assert_eq!(api::node_routes(&store, &hex::encode(demo_key(100))).unwrap().unwrap()["routes"].as_array().unwrap().len(), 2);
    let chats = api::chats(&store).unwrap();
    assert_eq!(chats["channels"][0]["messages"], 6);
    assert_eq!(chats["encrypted"][0]["hash"], "7a");
    assert_eq!(chats["dms"][0]["name"], "DEMO Keene base");
}

fn sha2_first(b: &[u8]) -> [u8; 1] {
    use sha2::Digest;
    [sha2::Sha256::digest(b)[0]]
}

#[test]
fn test_demo_db_cli() {
    let d = tmp();
    let out = d.path().join("x").join("demo.db");
    let r = std::process::Command::new(env!("CARGO_BIN_EXE_meshcore-mapper"))
        .args(["demo-db", out.to_str().unwrap()]).output().unwrap();
    assert!(r.status.success());
    assert_eq!(String::from_utf8_lossy(&r.stdout), format!("wrote {}: 20 demo nodes\n", out.display()));
    assert!(r.stderr.is_empty(), "no log lines: {}", String::from_utf8_lossy(&r.stderr));
}

struct Mock {
    inbox: VecDeque<Vec<Vec<u8>>>,
    sent: Vec<Vec<u8>>,
}

impl Link for Mock {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.sent.push(frame.to_vec());
        Ok(())
    }
    fn poll(&mut self) -> Result<Vec<Vec<u8>>> {
        std::thread::sleep(Duration::from_millis(5));
        Ok(self.inbox.pop_front().unwrap_or_default())
    }
    fn close(&mut self) {}
}

#[test]
fn test_capture_then_replay() {
    let d = tmp();
    let out = d.path().join("cap.jsonl");
    std::fs::write(&out, "").unwrap();
    let advert = rx_frame(&make_advert(Adv::default()));
    let msg = {
        let mut f = vec![P::RESP_CHANNEL_MSG_V3, 44, 0, 0, 0, 0xFF, 0];
        f.extend(100u32.to_le_bytes());
        f.extend("ZP69: hi".as_bytes());
        f
    };
    let mut link = Mock { inbox: VecDeque::from(vec![vec![advert.clone()], vec![], vec![msg.clone(), advert.clone()]]), sent: vec![] };
    let n = capture(&mut link, &out, Duration::from_millis(300), &|| 1764150000.25, &|| false).unwrap();
    assert_eq!(n, 3);
    assert_eq!(link.sent, vec![P::app_start_named("mapper-capture")]);
    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], format!("{{\"t\": 1764150000.25, \"hex\": \"{}\"}}", hex::encode(&advert)));
    // appended, not overwritten
    let n2 = capture(&mut Mock { inbox: VecDeque::from(vec![vec![msg]]), sent: vec![] }, &out, Duration::from_millis(50),
                     &|| 1764150001.0, &|| false).unwrap();
    assert_eq!(n2, 1);
    let text = std::fs::read_to_string(&out).unwrap();
    // and `replay` reads it
    let store = store_at(d.path());
    let stats = meshcore_mapper::listener::replay(text.lines().map(|s| s.to_string()), &store).unwrap();
    assert_eq!(meshcore_mapper::pyfmt::py_repr(&stats), "{'packets': 2, 'adverts': 2, 'messages': 2, 'decode_errors': 0, 'sent': 0}");
}
