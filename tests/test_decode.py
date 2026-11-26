import struct

import pytest

from meshcore_mapper import protocol as P
from meshcore_mapper.listener import Handler
from meshcore_mapper.packets import DecodeError, decode_packet
from meshcore_mapper.store import Store

# Real packets heard by ZingerC3 from ZP69 (2026-11-26)
REAL_TXT_MSG = bytes.fromhex("090015931169B2E621D77FF77C350369FB0D7387027D")
REAL_PATH = bytes.fromhex("220015931015D55249A3BAE286D43B15D750513F5517")


def make_advert(
    pubkey=bytes(range(32)),
    ts=1_764_150_000,
    node_type=2,
    latlon=(41.7658, -72.6734),
    name="Test Rptr",
    path=(b"\xaa", b"\xbb"),
    route=1,
):
    flags = node_type | 0x80 | (0x10 if latlon else 0)
    app = bytes([flags])
    if latlon:
        app += struct.pack("<ii", round(latlon[0] * 1e6), round(latlon[1] * 1e6))
    app += name.encode()
    payload = pubkey + struct.pack("<I", ts) + bytes(64) + app
    header = route | (0x04 << 2)
    return bytes([header, len(path)]) + b"".join(path) + payload


def rx_frame(raw, snr=10.0, rssi=-80):
    return bytes([P.PUSH_RX_LOG, int(snr * 4) & 0xFF, rssi & 0xFF]) + raw


def test_real_txt_msg():
    pkt = decode_packet(REAL_TXT_MSG)
    assert pkt.route_name == "flood"
    assert pkt.payload_name == "txt_msg"
    assert pkt.hops == 0
    # dest hash 0x15 (ZingerC3), src hash 0x93 (ZP69)
    assert pkt.payload[:2] == bytes([0x15, 0x93])


def test_real_path_packet():
    pkt = decode_packet(REAL_PATH)
    assert pkt.route_name == "direct"
    assert pkt.payload_name == "path"


def test_advert_with_path():
    pkt = decode_packet(make_advert())
    assert pkt.is_flood and pkt.hops == 2 and pkt.path_hex == "aa,bb"
    a = pkt.advert
    assert a.node_type == "repeater" and a.name == "Test Rptr"
    assert a.lat == pytest.approx(41.7658) and a.lon == pytest.approx(-72.6734)


def test_multibyte_path_hashes():
    raw = make_advert(path=(b"\xaa\x01", b"\xbb\x02"))
    raw = raw[:1] + bytes([(1 << 6) | 2]) + raw[2:]  # hash size 2, 2 hops
    pkt = decode_packet(raw)
    assert pkt.hash_size == 2 and pkt.path_hex == "aa01,bb02"
    assert pkt.advert.name == "Test Rptr"


def test_truncated_raises():
    with pytest.raises(DecodeError):
        decode_packet(bytes([0x11, 0x05, 0xAA]))


def test_zero_location_means_unset():
    assert decode_packet(make_advert(latlon=(0, 0))).advert.lat is None


def test_rx_log_negative_snr():
    rx = P.parse_rx_log(bytes([0x88, 0xCA, 0xB0]) + REAL_TXT_MSG)
    assert rx.snr == -13.5 and rx.rssi == -80


def test_frame_reader_split_and_garbage():
    r = P.FrameReader()
    data = b"xx>" + struct.pack("<H", 3) + b"abc" + b">" + struct.pack("<H", 1)
    assert r.feed(data) == [b"abc"]
    assert r.feed(b"z") == [b"z"]


def test_handler_stores_routes(tmp_path):
    store = Store(tmp_path / "t.db")
    h = Handler(store)
    rpt = make_advert(pubkey=b"\xaa" + bytes(31), name="Hill Rptr", path=(), latlon=None)
    h.handle(rx_frame(rpt), at=1000)
    far = make_advert(path=(b"\xaa", b"\xcc"))
    h.handle(rx_frame(far), at=1001)
    h.handle(rx_frame(far), at=1002)  # same advert via the same route: one reception
    h.handle(rx_frame(make_advert(path=(b"\xdd",))), at=1003)  # same advert, shorter route
    h.handle(rx_frame(REAL_TXT_MSG), at=1004)

    node = store.db.execute("SELECT * FROM nodes WHERE name='Test Rptr'").fetchone()
    assert node["receptions"] == 2 and node["min_hops"] == 1
    assert store.db.execute("SELECT COUNT(*) FROM packets").fetchone()[0] == 5

    from meshcore_mapper.report import resolve_path

    assert resolve_path(store, "aa,cc") == "Hill Rptr -> #cc"


def test_older_advert_does_not_overwrite(tmp_path):
    store = Store(tmp_path / "t.db")
    h = Handler(store)
    h.handle(rx_frame(make_advert(ts=200, name="New")))
    h.handle(rx_frame(make_advert(ts=100, name="Old")))
    assert store.db.execute("SELECT name FROM nodes").fetchone()[0] == "New"


def test_dm_message_and_sync(tmp_path):
    store = Store(tmp_path / "t.db")
    sent = []
    h = Handler(store, send=sent.append)
    h.handle(bytes([P.PUSH_MSG_WAITING]))
    assert len(sent) == 1
    dm = bytes([0x10, 49, 0, 0]) + bytes.fromhex("930d693c1a35") + bytes([0, 0]) + struct.pack("<I", 5) + b"Hey buddy"
    h.handle(dm)
    assert len(sent) == 2  # asked for the next one
    h.handle(bytes([P.RESP_NO_MORE_MESSAGES]))
    row = store.db.execute("SELECT * FROM messages").fetchone()
    assert row["text"] == "Hey buddy" and row["sender_prefix"] == "930d693c1a35" and row["snr"] == 12.25
