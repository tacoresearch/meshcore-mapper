import json
import struct

from meshcore_mapper import protocol as P
from meshcore_mapper import web
from meshcore_mapper.listener import Handler
from meshcore_mapper.store import Store

from test_decode import make_advert, rx_frame
from test_send import Clock, call, server  # noqa: F401  (pytest fixture)
from meshcore_mapper import auth

NOW = 1_800_000_000.0


def contact_frame(pubkey=b"\x42" * 32, ntype=2, name="Hill Rptr", path=(b"\x9b\x26", b"\x88\x67"),
                  last_advert=int(NOW) - 600, lat=41.9, lon=-72.5, code=P.RESP_CONTACT):
    if path is None:
        opl, raw = 0xFF, b""
    else:
        size = len(path[0]) if path else 1
        opl = ((size - 1) << 6) | len(path)
        raw = b"".join(path)
    f = bytes([code]) + pubkey + bytes([ntype, 0, opl]) + raw.ljust(64, b"\0") + name.encode().ljust(32, b"\0")
    f += struct.pack("<Iiii", last_advert, round(lat * 1e6) if lat else 0, round(lon * 1e6) if lon else 0, last_advert + 5)
    assert len(f) == 148
    return f


def test_parse_contact():
    c = P.parse_contact(contact_frame())
    assert c.name == "Hill Rptr" and c.node_type == "repeater"
    assert c.out_path_hex == "9b26,8867"
    assert abs(c.lat - 41.9) < 1e-6 and abs(c.lon + 72.5) < 1e-6
    assert P.parse_contact(contact_frame(path=None)).out_path is None
    assert P.parse_contact(contact_frame(path=())).out_path_hex == ""
    assert P.parse_contact(contact_frame(path=(b"\x9b",))).out_path_hex == "9b"
    assert P.parse_contact(contact_frame(lat=None, lon=None)).lat is None


def test_import_contact_rules(tmp_path):
    store = Store(tmp_path / "t.db")
    assert store.import_contact(P.parse_contact(contact_frame()), NOW) == "new"
    row = store.db.execute("SELECT * FROM nodes").fetchone()
    assert (row["name"], row["from_contacts"], row["contact_path"], row["receptions"]) == ("Hill Rptr", 1, "9b26,8867", 0)
    assert row["last_heard"] == NOW - 600
    # same again: unchanged
    assert store.import_contact(P.parse_contact(contact_frame()), NOW) == "unchanged"
    # a newer contact advert updates name/location
    assert store.import_contact(P.parse_contact(contact_frame(name="Hill 2", last_advert=int(NOW) - 60, lat=42.0)), NOW) == "updated"
    assert store.db.execute("SELECT name, lat FROM nodes").fetchone()[:] == ("Hill 2", 42.0)


def test_contact_never_overwrites_newer_live_advert(tmp_path):
    store = Store(tmp_path / "t.db")
    h = Handler(store)
    live = make_advert(pubkey=b"\x42" * 32, ts=int(NOW) - 10, name="Live name", latlon=(41.5, -72.0), path=())
    h.handle(rx_frame(live), at=NOW - 10)
    out = store.import_contact(P.parse_contact(contact_frame(name="Old name", last_advert=int(NOW) - 600)), NOW)
    assert out == "unchanged"
    row = store.db.execute("SELECT * FROM nodes").fetchone()
    assert (row["name"], row["lat"], row["from_contacts"], row["contact_path"]) == ("Live name", 41.5, 1, "9b26,8867")


def test_implausible_clock(tmp_path):
    store = Store(tmp_path / "t.db")
    store.import_contact(P.parse_contact(contact_frame(last_advert=12345)), NOW)  # node with a 1970 clock
    assert store.db.execute("SELECT last_heard FROM nodes").fetchone()[0] == NOW


def test_import_job_flow(tmp_path):
    store = Store(tmp_path / "t.db")
    clock = Clock(NOW)
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    jid = store.queue_job("import_contacts")
    assert store.queue_job("import_contacts") == jid  # no duplicates while one is waiting
    h.tick()
    assert sent[-1] == P.get_contacts() and h.busy == "contacts"
    h.handle(bytes([P.RESP_CONTACTS_START]) + struct.pack("<I", 2))
    h.handle(contact_frame())
    h.handle(contact_frame(pubkey=b"\x43" * 32, ntype=1, name="Someone", path=None, lat=None, lon=None))
    h.handle(bytes([P.RESP_END_OF_CONTACTS]) + struct.pack("<I", 0))
    job = store.db.execute("SELECT * FROM radio_jobs").fetchone()
    assert job["status"] == "done" and h.busy is None
    assert json.loads(job["result"]) == {"expected": 2, "contacts": 2, "new": 2, "updated": 0, "unchanged": 0,
                                         "with_location": 1, "errors": 0}


def test_import_job_err_and_timeout(tmp_path):
    store = Store(tmp_path / "t.db")
    clock = Clock(NOW)
    h = Handler(store, send=lambda f: None, now=clock)
    store.queue_job("import_contacts")
    h.tick()
    h.handle(bytes([P.RESP_ERR, 1]))
    assert store.db.execute("SELECT status FROM radio_jobs").fetchone()[0] == "failed"
    store.queue_job("import_contacts")
    clock.t += 2
    h.tick()
    h.handle(bytes([P.RESP_CONTACTS_START]) + struct.pack("<I", 300))
    clock.t += 30  # radio goes quiet mid-list
    h.tick()
    row = store.db.execute("SELECT status, error FROM radio_jobs ORDER BY id DESC").fetchone()
    assert row[0] == "failed" and "stopped answering" in row[1]


def test_replay_never_runs_jobs(tmp_path):
    store = Store(tmp_path / "t.db")
    store.queue_job("import_contacts")
    Handler(store).tick()
    assert store.db.execute("SELECT status FROM radio_jobs").fetchone()[0] == "queued"


def test_map_uses_contact_route(tmp_path):
    store = Store(tmp_path / "t.db")
    store.set_meta("home", "41.68,-72.94")
    # repeater 9b26... heard live (direct), and a contact-only node routed through it
    Handler(store).handle(rx_frame(make_advert(pubkey=b"\x9b\x26" + bytes(30), name="Near Rptr", latlon=(41.7, -72.9), path=())))
    store.import_contact(P.parse_contact(contact_frame(pubkey=b"\x55" * 32, ntype=1, name="Far", path=(b"\x9b\x26", b"\x88\x67"))), NOW)
    store.import_contact(P.parse_contact(contact_frame(pubkey=b"\x66" * 32, ntype=1, name="NoRoute", path=None)), NOW)
    d = web.map_data(store)
    far = next(n for n in d["nodes"] if n["name"] == "Far")
    # radio-side-first 9b26,8867 -> origin-first 8867,9b26: the last hop is the repeater near home
    assert far["source"] == "contacts" and far["path"] == "8867,9b26" and far["min_hops"] == 2
    assert far["route"] == ["#8867", "Near Rptr"]
    noroute = next(n for n in d["nodes"] if n["name"] == "NoRoute")
    assert noroute["route_known"] is False and noroute["path"] == ""
    nr = web.node_routes(store, (b"\x55" * 32).hex())
    assert [r["source"] for r in nr["routes"]] == ["contacts"]
    assert [h["status"] for h in nr["routes"][0]["hops"]] == ["unknown", "located"]


def test_settings_api_requires_login(server):  # noqa: F811
    base, _ = server
    assert call(base, "/api/settings")[0] == 401
    assert call(base, "/api/radio/import-contacts", {})[0] == 401
    st, body, cookie = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD})
    c = cookie.split(";")[0]
    assert call(base, "/api/settings", cookie=c)[0] == 403  # must change the default first
    assert call(base, "/api/radio/import-contacts", {}, cookie=c)[0] == 403
    call(base, "/api/password", {"current": auth.DEFAULT_PASSWORD, "new": "a much better one"}, cookie=c)
    st, s, _ = call(base, "/api/settings", cookie=c)
    assert st == 200 and s["last_import"] is None and s["nodes"]["total"] == 0
    st, j, _ = call(base, "/api/radio/import-contacts", {}, cookie=c)
    assert st == 200 and j["status"] == "queued"
    assert call(base, "/api/radio/import-contacts", {}, cookie=c)[1]["id"] == j["id"]
    assert call(base, "/api/settings", cookie=c)[1]["last_import"]["status"] == "queued"
    # cross-site POST still refused
    assert call(base, "/api/radio/import-contacts", {}, cookie=c, headers={"Content-Type": "application/json"})[0] == 403
