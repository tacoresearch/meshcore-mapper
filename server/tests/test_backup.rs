//! Port of tests/test_backup.py
mod common;
use common::*;

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use meshcore_mapper::backup::{backup_db, verify_db};
use meshcore_mapper::listener::Handler;
use meshcore_mapper::store::Store;

fn populated(path: &Path, n: u8) -> Store {
    let store = Store::open(path).unwrap();
    {
        let mut h = Handler::passive(&store);
        for i in 0..n {
            let name = format!("N{i}");
            adv(&mut h, Adv { pubkey: vec![i + 1; 32], name: &name, path: vec![], ..Default::default() });
        }
    }
    store
}

fn no_partials(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".partial"))
}

#[test]
fn test_backup_roundtrip() {
    for name in ["b.db", "b.db.gz"] {
        let d = tmp();
        drop(populated(&d.path().join("mesh.db"), 3));
        let out = d.path().join("out").join(name);
        let info = backup_db(&d.path().join("mesh.db"), &out).unwrap();
        assert_eq!(info["nodes"], 3);
        assert_eq!(info["packets"], 3);
        assert_eq!(verify_db(&out).unwrap()["nodes"], 3);
        assert!(no_partials(&d.path().join("out")));
    }
}

#[test]
fn test_backup_includes_uncheckpointed_wal() {
    // Rows still sitting in mesh.db-wal (writer connection open) must be in the backup.
    let d = tmp();
    let store = populated(&d.path().join("mesh.db"), 3);
    assert!(d.path().join("mesh.db-wal").exists());
    let info = backup_db(&d.path().join("mesh.db"), &d.path().join("b.db")).unwrap();
    drop(store);
    assert_eq!(info["nodes"], 3);
}

#[test]
fn test_backup_while_writing() {
    let d = tmp();
    let db = d.path().join("mesh.db");
    let store = populated(&db, 1);
    let stop = Arc::new(AtomicBool::new(false));
    let (db2, stop2) = (db.clone(), stop.clone());
    let t = std::thread::spawn(move || {
        let s = Store::open(&db2).unwrap();
        let mut h = Handler::passive(&s);
        let mut i: u32 = 10;
        while !stop2.load(Ordering::SeqCst) {
            let name = format!("W{i}");
            adv(&mut h, Adv { pubkey: vec![(i % 250 + 1) as u8; 32], ts: i, name: &name, path: vec![], ..Default::default() });
            i += 1;
        }
    });
    for k in 0..5 {
        let info = backup_db(&db, &d.path().join(format!("b{k}.db.gz"))).unwrap();
        assert!(info["nodes"].as_i64().unwrap() >= 1);
    }
    stop.store(true, Ordering::SeqCst);
    t.join().unwrap();
    drop(store);
}

#[test]
fn test_verify_rejects_bad_files() {
    let d = tmp();
    let p = d.path();
    std::fs::write(p.join("junk.db"), b"not a database at all".repeat(100)).unwrap();
    let e = verify_db(&p.join("junk.db")).unwrap_err();
    assert!(e.0.contains("not a SQLite database"), "{}", e.0);

    std::fs::write(p.join("junk.db.gz"), b"\x1f\x8b garbage").unwrap();
    let e = verify_db(&p.join("junk.db.gz")).unwrap_err();
    assert!(e.0.contains("gzip"), "{}", e.0);

    {
        let db = rusqlite::Connection::open(p.join("other.db")).unwrap();
        db.execute_batch("CREATE TABLE something (x)").unwrap();
    }
    let e = verify_db(&p.join("other.db")).unwrap_err();
    assert!(e.0.contains("missing tables"), "{}", e.0);

    drop(populated(&p.join("mesh.db"), 3));
    backup_db(&p.join("mesh.db"), &p.join("good.db.gz")).unwrap();
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(p.join("good.db.gz")).unwrap()).read_to_end(&mut raw).unwrap();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&raw[..raw.len() / 2]).unwrap();
    std::fs::write(p.join("truncated.db.gz"), enc.finish().unwrap()).unwrap();
    assert!(verify_db(&p.join("truncated.db.gz")).is_err());

    let e = backup_db(&p.join("missing.db"), &p.join("x.db")).unwrap_err();
    assert!(e.0.contains("not found"));
}

fn cli(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_meshcore-mapper")).args(args).env_remove("MESHCORE_MAPPER_DB").output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(),
     String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn test_cli_backup_does_not_create_db() {
    let d = tmp();
    let p = d.path();
    let s = |x: &str| p.join(x).to_string_lossy().into_owned();
    let (code, _, err) = cli(&["--db", &s("nope.db"), "backup", &s("b.db")]);
    assert_eq!(code, 1);
    assert!(err.starts_with("backup FAILED: database not found"), "{err}");
    assert!(!p.join("nope.db").exists());
    drop(populated(&p.join("mesh.db"), 3));
    let (code, out1, _) = cli(&["--db", &s("mesh.db"), "backup", &s("b.db.gz")]);
    assert_eq!(code, 0);
    let (code, out2, _) = cli(&["--db", &s("unused.db"), "verify", &s("b.db.gz")]);
    assert_eq!(code, 0);
    assert!(!p.join("unused.db").exists());
    assert!(out1.contains("nodes=3") && out2.contains("nodes=3"));
    // same text as Python: nodes=.. receptions=.. packets=.. messages=.. last_packet_at=.. [file=.. bytes=..]
    assert!(out2.starts_with("nodes=3 receptions=3 packets=3 messages=0 last_packet_at="), "{out2}");
    assert!(out1.contains(&format!(" file={} bytes=", s("b.db.gz"))), "{out1}");
    // the gzip is readable by gzip(1)/Python's gzip module (checked in the interop script too)
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(p.join("b.db.gz")).unwrap()).read_to_end(&mut raw).unwrap();
    assert!(raw.starts_with(b"SQLite format 3\0"));
}
