//! Port of tests/test_web.py, plus checks of the static/tiles serving that replaces Caddy.
mod common;
use common::*;

use meshcore_mapper::listener::Handler;
use meshcore_mapper::store::Store;
use meshcore_mapper::web::api;
use serde_json::{json, Value};

const HOME: (f64, f64) = (41.68, -72.94);

fn key(first: u8, rest: u8) -> Vec<u8> {
    let mut k = vec![first];
    k.extend([rest; 31]);
    k
}

fn build(dir: &std::path::Path) -> Store {
    let store = store_at(dir);
    store.set_meta("home", &format!("{},{}", HOME.0, HOME.1)).unwrap();
    {
        let mut h = Handler::passive(&store);
        // repeater with hash 0xaa, located; heard direct
        adv(&mut h, Adv { pubkey: key(0xaa, 0), name: "Hill", latlon: Some((41.80, -72.80)), path: vec![], ..Default::default() });
        // two repeaters sharing hash 0xbb: ambiguous
        adv(&mut h, Adv { pubkey: key(0xbb, 1), name: "B1", latlon: Some((42.0, -72.0)), path: vec![], ..Default::default() });
        adv(&mut h, Adv { pubkey: key(0xbb, 2), name: "B2", latlon: Some((42.1, -72.1)), path: vec![], ..Default::default() });
        // far chat node via bb -> aa
        adv(&mut h, Adv { pubkey: vec![0x10; 32], node_type: 1, name: "<b>Far</b>", latlon: Some((43.0, -70.8)),
                          path: vec![vec![0xbb], vec![0xaa]], ..Default::default() });
        // node without location
        adv(&mut h, Adv { pubkey: vec![0x20; 32], node_type: 1, name: "NoGPS", latlon: None, path: vec![vec![0xaa]], ..Default::default() });
    }
    store
}

#[test]
fn test_map_data() {
    let d = tmp();
    let dd = api::map_data(&build(d.path())).unwrap();
    assert_eq!(dd["home"], json!({"lat": HOME.0, "lon": HOME.1}));
    let far = dd["nodes"].as_array().unwrap().iter().find(|n| n["name"] == "<b>Far</b>").unwrap();
    assert_eq!(far["route"], json!(["B1|B2", "Hill"]));
    // ambiguous hop skipped: node -> Hill -> home, flagged incomplete
    assert_eq!(far["route_coords"], json!([[-70.8, 43.0], [-72.8, 41.8], [HOME.1, HOME.0]]));
    assert_eq!(far["route_complete"], false);
    assert!(far["miles"].as_f64().unwrap() > 100.0 && ["ENE", "NE", "E"].contains(&far["dir"].as_str().unwrap()));
    let unl: Vec<Value> = dd["unlocated"].as_array().unwrap().iter().map(|n| n["name"].clone()).collect();
    assert_eq!(unl, vec![json!("NoGPS")]);
    // links: Hill->home counted at least twice
    let hill_home = dd["links"].as_array().unwrap().iter().find(|l| {
        let (a, b) = (l["a"].clone(), l["b"].clone());
        (a == json!([-72.8, 41.8]) && b == json!([HOME.1, HOME.0])) || (b == json!([-72.8, 41.8]) && a == json!([HOME.1, HOME.0]))
    }).unwrap();
    assert!(hill_home["count"].as_i64().unwrap() >= 2);
}

#[test]
fn test_node_routes_hop_status() {
    let d = tmp();
    let store = build(d.path());
    {
        let mut h = Handler::passive(&store);
        // a repeater that shares no location (hash 0xcc)
        adv(&mut h, Adv { pubkey: key(0xcc, 0), name: "Hidden", latlon: None, path: vec![], ..Default::default() });
        // Far again, a second (later) advert over a longer route: dd (never heard) -> cc (no location) -> aa
        adv(&mut h, Adv { pubkey: vec![0x10; 32], ts: 1_764_150_100, node_type: 1, name: "<b>Far</b>", latlon: Some((43.0, -70.8)),
                          path: vec![vec![0xdd], vec![0xcc], vec![0xaa]], ..Default::default() });
    }
    let dd = api::node_routes(&store, &hex::encode([0x10u8; 32])).unwrap().unwrap();
    assert!(dd["node"]["miles"].as_f64().unwrap() > 100.0);
    let lens: Vec<usize> = dd["routes"].as_array().unwrap().iter().map(|r| r["hops"].as_array().unwrap().len()).collect();
    assert_eq!(lens, vec![2, 3]); // fewest hops first
    let (short, long) = (&dd["routes"][0], &dd["routes"][1]);
    let st = |r: &Value| r["hops"].as_array().unwrap().iter().map(|x| x["status"].clone()).collect::<Vec<_>>();
    assert_eq!(st(short), vec![json!("ambiguous"), json!("located")]);
    let mut names: Vec<String> = short["hops"][0]["names"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    names.sort();
    assert_eq!(names, vec!["B1", "B2"]);
    assert_eq!(st(long), vec![json!("unknown"), json!("no-location"), json!("located")]);
    assert!(long["hops"][1]["names"] == json!(["Hidden"]) && long["hops"][1]["lat"].is_null());
    assert_eq!(long["hops"][2]["lat"], json!(41.80));
    assert!(api::node_routes(&store, &"00".repeat(32)).unwrap().is_none());
}

#[test]
fn test_http_api_and_range() {
    let d = tmp();
    drop(build(d.path()));
    let tiles = d.path().join("tiles");
    std::fs::create_dir(&tiles).unwrap();
    let data: Vec<u8> = (0..4).flat_map(|_| 0u8..=255).collect();
    std::fs::write(tiles.join("basemap.pmtiles"), &data).unwrap();
    let base = server(d.path().join("t.db"), None, Some(tiles));
    assert_eq!(get(&base, "/api/map").json["stats"]["nodes"], 5);
    let nd = get(&base, &format!("/api/node?key={}", "10".repeat(32))).json;
    assert!(nd["node"]["name"] == "<b>Far</b>" && nd["routes"].as_array().unwrap().len() == 1);
    for (bad, code) in [("zz".to_string(), 400), ("00".repeat(32), 404)] {
        assert_eq!(get(&base, &format!("/api/node?key={bad}")).status, code);
    }
    let r = ureq::get(&format!("{base}/tiles/basemap.pmtiles")).set("Range", "bytes=10-19").call().unwrap();
    assert_eq!(r.status(), 206);
    assert_eq!(r.header("Content-Range"), Some("bytes 10-19/1024"));
    assert_eq!(r.header("Cache-Control"), Some("public, max-age=86400"));
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut r.into_reader(), &mut body).unwrap();
    assert_eq!(body, (10u8..20).collect::<Vec<_>>());
    for bad in ["/tiles/../t.db", "/tiles/%2e%2e/t.db", "/tiles/..%2ft.db", "/tiles/..%5ct.db"] {
        let st = get(&base, bad).status;
        assert!(st == 403 || st == 404, "path traversal allowed: {bad} ({st})");
    }
}

#[test]
fn test_static_site_like_caddy() {
    let d = tmp();
    drop(build(d.path()));
    let web = d.path().join("web");
    std::fs::create_dir(&web).unwrap();
    let page = "<!doctype html><title>map</title>".repeat(100);
    std::fs::write(web.join("index.html"), &page).unwrap();
    std::fs::write(web.join("app.wasm"), b"\0asm\x01\0\0\0").unwrap();
    let base = server(d.path().join("t.db"), Some(web), Some(d.path().join("no-such-tiles")));
    let r = ureq::get(&format!("{base}/")).call().unwrap();
    assert_eq!(r.header("Cache-Control"), Some("no-cache"));
    assert_eq!(r.into_string().unwrap(), page);
    let r = ureq::get(&format!("{base}/index.html")).set("Accept-Encoding", "gzip").call().unwrap();
    assert_eq!(r.header("Content-Encoding"), Some("gzip"));
    let r = ureq::get(&format!("{base}/app.wasm")).call().unwrap();
    assert_eq!(r.header("Content-Type"), Some("application/wasm"));
    // API still answers; unknown API paths and missing tiles are 404
    assert_eq!(get(&base, "/api/health").json, json!({"ok": true}));
    assert_eq!(get(&base, "/api/nope").status, 404);
    assert_eq!(get(&base, "/tiles/x.pmtiles").status, 404);
    assert_eq!(get(&base, "/missing.js").status, 404);
}
