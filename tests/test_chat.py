import hashlib
import json
import sqlite3
import struct
import threading
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

from meshcore_mapper import protocol as P
from meshcore_mapper import web
from meshcore_mapper.listener import Handler
from meshcore_mapper.store import Store

from test_decode import make_advert, rx_frame

# The well-known MeshCore "Public" channel key. Its sha256 starts with 0x11, which is the
# channel ID observed on the real mesh (2026-11-26).
PUBLIC_KEY = bytes.fromhex("8b3387e9c5cdea6ac9e5edbaa115cd72")
# Real grp_txt packet header + channel byte as captured (payload truncated for the test).
GRP_TXT = bytes([0x01 | (0x05 << 2), 0x00, 0x11]) + bytes(40)


def channel_frame(idx, name, key):
    return bytes([P.RESP_CHANNEL_INFO, idx]) + name.encode().ljust(32, b"\0") + key


def chan_msg(idx, text, ts=100):
    return bytes([P.RESP_CHANNEL_MSG_V3, 44, 0, 0, idx, 0xFF, 0]) + struct.pack("<I", ts) + text.encode()


def dm_msg(prefix, text, ts=100):
    return bytes([P.RESP_CONTACT_MSG_V3, 49, 0, 0]) + prefix + bytes([0, 0]) + struct.pack("<I", ts) + text.encode()


def test_public_channel_hash_matches_air():
    assert hashlib.sha256(PUBLIC_KEY).digest()[0] == 0x11
    ch = P.parse_channel_info(channel_frame(0, "Public", PUBLIC_KEY))
    assert (ch.idx, ch.name, ch.hash, ch.configured) == (0, "Public", "11", True)
    empty = P.parse_channel_info(channel_frame(3, "", bytes(16)))
    assert not empty.configured and empty.hash is None


def test_channel_scan_stores_names_not_keys(tmp_path):
    store = Store(tmp_path / "t.db")
    sent = []
    h = Handler(store, send=sent.append)
    h.handle(bytes([P.RESP_DEVICE_INFO, 14, 175, 3]))
    assert sent[-1] == P.get_channel(0)
    h.handle(channel_frame(0, "Public", PUBLIC_KEY))
    assert sent[-1] == P.get_channel(1)
    h.handle(channel_frame(1, "", bytes(16)))
    h.handle(channel_frame(2, "Hikers", b"\x42" * 16))
    assert h.scan_next is None and len(sent) == 3  # 3 slots asked, then done
    rows = [dict(r) for r in store.db.execute("SELECT idx, name, hash FROM channels ORDER BY idx")]
    assert rows == [{"idx": 0, "name": "Public", "hash": "11"},
                    {"idx": 2, "name": "Hikers", "hash": hashlib.sha256(b"\x42" * 16).digest()[:1].hex()}]
    store.close()
    # the key bytes appear nowhere in the database file
    raw = (tmp_path / "t.db").read_bytes() + ((tmp_path / "t.db-wal").read_bytes() if (tmp_path / "t.db-wal").exists() else b"")
    assert PUBLIC_KEY not in raw and b"\x42" * 16 not in raw


def test_scan_and_sync_take_turns(tmp_path):
    store = Store(tmp_path / "t.db")
    sent = []
    h = Handler(store, send=sent.append)
    h.start_sync()                                   # sync first (as on connect)
    h.handle(bytes([P.RESP_DEVICE_INFO, 14, 175, 2]))  # scan must wait
    assert sent == [P.sync_next_message()]
    h.handle(bytes([P.RESP_NO_MORE_MESSAGES]))       # sync done -> scan starts
    assert sent[-1] == P.get_channel(0)
    h.handle(bytes([P.PUSH_MSG_WAITING]))            # message arrives mid-scan -> sync waits
    assert sent[-1] == P.get_channel(0)
    h.handle(channel_frame(0, "Public", PUBLIC_KEY))
    h.handle(channel_frame(1, "", bytes(16)))        # scan done -> deferred sync runs
    assert sent[-1] == P.sync_next_message()
    h.handle(chan_msg(0, "ZP69: hi"))
    assert sent[-1] == P.sync_next_message()
    h.handle(bytes([P.RESP_NO_MORE_MESSAGES]))
    assert not h.syncing and h.scan_next is None


def test_err_ends_scan(tmp_path):
    h = Handler(Store(tmp_path / "t.db"), send=lambda f: None)
    h.handle(bytes([P.RESP_DEVICE_INFO, 14, 175, 40]))
    h.handle(bytes([P.RESP_ERR, 2]))
    assert h.scan_next is None


def test_migration_fills_channel_hash(tmp_path):
    path = tmp_path / "old.db"
    db = sqlite3.connect(path)  # v0.1 packets table, no channel_hash column
    db.executescript("""CREATE TABLE packets (id INTEGER PRIMARY KEY, heard_at REAL NOT NULL, route TEXT,
        payload_type TEXT, hops INTEGER, path TEXT, snr REAL, rssi INTEGER, raw BLOB NOT NULL, decode_error TEXT);""")
    db.execute("INSERT INTO packets(heard_at, payload_type, raw) VALUES (1, 'grp_txt', ?)", (GRP_TXT,))
    db.execute("INSERT INTO packets(heard_at, payload_type, raw) VALUES (2, 'txt_msg', ?)", (b"\x09\x00\x15\x93",))
    db.commit()
    db.close()
    store = Store(path)
    assert [r[0] for r in store.db.execute("SELECT channel_hash FROM packets ORDER BY id")] == ["11", None]
    store.close()
    Store(path).close()  # second open: no error, nothing to do


def build(tmp_path):
    store = Store(tmp_path / "t.db")
    h = Handler(store)
    h.handle(rx_frame(make_advert(pubkey=bytes.fromhex("930d693c1a35") + bytes(26), node_type=1, name="ZP69", path=())))
    h.start_channel_scan(2)
    h.handle(channel_frame(0, "Public", PUBLIC_KEY))
    h.handle(channel_frame(1, "", bytes(16)))
    h.handle(chan_msg(0, "ZP69: Great Google moogly!"), at=10)
    h.handle(chan_msg(0, "no colon here"), at=11)
    h.handle(dm_msg(bytes.fromhex("930d693c1a35"), "Hey buddy"), at=12)
    h.handle(dm_msg(bytes.fromhex("aabbccddeeff"), "<script>x</script>"), at=13)
    h.handle(rx_frame(GRP_TXT), at=14)                                      # Public, readable
    h.handle(rx_frame(bytes([0x01 | (0x05 << 2), 0x00, 0x7a]) + bytes(40)), at=15)  # someone else's channel
    h.handle(rx_frame(bytes([0x01 | (0x05 << 2), 0x00, 0x7a]) + bytes(40)), at=16)
    return store


def test_chats_index(tmp_path):
    d = web.chats(build(tmp_path))
    assert [(c["name"], c["hash"], c["messages"], c["packets"]) for c in d["channels"]] == [("Public", "11", 2, 1)]
    assert d["encrypted"] == [{"hash": "7a", "packets": 2, "last_at": 16}]
    assert [(x["name"], x["messages"]) for x in d["dms"]] == [("#aabbccdd", 1), ("ZP69", 1)]


def test_chat_thread(tmp_path):
    store = build(tmp_path)
    t = web.chat_thread(store, channel=0)
    assert t["title"] == "Public"
    assert [(m["sender"], m["text"]) for m in t["messages"]] == [("ZP69", "Great Google moogly!"), (None, "no colon here")]
    t = web.chat_thread(store, dm="930d693c1a35")
    assert t["title"] == "ZP69" and t["messages"][0]["text"] == "Hey buddy"


def test_chat_api(tmp_path):
    build(tmp_path).close()
    srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_handler(str(tmp_path / "t.db"), None, None))
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    try:
        assert json.load(urllib.request.urlopen(base + "/api/chats"))["channels"][0]["name"] == "Public"
        assert json.load(urllib.request.urlopen(base + "/api/chat?channel=0"))["messages"][0]["sender"] == "ZP69"
        assert json.load(urllib.request.urlopen(base + "/api/chat?dm=930D693C1A35"))["title"] == "ZP69"
        for bad in ("", "?channel=x", "?dm=12", "?channel=0;drop"):
            try:
                urllib.request.urlopen(base + "/api/chat" + bad)
                raise AssertionError(bad)
            except urllib.error.HTTPError as e:
                assert e.code == 400, bad
    finally:
        srv.shutdown()


def test_message_hops_decode_hash_size(tmp_path):
    # Real case from the phone (2026-11-27): path-length byte 0x45 = 2-byte IDs, 5 hops (shown as "69 hops").
    msg = P.parse_message(bytes([P.RESP_CHANNEL_MSG_V3, 0xE0, 0, 0, 0, 0x45, 0]) + struct.pack("<I", 1) + b"A: hi")
    assert msg.hops == 5
    assert P.parse_message(bytes([P.RESP_CHANNEL_MSG_V3, 0, 0, 0, 0, 0xFF, 0]) + struct.pack("<I", 1) + b"x").hops == -1
    assert P.path_hops(0x03) == 3 and P.path_hops(0x43) == 3
    # rows stored with the raw byte before the fix are decoded when read
    store = Store(tmp_path / "t.db")
    store.set_channel(0, "Public", "11", True)
    store.db.execute("INSERT INTO messages(received_at, kind, channel_idx, sender_ts, hops, text) VALUES (1, 'channel', 0, 1, 69, 'X: old')")
    store.db.commit()
    assert web.chat_thread(store, channel=0)["messages"][0]["hops"] == 5


def test_senders_link_to_nodes(tmp_path):
    store = build(tmp_path)
    Handler(store).handle(chan_msg(0, "Stranger: who is out there?"), at=20)
    t = web.chat_thread(store, channel=0)
    by = {m["sender"]: m["node"] for m in t["messages"]}
    assert by["ZP69"]["key"].startswith("930d693c1a35") and by["ZP69"]["matches"] == 1
    assert by["ZP69"]["heard_live"] is True
    assert by["Stranger"] is None and by[None] is None  # no node by that name; no name at all
    t = web.chat_thread(store, dm="930d693c1a35")
    assert t["node"]["key"].startswith("930d693c1a35") and t["messages"][0]["node"] == t["node"]
    assert web.chat_thread(store, dm="aabbccddeeff")["node"] is None
