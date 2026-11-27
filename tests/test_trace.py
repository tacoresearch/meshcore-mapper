"""Trace route and path discovery (frame layouts from MeshCore v1.18 companion_radio/MyMesh.cpp)."""

import json
import struct

import pytest

from meshcore_mapper import protocol as P
from meshcore_mapper import web
from meshcore_mapper.listener import Handler
from meshcore_mapper.store import Store

from test_contacts import contact_frame
from test_decode import make_advert, rx_frame
from test_send import Clock, call, server  # noqa: F401
from meshcore_mapper import auth

NOW = 1_800_000_000.0
RPT = bytes.fromhex("aabbccdd") + bytes(28)        # target repeater
NEAR = bytes.fromhex("9b26") + bytes(30)           # repeater next to us
MID = bytes.fromhex("8867") + bytes(30)


def trace_push(tag, path, snrs, final, flags=1):
    pb = b"".join(path)
    return (bytes([P.PUSH_TRACE_DATA, 0, len(pb), flags]) + struct.pack("<II", tag, 0) + pb
            + bytes(int(s * 4) & 0xFF for s in snrs) + bytes([int(final * 4) & 0xFF]))


def test_trace_frame():
    f = P.send_trace(0x01020304, [b"\x9b\x26", b"\xaa\xbb", b"\x9b\x26"])
    body = f[3:]
    assert body[0] == 0x24 and struct.unpack_from("<II", body, 1) == (0x01020304, 0)
    assert body[9] == 1 and body[10:] == bytes.fromhex("9b26aabb9b26")  # flags 1 = 2-byte hashes
    with pytest.raises(ValueError):
        P.send_trace(1, [])
    with pytest.raises(ValueError):
        P.send_trace(1, [b"\x01", b"\x01\x02"])


def test_parse_trace_data():
    t = P.parse_trace_data(trace_push(7, [b"\x9b\x26", b"\xaa\xbb", b"\x9b\x26"], [6.25, -3.5, 4.0], 7.75))
    assert t.tag == 7 and t.hash_size == 2 and [h.hex() for h in t.path] == ["9b26", "aabb", "9b26"]
    assert t.snrs == [6.25, -3.5, 4.0] and t.final_snr == 7.75


def test_discovery_frames():
    f = P.send_path_discovery(RPT)
    assert f[3:5] == b"\x34\x00" and f[5:] == RPT
    # out path 2 hops x 2 bytes (byte 0x42), in path 2 hops, prefix of RPT
    push = bytes([P.PUSH_PATH_DISCOVERY_RESPONSE, 0]) + RPT[:6] + bytes([0x42]) + bytes.fromhex("9b268867") \
        + bytes([0x42]) + bytes.fromhex("88679b26")
    d = P.parse_path_discovery(push)
    assert d.prefix == RPT[:6] and [h.hex() for h in d.out_path] == ["9b26", "8867"]
    assert [h.hex() for h in d.in_path] == ["8867", "9b26"]
    none = P.parse_path_discovery(bytes([0x8D, 0]) + RPT[:6] + b"\xff\xff")
    assert none.out_path is None and none.in_path is None


def advert2(pubkey, name, path):
    """Advert with 2-byte repeater IDs: path-length byte = (2-1)<<6 | hops."""
    raw = make_advert(pubkey=pubkey, name=name, path=tuple(path))
    return raw[:1] + bytes([(1 << 6) | len(path)]) + raw[2:]


def build(tmp_path):
    store = Store(tmp_path / "t.db")
    h = Handler(store)
    # near repeater heard direct, mid repeater via near, target via mid,near (origin-first: 8867,9b26)
    h.handle(rx_frame(make_advert(pubkey=NEAR, name="Near", path=())))
    h.handle(rx_frame(advert2(MID, "Mid", [b"\x9b\x26"])))
    h.handle(rx_frame(advert2(RPT, "Target", [b"\x88\x67", b"\x9b\x26"])))
    store.import_contact(P.parse_contact(contact_frame(pubkey=b"\x55" * 32, ntype=1, name="Phone", path=None)), NOW)
    return store


def test_plan_route_job(tmp_path):
    store = build(tmp_path)
    kind, args = web.plan_route_job(store, RPT.hex())
    # out from us: 9b26, 8867; target aabb; back: 8867, 9b26
    assert kind == "trace" and args["path"] == ["9b26", "8867", "aabb", "8867", "9b26"]
    kind, args = web.plan_route_job(store, NEAR.hex())  # heard direct: 4 bytes of its key, there and back
    assert kind == "trace" and args["path"] == ["9b260000"]
    assert web.plan_route_job(store, (b"\x55" * 32).hex())[0] == "discover"  # companion
    with pytest.raises(web.SendError):
        web.plan_route_job(store, "00" * 32)


def test_trace_job_flow(tmp_path):
    store = build(tmp_path)
    clock = Clock(NOW)
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    kind, args = web.plan_route_job(store, RPT.hex())
    jid = store.queue_job(kind, target=RPT.hex(), args=args)
    h.tick()
    assert h.busy == "route" and sent[-1][3] == P.CMD_SEND_TRACE_PATH
    tag = json.loads(store.db.execute("SELECT args FROM radio_jobs").fetchone()[0])["tag"]
    h.handle(bytes([P.RESP_SENT, 0]) + struct.pack("<II", tag, 4000))
    assert h.busy is None and json.loads(store.db.execute("SELECT result FROM radio_jobs").fetchone()[0])["stage"] == "sent"
    path = [bytes.fromhex(x) for x in args["path"]]
    h.handle(trace_push(tag + 1, path, [1] * 5, 1))  # someone else's trace: ignored
    assert store.db.execute("SELECT status FROM radio_jobs").fetchone()[0] == "running"
    h.handle(trace_push(tag, path, [6.25, 2.0, -4.5, 3.0, 8.0], 9.5))
    job = store.db.execute("SELECT * FROM radio_jobs").fetchone()
    assert job["status"] == "done"
    v = web.route_job_view(store, job)
    assert [(l["from"], l["to"], l["snr"]) for l in v["legs"]] == [
        ("you", "Near", 6.25), ("Near", "Mid", 2.0), ("Mid", "Target", -4.5),
        ("Target", "Mid", 3.0), ("Mid", "Near", 8.0), ("Near", "you", 9.5)]
    assert jid == job["id"]


def test_trace_timeout_and_err(tmp_path):
    store = build(tmp_path)
    clock = Clock(NOW)
    h = Handler(store, send=lambda f: None, now=clock)
    kind, args = web.plan_route_job(store, RPT.hex())
    store.queue_job(kind, target=RPT.hex(), args=args)
    h.tick()
    tag = json.loads(store.db.execute("SELECT args FROM radio_jobs").fetchone()[0])["tag"]
    h.handle(bytes([P.RESP_SENT, 0]) + struct.pack("<II", tag, 1000))
    clock.t += 30
    h.tick()
    row = store.db.execute("SELECT status, error FROM radio_jobs").fetchone()
    assert row[0] == "failed" and "did not relay" in row[1]
    store.queue_job("discover", target=(b"\x55" * 32).hex())
    clock.t += 2
    h.tick()
    h.handle(bytes([P.RESP_ERR, 2]))
    row = store.db.execute("SELECT status, error FROM radio_jobs ORDER BY id DESC").fetchone()
    assert row[0] == "failed" and "contact list" in row[1]


def test_discover_job_stores_route(tmp_path):
    store = build(tmp_path)
    clock = Clock(NOW)
    h = Handler(store, send=lambda f: None, now=clock)
    key = (b"\x55" * 32).hex()
    store.queue_job("discover", target=key)
    h.tick()
    h.handle(bytes([P.RESP_SENT, 1]) + struct.pack("<II", 99, 8000))
    push = bytes([P.PUSH_PATH_DISCOVERY_RESPONSE, 0]) + bytes.fromhex(key[:12]) + bytes([0x42]) \
        + bytes.fromhex("9b268867") + bytes([0x42]) + bytes.fromhex("88679b26")
    h.handle(push)
    job = store.db.execute("SELECT * FROM radio_jobs").fetchone()
    assert job["status"] == "done"
    assert store.db.execute("SELECT contact_path FROM nodes WHERE pubkey = ?", (key,)).fetchone()[0] == "9b26,8867"
    v = web.route_job_view(store, job)
    assert v["out_path"] == ["Near", "Mid"]
    # the map now knows a route to it (origin-first, reversed from the radio-side-first stored path)
    nd = web.node_routes(store, key)
    assert nd["routes"][-1]["source"] == "contacts" and nd["routes"][-1]["path"] == "8867,9b26"


def test_trace_api(server):  # noqa: F811
    base, db = server
    s = Store(db)
    Handler(s).handle(rx_frame(make_advert(pubkey=NEAR, name="Near", path=())))
    s.close()
    assert call(base, "/api/radio/trace", {"key": NEAR.hex()})[0] == 401
    st, body, cookie = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD})
    c = cookie.split(";")[0]
    call(base, "/api/password", {"current": auth.DEFAULT_PASSWORD, "new": "a much better one"}, cookie=c)
    st, r, _ = call(base, "/api/radio/trace", {"key": NEAR.hex()}, cookie=c)
    assert st == 200 and r["kind"] == "trace"
    assert call(base, "/api/radio/trace", {"key": NEAR.hex()}, cookie=c)[0] == 429  # 10 s between checks
    assert call(base, "/api/radio/trace", {"key": "zz"}, cookie=c)[0] == 400
    st, j, _ = call(base, f"/api/radio/job?id={r['id']}", cookie=c)
    assert st == 200 and j["status"] == "queued"
    assert call(base, f"/api/radio/job?id={r['id']}")[0] == 401
    nd = json.load(__import__("urllib.request").request.urlopen(base + f"/api/node?key={NEAR.hex()}"))
    assert nd["node"]["route_action"] == "trace" and nd["route_job"]["id"] == r["id"]


def test_late_discovery_answer_is_recorded(tmp_path):
    store = build(tmp_path)
    clock = Clock(NOW)
    h = Handler(store, send=lambda f: None, now=clock)
    key = (b"\x55" * 32).hex()
    store.queue_job("discover", target=key)
    h.tick()
    h.handle(bytes([P.RESP_SENT, 1]) + struct.pack("<II", 99, 3000))
    clock.t += 25
    h.tick()
    assert store.db.execute("SELECT status FROM radio_jobs").fetchone()[0] == "failed"
    clock.t += 15  # answer 40 s after sending
    push = bytes([P.PUSH_PATH_DISCOVERY_RESPONSE, 0]) + bytes.fromhex(key[:12]) + bytes([0x41]) \
        + bytes.fromhex("9b26") + bytes([0x41]) + bytes.fromhex("9b26")
    h.handle(push)
    job = store.db.execute("SELECT * FROM radio_jobs").fetchone()
    assert job["status"] == "done" and job["error"] is None
    assert json.loads(job["result"])["late_s"] == 40.0
    # far too late: ignored
    store.queue_job("discover", target=key)
    clock.t += 2
    h.tick()
    h.handle(bytes([P.RESP_SENT, 1]) + struct.pack("<II", 100, 3000))
    clock.t += 25
    h.tick()
    clock.t += 200
    h.handle(push)
    assert store.db.execute("SELECT status FROM radio_jobs ORDER BY id DESC").fetchone()[0] == "failed"
