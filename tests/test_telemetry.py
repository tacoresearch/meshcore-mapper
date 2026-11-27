"""Own-radio telemetry: CayenneLPP parsing, the 10-minute poll, history API."""

import json
import struct
import urllib.request

import pytest

from meshcore_mapper import auth
from meshcore_mapper import protocol as P
from meshcore_mapper import web
from meshcore_mapper.listener import TELEMETRY_FIRST_DELAY, TELEMETRY_INTERVAL, Handler
from meshcore_mapper.store import Store

from test_send import Clock, call, server  # noqa: F401

NOW = 1_800_000_000.0
SELF = bytes.fromhex("930d693c1a35")


def lpp(ch, typ, raw):
    return bytes([ch, typ]) + raw


# What the MeshCore app showed for ZP69 on 2026-11-27: battery 4.10 V, chip 17.7 °C (channel 1);
# 17.7 °C, 46.5 %, 980.8 hPa, analog 3.0, generic 100, altitude 273 m (channel 2).
ZP69_LPP = (
    lpp(1, 116, (410).to_bytes(2, "big")) + lpp(1, 103, (177).to_bytes(2, "big"))
    + lpp(2, 103, (177).to_bytes(2, "big")) + lpp(2, 104, bytes([93])) + lpp(2, 115, (9808).to_bytes(2, "big"))
    + lpp(2, 2, (300).to_bytes(2, "big")) + lpp(2, 100, (100).to_bytes(4, "big")) + lpp(2, 121, (273).to_bytes(2, "big"))
)


def telemetry_push(payload, prefix=SELF):
    return bytes([P.PUSH_TELEMETRY_RESPONSE, 0]) + prefix + payload


def test_frames():
    assert P.request_self_telemetry()[3:] == bytes([0x27, 0, 0, 0])
    assert P.get_battery()[3:] == bytes([0x14])
    b = P.parse_battery(bytes([0x0C]) + struct.pack("<HII", 4100, 74, 100))
    assert (b.millivolts, b.storage_used_kb, b.storage_total_kb) == (4100, 74, 100)
    assert P.parse_battery(bytes([0x0C]) + struct.pack("<H", 3900)).storage_total_kb is None


def test_parse_zp69_values():
    t = P.parse_telemetry(telemetry_push(ZP69_LPP))
    got = [(r.channel, r.metric, r.value) for r in t.readings]
    assert got == [(1, "voltage", 4.1), (1, "temperature", 17.7), (2, "temperature", 17.7), (2, "humidity", 46.5),
                   (2, "pressure", 980.8), (2, "analog_input", 3.0), (2, "generic", 100), (2, "altitude", 273)]
    assert t.prefix == SELF


def test_parse_signed_gps_and_unknown():
    neg = lpp(3, 103, (-55 & 0xFFFF).to_bytes(2, "big"))  # -5.5 °C
    gps = lpp(1, 136, bytes(9))
    acc = lpp(4, 113, (1000).to_bytes(2, "big") + (-500 & 0xFFFF).to_bytes(2, "big") + bytes(2))
    t = P.parse_telemetry(telemetry_push(neg + gps + acc + lpp(5, 250, b"\x01\x02") + lpp(6, 104, b"\x10")))
    assert [(r.channel, r.metric, r.value) for r in t.readings] == [
        (3, "temperature", -5.5), (4, "accelerometer_x", 1.0), (4, "accelerometer_y", -0.5), (4, "accelerometer_z", 0)]
    # GPS is never kept; parsing stops at the unknown type 250 (its size is unknown)


def poll(h, clock, store):
    h.tick()
    assert h.busy == "telemetry"
    h.handle(telemetry_push(ZP69_LPP))
    assert h.busy == "battery"
    h.handle(bytes([0x0C]) + struct.pack("<HII", 4100, 74, 100))
    assert h.busy is None


def test_poll_cycle(tmp_path):
    store = Store(tmp_path / "t.db")
    store.set_meta("self_pubkey", SELF.hex() + "00" * 26)
    clock = Clock(NOW)
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    h.tick()
    assert h.busy is None  # nothing in the first minute (start-up work goes first)
    clock.t += TELEMETRY_FIRST_DELAY
    poll(h, clock, store)
    rows = store.db.execute("SELECT channel, metric, value, at FROM telemetry ORDER BY id").fetchall()
    assert len(rows) == 9 and {r["at"] for r in rows} == {clock.t}
    assert (rows[-1]["channel"], rows[-1]["metric"], rows[-1]["value"]) == (0, "storage_used", 74.0)
    clock.t += 30
    h.tick()
    assert h.busy is None  # not due yet
    clock.t += TELEMETRY_INTERVAL
    poll(h, clock, store)
    assert store.db.execute("SELECT COUNT(DISTINCT at) FROM telemetry").fetchone()[0] == 2


def test_refused_and_job(tmp_path):
    store = Store(tmp_path / "t.db")
    clock = Clock(NOW)
    h = Handler(store, send=lambda f: None, now=clock)
    jid = store.queue_job("telemetry")
    h.tick()
    assert h.busy == "telemetry"
    h.handle(bytes([P.RESP_ERR, 1]))
    row = store.db.execute("SELECT status, error FROM radio_jobs WHERE id = ?", (jid,)).fetchone()
    assert row[0] == "failed" and "refused" in row[1] and h.busy is None


def test_history(tmp_path):
    store = Store(tmp_path / "t.db")
    store.set_meta("self_pubkey", SELF.hex() + "00" * 26)
    for i in range(48):  # 8 hours, every 10 minutes
        store.record_telemetry(SELF.hex(), [(1, "voltage", "V", 4.0 + i / 100), (2, "humidity", "%", 50)],
                               NOW - (47 - i) * 600)
    store.record_telemetry("aaaaaaaaaaaa", [(1, "voltage", "V", 3.3)], NOW)  # someone else: not shown
    d = web.telemetry_data(store, "1h", now=NOW)
    volt = next(s for s in d["series"] if s["metric"] == "voltage")
    assert len(volt["points"]) == 7 and volt["latest"]["value"] == pytest.approx(4.47)  # both ends of the hour
    assert len(d["readings"]) == 30 and d["readings"][0]["at"] == NOW
    d = web.telemetry_data(store, "all", now=NOW)
    assert len(next(s for s in d["series"] if s["metric"] == "humidity")["points"]) == 48
    assert d["first_at"] == NOW - 47 * 600


def test_api(server):  # noqa: F811
    base, db = server
    d = json.load(urllib.request.urlopen(base + "/api/telemetry?range=1w"))
    assert d["range"] == "1w" and d["series"] == []
    try:
        urllib.request.urlopen(base + "/api/telemetry?range=5y")
        raise AssertionError("bad range accepted")
    except urllib.error.HTTPError as e:
        assert e.code == 400
    assert call(base, "/api/radio/telemetry", {})[0] == 401
    st, body, cookie = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD})
    c = cookie.split(";")[0]
    call(base, "/api/password", {"current": auth.DEFAULT_PASSWORD, "new": "a much better one"}, cookie=c)
    st, r, _ = call(base, "/api/radio/telemetry", {}, cookie=c)
    assert st == 200 and r["kind"] == "telemetry"
    assert call(base, "/api/radio/telemetry", {}, cookie=c)[0] == 429
    st, j, _ = call(base, f"/api/radio/job?id={r['id']}", cookie=c)
    assert st == 200 and j["status"] == "queued"


# ------------------------------------------------------------------ other nodes

from test_decode import make_advert, rx_frame  # noqa: E402

ZING = bytes.fromhex("5a1b2c3d4e5f") + bytes(26)


def remote_store(tmp_path):
    store = Store(tmp_path / "t.db")
    store.set_meta("self_pubkey", SELF.hex() + "00" * 26)
    Handler(store).handle(rx_frame(make_advert(pubkey=ZING, name="ZingerC3", node_type=1, path=())))
    return store


def run_remote(h, clock, store, payload=ZP69_LPP):
    h.tick()
    assert h.busy == "route"
    h.handle(bytes([P.RESP_SENT, 0]) + struct.pack("<II", 77, 3000))
    clock.t += 4
    h.handle(telemetry_push(payload, prefix=ZING[:6]))


def test_remote_request_shows_but_does_not_log(tmp_path):
    assert P.request_telemetry(ZING)[3:] == bytes([0x27, 0, 0, 0]) + ZING
    with pytest.raises(ValueError):
        P.request_telemetry(ZING[:6])
    store = remote_store(tmp_path)
    clock = Clock(NOW)
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    h.next_telemetry = float("inf")  # own sensors would also fall due during the hour jumps below
    store.queue_job("telemetry_remote", "page", target=ZING.hex())
    run_remote(h, clock, store)
    assert sent[-1][3:] == bytes([0x27, 0, 0, 0]) + ZING
    job = store.db.execute("SELECT * FROM radio_jobs").fetchone()
    v = web.remote_job_view(job)
    assert v["status"] == "done" and v["readings"][0] == {"channel": 1, "metric": "voltage", "unit": "V", "value": 4.1}
    assert store.db.execute("SELECT COUNT(*) FROM telemetry").fetchone()[0] == 0  # not logged: not chosen
    # "Log" keeps the answer just shown, then the listener asks again every hour
    t = web.set_watch(store, ZING.hex(), True, "page")
    assert t["watched"] and t["logged_readings"] == 1
    assert store.db.execute("SELECT COUNT(*) FROM telemetry WHERE node = ?", (ZING.hex()[:12],)).fetchone()[0] == 8
    clock.t += 30
    h.tick()
    assert h.busy is None  # not due yet (the answer counts as the first request)
    clock.t += web.WATCH_INTERVAL
    h.tick()
    assert store.db.execute("SELECT client FROM radio_jobs ORDER BY id DESC").fetchone()[0] == "scheduled"
    run_remote(h, clock, store)
    assert store.db.execute("SELECT COUNT(DISTINCT at) FROM telemetry WHERE node = ?", (ZING.hex()[:12],)).fetchone()[0] == 2
    d = web.telemetry_data(store, "24h", now=clock.t, node=ZING.hex()[:12])
    assert d["node"]["name"] == "ZingerC3" and d["node"]["watched"] and not d["node"]["self"]
    assert [p["name"] for p in d["profiles"]][1] == "ZingerC3" and d["profiles"][0]["self"]
    # stop: no more requests, history kept
    assert web.set_watch(store, ZING.hex(), False, "page")["watched"] is False
    clock.t += 2 * web.WATCH_INTERVAL
    h.tick()
    assert store.db.execute("SELECT COUNT(*) FROM radio_jobs WHERE status = 'queued'").fetchone()[0] == 0
    assert web.telemetry_profiles(store)[1]["watched"] is False


def test_remote_silence_and_strays(tmp_path):
    store = remote_store(tmp_path)
    clock = Clock(NOW)
    h = Handler(store, send=lambda f: None, now=clock)
    h.handle(telemetry_push(ZP69_LPP, prefix=ZING[:6]))  # nobody asked: ignored, nothing stored
    assert store.db.execute("SELECT COUNT(*) FROM telemetry").fetchone()[0] == 0
    store.queue_job("telemetry_remote", "page", target=ZING.hex())
    h.tick()
    h.handle(bytes([P.RESP_SENT, 0]) + struct.pack("<II", 77, 3000))
    clock.t += 25
    h.tick()
    row = store.db.execute("SELECT status, error FROM radio_jobs").fetchone()
    assert row[0] == "failed" and "allows telemetry" in row[1]


def test_one_awaited_request_at_a_time(tmp_path):
    store = remote_store(tmp_path)
    clock = Clock(NOW)
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    store.queue_job("discover", target=ZING.hex())
    h.tick()
    h.handle(bytes([P.RESP_SENT, 0]) + struct.pack("<II", 1, 3000))
    store.queue_job("telemetry_remote", "page", target=ZING.hex())
    clock.t += 2
    h.tick()
    assert sent[-1][3] == P.CMD_SEND_PATH_DISCOVERY_REQ  # telemetry waits for the discovery's answer
    assert store.db.execute("SELECT status FROM radio_jobs WHERE kind = 'telemetry_remote'").fetchone()[0] == "queued"


def test_remote_api(server):  # noqa: F811
    base, db = server
    s = Store(db)
    Handler(s).handle(rx_frame(make_advert(pubkey=ZING, name="ZingerC3", node_type=1, path=())))
    s.close()
    nd = json.load(urllib.request.urlopen(base + f"/api/node?key={ZING.hex()}"))
    assert nd["telemetry"] == {"job": None, "watched": False, "interval_s": None, "in_contacts": False,
                               "logged_readings": 0}
    assert call(base, "/api/telemetry/watch", {"key": ZING.hex(), "on": True})[0] == 401
    st, body, cookie = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD})
    c = cookie.split(";")[0]
    call(base, "/api/password", {"current": auth.DEFAULT_PASSWORD, "new": "a much better one"}, cookie=c)
    st, r, _ = call(base, "/api/radio/telemetry", {"key": ZING.hex()}, cookie=c)
    assert st == 200 and r["kind"] == "telemetry_remote"
    assert call(base, "/api/radio/telemetry", {"key": ZING.hex()}, cookie=c)[0] == 429
    assert call(base, "/api/radio/telemetry", {"key": "zz"}, cookie=c)[0] == 400
    st, j, _ = call(base, f"/api/radio/job?id={r['id']}", cookie=c)
    assert st == 200 and j["kind"] == "telemetry_remote" and j["status"] == "queued"
    st, w, _ = call(base, "/api/telemetry/watch", {"key": ZING.hex(), "on": True}, cookie=c)
    assert st == 200 and w["watched"] is True
    assert call(base, "/api/telemetry/watch", {"key": ZING.hex()}, cookie=c)[0] == 400
    d = json.load(urllib.request.urlopen(base + f"/api/telemetry?node={ZING.hex()[:12]}"))
    assert d["node"]["watched"] and d["series"] == []
    try:
        urllib.request.urlopen(base + "/api/telemetry?node=xyz")
        raise AssertionError("bad node accepted")
    except urllib.error.HTTPError as e:
        assert e.code == 400
