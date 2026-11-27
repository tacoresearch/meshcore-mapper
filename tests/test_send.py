import json
import struct
import threading
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

import pytest

from meshcore_mapper import auth
from meshcore_mapper import protocol as P
from meshcore_mapper import web
from meshcore_mapper.listener import MAX_DM_ATTEMPTS, Handler
from meshcore_mapper.store import Store

ZP69 = "930d693c1a35"
PUBLIC_KEY = bytes.fromhex("8b3387e9c5cdea6ac9e5edbaa115cd72")


class Clock:
    def __init__(self, t=1_800_000_000.0):
        self.t = t

    def __call__(self):
        return self.t


def store_with_channel(tmp_path):
    store = Store(tmp_path / "t.db")
    store.set_meta("self_name", "ZingerC3")
    store.set_channel(0, "Public", "11", True)
    return store


# ------------------------------------------------------------------ auth

def test_password_hash_roundtrip():
    h = auth.hash_password("correct horse battery")
    assert h.startswith("scrypt$") and "correct" not in h
    assert auth.check_password("correct horse battery", h)
    assert not auth.check_password("wrong", h)
    assert not auth.check_password("x", "garbage")


def test_default_login_forces_change(tmp_path):
    store = Store(tmp_path / "t.db")
    th = auth.LoginThrottle()
    with pytest.raises(auth.AuthError):
        auth.login(store, "nope", "1.1.1.1", th)
    token, must = auth.login(store, auth.DEFAULT_PASSWORD, "1.1.1.1", th)
    assert must and auth.session(store, token)["must_change"]
    for bad, msg in (("short", "at least"), (auth.DEFAULT_PASSWORD, "other than the default")):
        with pytest.raises(auth.AuthError, match=msg):
            auth.change_password(store, token, auth.DEFAULT_PASSWORD, bad)
    with pytest.raises(auth.AuthError, match="Current password is wrong"):
        auth.change_password(store, token, "guess", "a much better one")
    auth.change_password(store, token, auth.DEFAULT_PASSWORD, "a much better one")
    assert not auth.session(store, token)["must_change"]
    # default no longer works; new one does, without forced change
    with pytest.raises(auth.AuthError):
        auth.login(store, auth.DEFAULT_PASSWORD, "1.1.1.1", th)
    t2, must2 = auth.login(store, "a much better one", "1.1.1.1", th)
    assert not must2
    # tokens are not stored in clear
    assert not store.db.execute("SELECT 1 FROM sessions WHERE token_hash = ?", (t2,)).fetchone()


def test_password_change_ends_other_sessions(tmp_path):
    store = Store(tmp_path / "t.db")
    th = auth.LoginThrottle()
    a, _ = auth.login(store, auth.DEFAULT_PASSWORD, "1.1.1.1", th)
    b, _ = auth.login(store, auth.DEFAULT_PASSWORD, "2.2.2.2", th)
    auth.change_password(store, a, auth.DEFAULT_PASSWORD, "a much better one")
    assert auth.session(store, a) and not auth.session(store, b)


def test_throttle_locks_out_after_failures(tmp_path):
    store = Store(tmp_path / "t.db")
    th = auth.LoginThrottle()
    for _ in range(auth.MAX_FAILURES):
        with pytest.raises(auth.AuthError):
            auth.login(store, "bad", "9.9.9.9", th)
    with pytest.raises(auth.AuthError) as e:
        auth.login(store, auth.DEFAULT_PASSWORD, "9.9.9.9", th)  # even the right one
    assert e.value.status == 429
    auth.login(store, auth.DEFAULT_PASSWORD, "8.8.8.8", th)  # other clients unaffected


def test_reset_password(tmp_path):
    store = Store(tmp_path / "t.db")
    th = auth.LoginThrottle()
    t, _ = auth.login(store, auth.DEFAULT_PASSWORD, "1.1.1.1", th)
    auth.change_password(store, t, auth.DEFAULT_PASSWORD, "a much better one")
    auth.reset_password(store)
    assert not auth.session(store, t)
    assert auth.login(store, auth.DEFAULT_PASSWORD, "1.1.1.1", th)[1] is True


# ------------------------------------------------------------------ queue_send validation

def test_queue_send_validation(tmp_path):
    store = store_with_channel(tmp_path)
    with pytest.raises(web.SendError, match="empty"):
        web.queue_send(store, {"text": "  ", "channel": 0}, "c")
    with pytest.raises(web.SendError, match="not configured"):
        web.queue_send(store, {"text": "hi", "channel": 5}, "c")
    with pytest.raises(web.SendError, match="Say where"):
        web.queue_send(store, {"text": "hi", "dm": "zz"}, "c")
    with pytest.raises(web.SendError, match="limit is 140"):
        web.queue_send(store, {"text": "😀" * 36, "dm": ZP69}, "c")  # 144 bytes
    with pytest.raises(web.SendError, match="control"):
        web.queue_send(store, {"text": "a\x00b", "dm": ZP69}, "c")
    assert web.queue_send(store, {"text": "hello", "dm": ZP69}, "c")["status"] == "queued"
    with pytest.raises(web.SendError, match="Slow down") as e:
        web.queue_send(store, {"text": "again", "channel": 0}, "c")
    assert e.value.status == 429


# ------------------------------------------------------------------ listener sending

def test_dm_send_and_delivery(tmp_path):
    store = store_with_channel(tmp_path)
    clock = Clock()
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    oid = store.queue_message("dm", "hello ZP69", dest=ZP69)
    h.tick()
    assert sent[-1] == P.send_dm(bytes.fromhex(ZP69), "hello ZP69", int(clock.t), attempt=0)
    assert store.db.execute("SELECT status FROM outbox").fetchone()[0] == "sending"
    h.handle(bytes([P.RESP_SENT, 0]) + bytes.fromhex("71a5b20b") + struct.pack("<I", 3000))
    row = store.db.execute("SELECT * FROM outbox").fetchone()
    assert (row["status"], row["route"], row["expected_ack"]) == ("sent", "direct", "71a5b20b")
    h.handle(bytes([P.PUSH_SEND_CONFIRMED]) + bytes.fromhex("71a5b20b") + struct.pack("<I", 742))
    row = store.db.execute("SELECT * FROM outbox").fetchone()
    assert (row["status"], row["rtt_ms"]) == ("delivered", 742)
    assert oid == row["id"]


def test_dm_retries_then_fails(tmp_path):
    store = store_with_channel(tmp_path)
    clock = Clock()
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    h.next_telemetry = float("inf")  # this test reads the last frame sent; keep sensor polls out of it
    store.queue_message("dm", "anyone?", dest=ZP69)
    for attempt in range(MAX_DM_ATTEMPTS):
        clock.t += 2
        h.tick()
        # frame: '<' len(2) cmd txt_type attempt ...
        assert sent[-1][3] == P.CMD_SEND_TXT_MSG and sent[-1][5] == attempt
        h.handle(bytes([P.RESP_SENT, 1]) + bytes([attempt] * 4) + struct.pack("<I", 1000))
        clock.t += 60  # no ack arrives
        h.tick()
    row = store.db.execute("SELECT * FROM outbox").fetchone()
    assert row["status"] == "failed" and "no delivery confirmation" in row["error"]
    assert row["attempts"] == MAX_DM_ATTEMPTS


def test_channel_send_and_err(tmp_path):
    store = store_with_channel(tmp_path)
    clock = Clock()
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    store.queue_message("channel", "hello all", channel_idx=0)
    store.queue_message("dm", "to a stranger", dest="aabbccddeeff")
    h.tick()
    assert sent[-1] == P.send_channel(0, "hello all", int(clock.t))
    h.handle(bytes([P.RESP_OK]))
    clock.t += 2
    h.tick()  # next one goes out
    h.handle(bytes([P.RESP_ERR, 2]))
    rows = store.db.execute("SELECT status, error FROM outbox ORDER BY id").fetchall()
    assert [tuple(r) for r in rows] == [("sent", None), ("failed", "recipient is not in the radio's contact list")]


def test_send_waits_for_sync_and_unanswered_command_times_out(tmp_path):
    store = store_with_channel(tmp_path)
    clock = Clock()
    sent = []
    h = Handler(store, send=sent.append, now=clock)
    h.start_sync()
    store.queue_message("dm", "wait your turn", dest=ZP69)
    clock.t += 2
    h.tick()
    assert sent == [P.sync_next_message()]  # sync still busy, nothing else sent
    clock.t += 20  # radio never answers the sync
    h.tick()
    assert h.busy == "send" and len(sent) == 2
    clock.t += 20  # nor the send
    h.tick()
    assert store.db.execute("SELECT status, error FROM outbox").fetchone()[1] == "radio did not answer"


def test_clock_set_and_recover(tmp_path):
    store = store_with_channel(tmp_path)
    sent = []
    h = Handler(store, send=sent.append, now=Clock())
    h.request_time(1_800_000_000)
    assert sent[-1] == P.set_device_time(1_800_000_000)
    h.handle(bytes([P.RESP_OK]))
    assert h.busy is None
    oid = store.queue_message("dm", "x", dest=ZP69)
    store.outbox_update(oid, status="sending")
    assert store.outbox_recover() == 1
    assert store.db.execute("SELECT status FROM outbox").fetchone()[0] == "failed"


def test_replay_handler_never_sends(tmp_path):
    store = store_with_channel(tmp_path)
    store.queue_message("dm", "not from replay", dest=ZP69)
    h = Handler(store)  # replay / tests without a radio
    h.tick()
    assert store.db.execute("SELECT status FROM outbox").fetchone()[0] == "queued"


# ------------------------------------------------------------------ HTTP

@pytest.fixture
def server(tmp_path):
    store_with_channel(tmp_path).close()
    srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_handler(str(tmp_path / "t.db"), None, None))
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_address[1]}", tmp_path / "t.db"
    srv.shutdown()


def call(base, path, body=None, cookie=None, headers=None, origin=None):
    h = {"Content-Type": "application/json", "X-Requested-With": "meshcore-mapper"}
    if headers is not None:
        h = headers
    if cookie:
        h["Cookie"] = cookie
    if origin:
        h["Origin"] = origin
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, headers=h, method="POST" if data is not None else "GET")
    try:
        r = urllib.request.urlopen(req)
        return r.status, json.load(r), r.headers.get("Set-Cookie")
    except urllib.error.HTTPError as e:
        return e.code, json.load(e), None


def test_http_login_flow(server):
    base, db = server
    assert call(base, "/api/auth")[1] == {"logged_in": False, "must_change": False}
    assert call(base, "/api/send", {"text": "hi", "dm": ZP69})[0] == 401
    st, body, cookie = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD})
    assert st == 200 and body["must_change"]
    assert "HttpOnly" in cookie and "SameSite=Strict" in cookie
    c = cookie.split(";")[0]
    assert call(base, "/api/auth", cookie=c)[1] == {"logged_in": True, "must_change": True}
    st, body, _ = call(base, "/api/send", {"text": "hi", "dm": ZP69}, cookie=c)
    assert st == 403 and "default password" in body["error"]
    assert call(base, "/api/password", {"current": auth.DEFAULT_PASSWORD, "new": "a much better one"}, cookie=c)[0] == 200
    st, body, _ = call(base, "/api/send", {"text": "hi", "dm": ZP69}, cookie=c)
    assert st == 200 and body["status"] == "queued"
    t = call(base, f"/api/chat?dm={ZP69}")[1]
    assert t["messages"][-1]["mine"] and t["messages"][-1]["status"] == "queued" and t["pending"]
    assert call(base, "/api/logout", {}, cookie=c)[0] == 200
    assert call(base, "/api/auth", cookie=c)[1]["logged_in"] is False


def test_http_cross_site_refused(server):
    base, _ = server
    # no custom header (what a cross-site HTML form would send)
    st, _, _ = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD}, headers={"Content-Type": "application/json"})
    assert st == 403
    # wrong content type
    st, _, _ = call(base, "/api/login", {"password": "x"}, headers={"Content-Type": "text/plain", "X-Requested-With": "meshcore-mapper"})
    assert st == 403
    # foreign Origin
    st, _, _ = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD}, origin="http://evil.example")
    assert st == 403
    # matching Origin is fine
    host = base.split("//")[1]
    st, _, _ = call(base, "/api/login", {"password": auth.DEFAULT_PASSWORD}, origin=f"http://{host}")
    assert st == 200
