"""Send advert: zero hop (radios in direct range) or flood (the whole mesh)."""

import json

from meshcore_mapper import auth
from meshcore_mapper import protocol as P
from meshcore_mapper import web
from meshcore_mapper.listener import Handler
from meshcore_mapper.store import Store

from test_send import Clock, call, server  # noqa: F401

NOW = 1_800_000_000.0


def test_advert_frames():
    assert P.send_self_advert(False)[3:] == bytes([0x07, 0])
    assert P.send_self_advert(True)[3:] == bytes([0x07, 1])


def test_advert_job(tmp_path):
    store = Store(tmp_path / "t.db")
    clock = Clock(NOW)
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    store.queue_job("advert", args={"flood": True})
    h.tick()
    assert h.busy == "advert" and sent[-1][3:] == bytes([0x07, 1])
    h.handle(bytes([P.RESP_OK]))
    job = store.db.execute("SELECT * FROM radio_jobs").fetchone()
    assert job["status"] == "done" and h.busy is None
    assert web.advert_job_view(job)["flood"] is True
    # refused, and a radio that never answers
    store.queue_job("advert", args={"flood": False})
    clock.t += 1
    h.tick()
    h.handle(bytes([P.RESP_ERR, 6]))
    assert store.db.execute("SELECT status FROM radio_jobs ORDER BY id DESC").fetchone()[0] == "failed"
    store.queue_job("advert", args={"flood": False})
    clock.t += 1
    h.tick()
    clock.t += 20
    h.tick()
    row = store.db.execute("SELECT status, error FROM radio_jobs ORDER BY id DESC").fetchone()
    assert row[0] == "failed" and "did not answer" in row[1]


def test_advert_limits(tmp_path):
    store = Store(tmp_path / "t.db")
    store.db.execute("INSERT INTO radio_jobs(kind, created_at, args) VALUES ('advert', ?, ?)",
                     (NOW - 60, json.dumps({"flood": True})))
    store.db.commit()
    web.time.time = lambda: NOW  # noqa: E731 (restored below)
    try:
        assert web.queue_advert(store, False, "t")["kind"] == "advert"  # zero hop: 60 s > 30 s
        store.db.execute("UPDATE radio_jobs SET created_at = ? WHERE id = 2", (NOW - 40,))
        try:
            web.queue_advert(store, True, "t")  # flood 60 s after the last flood
            raise AssertionError("flood should be limited")
        except web.SendError as e:
            assert e.status == 429 and "minutes" in str(e)
    finally:
        import time
        web.time.time = time.time


def test_advert_api(server):  # noqa: F811
    base, db = server
    assert call(base, "/api/radio/advert", {"flood": False})[0] == 401
    st, body, cookie = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD})
    c = cookie.split(";")[0]
    assert call(base, "/api/radio/advert", {"flood": False}, cookie=c)[0] == 403  # default password
    call(base, "/api/password", {"current": auth.DEFAULT_PASSWORD, "new": "a much better one"}, cookie=c)
    assert call(base, "/api/radio/advert", {"flood": "yes"}, cookie=c)[0] == 400
    st, r, _ = call(base, "/api/radio/advert", {"flood": True}, cookie=c)
    assert st == 200 and r["flood"] is True
    assert call(base, "/api/radio/advert", {"flood": False}, cookie=c)[0] == 429
    st, j, _ = call(base, f"/api/radio/job?id={r['id']}", cookie=c)
    assert st == 200 and j["kind"] == "advert" and j["status"] == "queued" and j["flood"] is True
