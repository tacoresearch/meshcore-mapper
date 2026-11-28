//! Port of tests/test_decode.py
mod common;
use common::*;

use meshcore_mapper::db::RowExt;
use meshcore_mapper::listener::Handler;
use meshcore_mapper::packets::decode_packet;
use meshcore_mapper::protocol as P;
use meshcore_mapper::report::resolve_path;

// Real packets heard by ZingerC3 from ZP69 (2026-11-26)
const REAL_TXT_MSG: &str = "090015931169B2E621D77FF77C350369FB0D7387027D";
const REAL_PATH: &str = "220015931015D55249A3BAE286D43B15D750513F5517";

#[test]
fn test_real_txt_msg() {
    let pkt = decode_packet(&unhex(REAL_TXT_MSG)).unwrap();
    assert_eq!(pkt.route_name(), "flood");
    assert_eq!(pkt.payload_name(), "txt_msg");
    assert_eq!(pkt.hops(), 0);
    // dest hash 0x15 (ZingerC3), src hash 0x93 (ZP69)
    assert_eq!(&pkt.payload[..2], &[0x15, 0x93]);
}

#[test]
fn test_real_path_packet() {
    let pkt = decode_packet(&unhex(REAL_PATH)).unwrap();
    assert_eq!(pkt.route_name(), "direct");
    assert_eq!(pkt.payload_name(), "path");
}

#[test]
fn test_advert_with_path() {
    let pkt = decode_packet(&make_advert(Adv::default())).unwrap();
    assert!(pkt.is_flood() && pkt.hops() == 2 && pkt.path_hex() == "aa,bb");
    let a = pkt.advert.unwrap();
    assert_eq!(a.node_type, "repeater");
    assert_eq!(a.name.as_deref(), Some("Test Rptr"));
    assert!((a.lat.unwrap() - 41.7658).abs() < 1e-9 && (a.lon.unwrap() + 72.6734).abs() < 1e-9);
}

#[test]
fn test_multibyte_path_hashes() {
    let mut raw = make_advert(Adv { path: vec![vec![0xaa, 0x01], vec![0xbb, 0x02]], ..Default::default() });
    raw[1] = (1 << 6) | 2; // hash size 2, 2 hops
    let pkt = decode_packet(&raw).unwrap();
    assert!(pkt.hash_size == 2 && pkt.path_hex() == "aa01,bb02");
    assert_eq!(pkt.advert.unwrap().name.as_deref(), Some("Test Rptr"));
}

#[test]
fn test_truncated_raises() {
    assert!(decode_packet(&[0x11, 0x05, 0xAA]).is_err());
}

#[test]
fn test_zero_location_means_unset() {
    let pkt = decode_packet(&make_advert(Adv { latlon: Some((0.0, 0.0)), ..Default::default() })).unwrap();
    assert!(pkt.advert.unwrap().lat.is_none());
}

#[test]
fn test_rx_log_negative_snr() {
    let mut f = vec![0x88, 0xCA, 0xB0];
    f.extend(unhex(REAL_TXT_MSG));
    let rx = P::parse_rx_log(&f).unwrap();
    assert_eq!(rx.snr, -13.5);
    assert_eq!(rx.rssi, -80);
}

#[test]
fn test_frame_reader_split_and_garbage() {
    let mut r = P::FrameReader::new();
    let mut data = b"xx>".to_vec();
    data.extend(3u16.to_le_bytes());
    data.extend(b"abc>");
    data.extend(1u16.to_le_bytes());
    assert_eq!(r.feed(&data), vec![b"abc".to_vec()]);
    assert_eq!(r.feed(b"z"), vec![b"z".to_vec()]);
}

#[test]
fn test_handler_stores_routes() {
    let d = tmp();
    let store = store_at(d.path());
    let mut h = Handler::passive(&store);
    let mut rk = vec![0xaa];
    rk.extend([0u8; 31]);
    let rpt = make_advert(Adv { pubkey: rk, name: "Hill Rptr", path: vec![], latlon: None, ..Default::default() });
    h.handle(&rx_frame(&rpt), Some(1000.0)).unwrap();
    let far = make_advert(Adv { path: vec![vec![0xaa], vec![0xcc]], ..Default::default() });
    h.handle(&rx_frame(&far), Some(1001.0)).unwrap();
    h.handle(&rx_frame(&far), Some(1002.0)).unwrap(); // same advert via the same route: one reception
    h.handle(&rx_frame(&make_advert(Adv { path: vec![vec![0xdd]], ..Default::default() })), Some(1003.0)).unwrap();
    h.handle(&rx_frame(&unhex(REAL_TXT_MSG)), Some(1004.0)).unwrap();

    let node = meshcore_mapper::db::row(&store.db, "SELECT * FROM nodes WHERE name='Test Rptr'", []).unwrap().unwrap();
    assert_eq!(node.i("receptions"), Some(2));
    assert_eq!(node.i("min_hops"), Some(1));
    assert_eq!(s(&store, "SELECT COUNT(*) FROM packets"), "5");
    assert_eq!(resolve_path(&store, "aa,cc").unwrap(), "Hill Rptr -> #cc");
}

#[test]
fn test_older_advert_does_not_overwrite() {
    let d = tmp();
    let store = store_at(d.path());
    let mut h = Handler::passive(&store);
    adv(&mut h, Adv { ts: 200, name: "New", ..Default::default() });
    adv(&mut h, Adv { ts: 100, name: "Old", ..Default::default() });
    assert_eq!(s(&store, "SELECT name FROM nodes"), "New");
}

#[test]
fn test_dm_message_and_sync() {
    let d = tmp();
    let store = store_at(d.path());
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), None, None);
    h.handle(&[P::PUSH_MSG_WAITING], None).unwrap();
    assert_eq!(sent.borrow().len(), 1);
    let mut dm = vec![0x10, 49, 0, 0];
    dm.extend(unhex("930d693c1a35"));
    dm.extend([0, 0]);
    dm.extend(5u32.to_le_bytes());
    dm.extend(b"Hey buddy");
    h.handle(&dm, None).unwrap();
    assert_eq!(sent.borrow().len(), 2); // asked for the next one
    h.handle(&[P::RESP_NO_MORE_MESSAGES], None).unwrap();
    let row = meshcore_mapper::db::row(&store.db, "SELECT * FROM messages", []).unwrap().unwrap();
    assert_eq!(row.s("text"), Some("Hey buddy"));
    assert_eq!(row.s("sender_prefix"), Some("930d693c1a35"));
    assert_eq!(row.f("snr"), Some(12.25));
}
