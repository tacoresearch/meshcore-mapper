"""SQLite storage.

Tables
  nodes       one row per public key: latest name/type/location, first/last heard
  receptions  every advert reception: which route (path) it took to reach us, SNR/RSSI
  packets     every raw packet heard (any type), for later analysis
  messages    decrypted DMs to our node and channel messages
  meta        key/value (home location, our node's identity)
"""

from __future__ import annotations

import sqlite3
import time
from pathlib import Path

from .packets import Packet
from .protocol import RxLog, TextMessage

SCHEMA = """
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT
);

CREATE TABLE IF NOT EXISTS nodes (
    pubkey          TEXT PRIMARY KEY,
    name            TEXT,
    node_type       TEXT,
    lat             REAL,
    lon             REAL,
    first_heard     REAL NOT NULL,
    last_heard      REAL NOT NULL,
    last_advert_ts  INTEGER,
    receptions      INTEGER NOT NULL DEFAULT 0,
    min_hops        INTEGER
);
CREATE INDEX IF NOT EXISTS nodes_prefix ON nodes(substr(pubkey, 1, 2));

CREATE TABLE IF NOT EXISTS receptions (
    id          INTEGER PRIMARY KEY,
    pubkey      TEXT NOT NULL REFERENCES nodes(pubkey),
    advert_ts   INTEGER NOT NULL,
    heard_at    REAL NOT NULL,
    route       TEXT NOT NULL,
    hash_size   INTEGER NOT NULL,
    hops        INTEGER NOT NULL,
    path        TEXT NOT NULL,     -- comma-separated hex repeater hashes, origin side first
    snr         REAL,
    rssi        INTEGER,
    lat         REAL,
    lon         REAL,
    name        TEXT,
    UNIQUE (pubkey, advert_ts, path)
);
CREATE INDEX IF NOT EXISTS receptions_pubkey ON receptions(pubkey);

CREATE TABLE IF NOT EXISTS packets (
    id            INTEGER PRIMARY KEY,
    heard_at      REAL NOT NULL,
    route         TEXT,
    payload_type  TEXT,
    hops          INTEGER,
    path          TEXT,
    snr           REAL,
    rssi          INTEGER,
    raw           BLOB NOT NULL,
    decode_error  TEXT
);
CREATE INDEX IF NOT EXISTS packets_heard_at ON packets(heard_at);

CREATE TABLE IF NOT EXISTS messages (
    id             INTEGER PRIMARY KEY,
    received_at    REAL NOT NULL,
    kind           TEXT NOT NULL,       -- 'dm' or 'channel'
    channel_idx    INTEGER,
    sender_prefix  TEXT,                -- dm: first 6 bytes of sender pubkey (hex)
    sender_ts      INTEGER,
    hops           INTEGER,
    snr            REAL,
    text           TEXT NOT NULL
);
"""


class Store:
    def __init__(self, path: str | Path) -> None:
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        self.db = sqlite3.connect(str(path))
        self.db.row_factory = sqlite3.Row
        self.db.execute("PRAGMA journal_mode=WAL")
        self.db.execute("PRAGMA foreign_keys=ON")
        self.db.executescript(SCHEMA)

    def close(self) -> None:
        self.db.close()

    # meta -----------------------------------------------------------------
    def set_meta(self, key: str, value: str) -> None:
        with self.db:
            self.db.execute("INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)", (key, value))

    def get_meta(self, key: str) -> str | None:
        row = self.db.execute("SELECT value FROM meta WHERE key = ?", (key,)).fetchone()
        return row[0] if row else None

    # writes ---------------------------------------------------------------
    def record_packet(self, rx: RxLog, pkt: Packet | None, error: str | None, heard_at: float | None = None) -> None:
        heard_at = heard_at or time.time()
        with self.db:
            self.db.execute(
                "INSERT INTO packets(heard_at, route, payload_type, hops, path, snr, rssi, raw, decode_error)"
                " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    heard_at,
                    pkt.route_name if pkt else None,
                    pkt.payload_name if pkt else None,
                    pkt.hops if pkt else None,
                    pkt.path_hex if pkt else None,
                    rx.snr,
                    rx.rssi,
                    rx.raw,
                    error,
                ),
            )
            if pkt and pkt.advert:
                self._record_advert(rx, pkt, heard_at)

    def _record_advert(self, rx: RxLog, pkt: Packet, heard_at: float) -> bool:
        """Returns True if this (node, advert, path) combination is new."""
        adv = pkt.advert
        key = adv.pubkey_hex
        self.db.execute(
            "INSERT INTO nodes(pubkey, first_heard, last_heard) VALUES (?, ?, ?) ON CONFLICT(pubkey) DO NOTHING",
            (key, heard_at, heard_at),
        )
        cur = self.db.execute(
            "INSERT OR IGNORE INTO receptions(pubkey, advert_ts, heard_at, route, hash_size, hops, path,"
            " snr, rssi, lat, lon, name) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                key,
                adv.timestamp,
                heard_at,
                pkt.route_name,
                pkt.hash_size,
                pkt.hops,
                pkt.path_hex,
                rx.snr,
                rx.rssi,
                adv.lat,
                adv.lon,
                adv.name,
            ),
        )
        # Only let a newer advert overwrite name/location (adverts can be replayed late by the mesh).
        self.db.execute(
            """
            UPDATE nodes SET
                last_heard = MAX(last_heard, :heard_at),
                receptions = receptions + :new,
                min_hops   = MIN(COALESCE(min_hops, :hops), :hops),
                name       = CASE WHEN :ts >= COALESCE(last_advert_ts, 0) THEN COALESCE(:name, name) ELSE name END,
                node_type  = CASE WHEN :ts >= COALESCE(last_advert_ts, 0) THEN :type ELSE node_type END,
                lat        = CASE WHEN :ts >= COALESCE(last_advert_ts, 0) AND :lat IS NOT NULL THEN :lat ELSE lat END,
                lon        = CASE WHEN :ts >= COALESCE(last_advert_ts, 0) AND :lat IS NOT NULL THEN :lon ELSE lon END,
                last_advert_ts = MAX(COALESCE(last_advert_ts, 0), :ts)
            WHERE pubkey = :key
            """,
            {
                "heard_at": heard_at,
                "new": cur.rowcount,
                "hops": pkt.hops,
                "ts": adv.timestamp,
                "name": adv.name,
                "type": adv.node_type,
                "lat": adv.lat,
                "lon": adv.lon,
                "key": key,
            },
        )
        return cur.rowcount > 0

    def record_message(self, msg: TextMessage, received_at: float | None = None) -> None:
        with self.db:
            self.db.execute(
                "INSERT INTO messages(received_at, kind, channel_idx, sender_prefix, sender_ts, hops, snr, text)"
                " VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    received_at or time.time(),
                    msg.kind,
                    msg.channel_idx,
                    msg.sender_prefix.hex() if msg.sender_prefix else None,
                    msg.sender_ts,
                    msg.hops,
                    msg.snr,
                    msg.text,
                ),
            )

    # reads ----------------------------------------------------------------
    def nodes_with_prefix(self, prefix_hex: str) -> list[sqlite3.Row]:
        return self.db.execute(
            "SELECT * FROM nodes WHERE pubkey LIKE ? ORDER BY node_type = 'repeater' DESC, last_heard DESC",
            (prefix_hex.lower() + "%",),
        ).fetchall()

    def find_nodes(self, query: str) -> list[sqlite3.Row]:
        q = query.lower()
        return self.db.execute(
            "SELECT * FROM nodes WHERE pubkey LIKE ? OR lower(name) LIKE ? ORDER BY last_heard DESC",
            (q + "%", "%" + q + "%"),
        ).fetchall()
