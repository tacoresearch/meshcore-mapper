"""Build a database of made-up nodes for developing the map without a radio.

Every node here is fictional ("DEMO ..."): the real database only fills from what the radio hears.

    python tools/demo_db.py data/demo.db
    meshcore-mapper --db data/demo.db web --static web --tiles <tiles dir>
"""

import os
import random
import struct
import sys

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "src"))

from meshcore_mapper import protocol as P  # noqa: E402
from meshcore_mapper.listener import Handler  # noqa: E402
from meshcore_mapper.store import Store  # noqa: E402

HOME = (41.679614, -72.940745)

# (name, type, lat, lon) -- fictional, roughly placed on hills around the region
REPEATERS = [
    ("DEMO Talcott Rptr", 2, 41.79, -72.80),
    ("DEMO Tolland Rptr", 2, 41.87, -72.37),
    ("DEMO Worcester Hill", 2, 42.27, -71.80),
    ("DEMO Wachusett", 2, 42.49, -71.89),
    ("DEMO Monadnock", 2, 42.86, -72.11),
    ("DEMO Seacoast Rptr", 2, 43.07, -70.76),
    ("DEMO Providence", 2, 41.82, -71.41),
    ("DEMO Litchfield", 2, 41.75, -73.19),
    ("DEMO Hudson Valley", 2, 41.70, -73.92),
    ("DEMO Mt Greylock", 2, 42.64, -73.17),
    ("DEMO Sharon Room", 3, 41.88, -73.48),
    ("DEMO Hidden Ridge", 2, None, None),  # a repeater that shares no location
]
# In a route, "?" is a repeater ID that never advertised (unknown).
CHATS = [
    ("DEMO Portsmouth mobile", 1, 43.07, -70.76, [5, 4, 3, 2, 0]),
    ("DEMO Keene base", 1, 42.93, -72.28, [4, "?", 2, 0]),
    ("DEMO Newport", 1, 41.49, -71.31, [6, 1, 0]),
    ("DEMO Poughkeepsie", 1, 41.70, -73.92, [8, 7, 0]),
    ("DEMO Pittsfield", 1, 42.45, -73.25, [9, 11, 7, 0]),
    ("DEMO Boston", 1, 42.36, -71.06, [3, 2, 1, 0]),
    ("DEMO no-gps node", 1, None, None, [4, 3, 2, 0]),
    ("DEMO hiker", 1, None, None, ["?", 11, 7, 0]),
]


def key(seed: int) -> bytes:
    random.seed(seed)
    return bytes(random.randrange(256) for _ in range(32))


def advert(pub, ts, typ, lat, lon, name, path):
    flags = typ | 0x80 | (0x10 if lat is not None else 0)
    app = bytes([flags])
    if lat is not None:
        app += struct.pack("<ii", round(lat * 1e6), round(lon * 1e6))
    app += name.encode()
    payload = pub + struct.pack("<I", ts) + bytes(64) + app
    return bytes([0x01 | (0x04 << 2), len(path)]) + b"".join(path) + payload


def rx(raw, snr, rssi):
    return bytes([P.PUSH_RX_LOG, int(snr * 4) & 0xFF, rssi & 0xFF]) + raw


def main(out):
    if os.path.exists(out):
        os.remove(out)
    store = Store(out)
    store.set_meta("home", f"{HOME[0]},{HOME[1]}")
    store.set_meta("self_name", "DEMO listener")
    store.set_meta("radio", "910.525 MHz BW62.5 SF7 CR5 22 dBm")
    h = Handler(store)
    import time

    now = int(time.time())
    rkeys = [key(i + 1) for i in range(len(REPEATERS))]
    # repeaters: each heard via the chain back toward Talcott (index 0), which is heard direct
    chains = {0: [], 1: [0], 2: [1, 0], 3: [2, 1, 0], 4: [3, 2, 1, 0], 5: [4, 3, 2, 1, 0],
              6: [1, 0], 7: [0], 8: [7, 0], 9: [7, 0], 10: [7, 0], 11: [7, 0]}
    for i, (name, typ, lat, lon) in enumerate(REPEATERS):
        path = [rkeys[j][:1] for j in chains[i]]
        h.handle(rx(advert(rkeys[i], now - 3600, typ, lat, lon, name, path), 8 - len(path) * 2, -90), at=now - 3600 + i)
    used = {k[0] for k in rkeys}
    unknown = bytes([next(b for b in range(256) if b not in used)])
    hop = lambda j: unknown if j == "?" else rkeys[j][:1]  # noqa: E731
    for i, (name, typ, lat, lon, via) in enumerate(CHATS):
        pub = key(100 + i)
        path = [hop(j) for j in via]
        h.handle(rx(advert(pub, now - 600, typ, lat, lon, name, path), -5.5, -118), at=now - 600 + i)
        if i % 2 == 0:  # also heard over a second, longer route
            h.handle(rx(advert(pub, now - 600, typ, lat, lon, name, path + [rkeys[7][:1]]), -9, -121), at=now - 590 + i)
    # Chat: channel list as the radio reports it (keys are made up; only names/IDs are kept).
    h.start_channel_scan(3)
    for idx, name, k in ((0, "Public", bytes.fromhex("8b3387e9c5cdea6ac9e5edbaa115cd72")),
                         (1, "DEMO Hikers", b"\x42" * 16), (2, "", bytes(16))):
        h.handle(bytes([P.RESP_CHANNEL_INFO, idx]) + name.encode().ljust(32, b"\0") + k)

    def chan(idx, text, at):
        h.handle(bytes([P.RESP_CHANNEL_MSG_V3, 40, 0, 0, idx, 2, 0]) + struct.pack("<I", int(at)) + text.encode(), at=at)

    def dm(i, text, at):
        h.handle(bytes([P.RESP_CONTACT_MSG_V3, 36, 0, 0]) + key(100 + i)[:6] + bytes([1, 0]) + struct.pack("<I", int(at)) + text.encode(), at=at)

    t0 = now - 2 * 86400
    for k, (who, text) in enumerate([
        ("DEMO Keene base", "Morning mesh! Anyone hearing Monadnock today?"),
        ("DEMO Boston", "Loud and clear from Boston, 3 hops"),
        ("DEMO Newport", "Newport checking in 👋"),
        ("DEMO Keene base", "Nice. New antenna is up on the barn"),
        ("DEMO Pittsfield", "Greylock path is slow tonight, lots of retries"),
        ("DEMO Boston", "<b>not bold</b> & not a tag: should show as plain text"),
    ]):
        chan(0, f"{who}: {text}", t0 + k * 5400 + (86400 if k >= 3 else 0))
    chan(1, "DEMO hiker: summit at 2pm, signal great up here", now - 7200)
    chan(1, "DEMO Keene base: copy, enjoy the view", now - 7000)
    dm(5, "Hey, are you the new node near Bristol?", now - 5000)
    dm(5, "Welcome to the mesh!", now - 4900)
    dm(1, "Can you relay to Keene?", now - 900)
    # Group traffic on a channel this radio has no key for (ID 7a), and on Public (11).
    for j in range(4):
        h.handle(rx(bytes([0x01 | (0x05 << 2), 0x00, 0x7A]) + bytes(40), -7, -115), at=now - 3000 + j * 400)
    h.handle(rx(bytes([0x01 | (0x05 << 2), 0x00, 0x11]) + bytes(40), -3, -110), at=now - 60)
    print(f"wrote {out}: {store.db.execute('select count(*) from nodes').fetchone()[0]} demo nodes")
    store.close()


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "data/demo.db")
