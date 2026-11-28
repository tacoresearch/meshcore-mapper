//! Port of tests/test_advert.py: send advert, zero hop or flood.
mod common;
use common::*;

use meshcore_mapper::auth::{self, AuthFail};
use meshcore_mapper::db::{self, RowExt};
use meshcore_mapper::listener::Handler;
use meshcore_mapper::protocol as P;
use meshcore_mapper::web::api;
use rusqlite::params;
use serde_json::json;

#[test]
fn test_advert_frames() {
    assert_eq!(&P::send_self_advert(false)[3..], &[0x07, 0]);
    assert_eq!(&P::send_self_advert(true)[3..], &[0x07, 1]);
}

#[test]
fn test_advert_job() {
    let d = tmp();
    let store = store_at(d.path());
    let (c, now) = clock(NOW);
    let (sent, send) = sender();
    let mut h = Handler::new(&store, Some(send), Some(now), None);
    store.queue_job("advert", None, None, Some(&json!({"flood": true}))).unwrap();
    h.tick().unwrap();
    assert_eq!(h.busy, Some("advert"));
    assert_eq!(&last(&sent)[3..], &[0x07, 1]);
    h.handle(&[P::RESP_OK], None).unwrap();
    let job = db::row(&store.db, "SELECT * FROM radio_jobs", []).unwrap().unwrap();
    assert!(job.s("status") == Some("done") && h.busy.is_none());
    assert_eq!(api::advert_job_view(&job).unwrap()["flood"], true);
    // refused, and a radio that never answers
    store.queue_job("advert", None, None, Some(&json!({"flood": false}))).unwrap();
    c.set(c.get() + 1.0);
    h.tick().unwrap();
    h.handle(&[P::RESP_ERR, 6], None).unwrap();
    assert_eq!(s(&store, "SELECT status FROM radio_jobs ORDER BY id DESC"), "failed");
    store.queue_job("advert", None, None, Some(&json!({"flood": false}))).unwrap();
    c.set(c.get() + 1.0);
    h.tick().unwrap();
    c.set(c.get() + 20.0);
    h.tick().unwrap();
    let row = db::row(&store.db, "SELECT status, error FROM radio_jobs ORDER BY id DESC", []).unwrap().unwrap();
    assert!(row.s("status") == Some("failed") && row.s("error").unwrap().contains("did not answer"));
}

#[test]
fn test_advert_limits() {
    let d = tmp();
    let store = store_at(d.path());
    store.db.execute("INSERT INTO radio_jobs(kind, created_at, args) VALUES ('advert', ?, ?)",
                     params![NOW - 60.0, "{\"flood\": true}"]).unwrap();
    assert_eq!(api::queue_advert_at(&store, false, "t", NOW).unwrap()["kind"], "advert"); // zero hop: 60 s > 30 s
    store.db.execute("UPDATE radio_jobs SET created_at = ? WHERE id = 2", [NOW - 40.0]).unwrap();
    match api::queue_advert_at(&store, true, "t", NOW) {
        Err(AuthFail::Api(e)) => assert!(e.status == 429 && e.message.contains("minutes")),
        other => panic!("flood should be limited: {other:?}"),
    }
}

#[test]
fn test_advert_api() {
    let d = tmp();
    {
        let st = store_at(d.path());
        st.set_meta("self_name", "ZingerC3").unwrap();
        st.set_channel(0, Some("Public"), Some("11"), true).unwrap();
    }
    let base = server(d.path().join("t.db"), None, None);
    assert_eq!(post(&base, "/api/radio/advert", json!({"flood": false}), None).status, 401);
    let r = post(&base, "/api/login", json!({"password": auth::DEFAULT_PASSWORD}), None);
    let c = r.cookie.unwrap().split(';').next().unwrap().to_string();
    assert_eq!(post(&base, "/api/radio/advert", json!({"flood": false}), Some(&c)).status, 403); // default password
    post(&base, "/api/password", json!({"current": auth::DEFAULT_PASSWORD, "new": "a much better one"}), Some(&c));
    assert_eq!(post(&base, "/api/radio/advert", json!({"flood": "yes"}), Some(&c)).status, 400);
    let r = post(&base, "/api/radio/advert", json!({"flood": true}), Some(&c));
    assert!(r.status == 200 && r.json["flood"] == true);
    assert_eq!(post(&base, "/api/radio/advert", json!({"flood": false}), Some(&c)).status, 429);
    let j = call(&base, &format!("/api/radio/job?id={}", r.json["id"]), None, Some(&c), None, None);
    assert!(j.status == 200 && j.json["kind"] == "advert" && j.json["status"] == "queued" && j.json["flood"] == true);
}
