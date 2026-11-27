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

-- Channels configured on the radio. The channel key is never stored; `hash` is the
-- 1-byte channel ID (first byte of sha256(key)) that group packets carry on the air.
CREATE TABLE IF NOT EXISTS channels (
    idx         INTEGER PRIMARY KEY,
    name        TEXT NOT NULL,
    hash        TEXT,
    updated_at  REAL NOT NULL
);

-- Web logins (send features). Only a SHA-256 of the session token is stored.
CREATE TABLE IF NOT EXISTS sessions (
    token_hash   TEXT PRIMARY KEY,
    created_at   REAL NOT NULL,
    expires_at   REAL NOT NULL,
    must_change  INTEGER NOT NULL,
    client       TEXT
);

-- Messages written by the web page, sent by the listener (the only process using the radio).
-- status: queued -> sending -> sent -> delivered   (DMs; channel messages stop at sent)
--         any step -> failed (error says why)
CREATE TABLE IF NOT EXISTS outbox (
    id            INTEGER PRIMARY KEY,
    created_at    REAL NOT NULL,
    kind          TEXT NOT NULL,        -- 'dm' or 'channel'
    channel_idx   INTEGER,
    dest          TEXT,                 -- dm: 12-hex prefix of the recipient's public key
    text          TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'queued',
    attempts      INTEGER NOT NULL DEFAULT 0,
    expected_ack  TEXT,
    route         TEXT,                 -- 'direct' or 'flood', as reported by the radio
    sent_at       REAL,
    done_at       REAL,
    rtt_ms        INTEGER,
    error         TEXT,
    client        TEXT
);
CREATE INDEX IF NOT EXISTS outbox_status ON outbox(status);

-- Requests from the web page for the listener to run against the radio (e.g. read contacts).
CREATE TABLE IF NOT EXISTS radio_jobs (
    id          INTEGER PRIMARY KEY,
    kind        TEXT NOT NULL,          -- 'import_contacts', 'trace', 'discover', 'advert'
    status      TEXT NOT NULL DEFAULT 'queued',  -- queued -> running -> done | failed
    created_at  REAL NOT NULL,
    started_at  REAL,
    done_at     REAL,
    result      TEXT,                   -- JSON summary
    error       TEXT,
    client      TEXT
);

-- Sensor readings (CayenneLPP from the radio) plus storage use, one row per value.
-- node = first 12 hex of the reporting node's key; channel 0 = values the logger derives
-- itself (storage), channel 1 = the radio (battery, chip temperature), 2+ = attached sensors.
CREATE TABLE IF NOT EXISTS telemetry (
    id       INTEGER PRIMARY KEY,
    at       REAL NOT NULL,
    node     TEXT NOT NULL,
    channel  INTEGER NOT NULL,
    metric   TEXT NOT NULL,
    unit     TEXT,
    value    REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS telemetry_node_at ON telemetry(node, at);

-- Other nodes whose telemetry is logged, chosen on purpose from the map ("Log"). Nothing is
-- logged for a node that is not in this table; a one-off request only shows its answer.
CREATE TABLE IF NOT EXISTS telemetry_watch (
    node             TEXT PRIMARY KEY,   -- full public key
    added_at         REAL NOT NULL,
    client           TEXT,
    interval_s       INTEGER NOT NULL DEFAULT 3600,
    last_request_at  REAL
);
"""

# Columns added after v1 (added to existing databases by Store._migrate).
JOB_COLUMNS = {
    "target": "TEXT",  # node public key a trace/discovery is for
    "args": "TEXT",    # JSON details (e.g. the exact trace path)
}
NODE_COLUMNS = {
    "from_contacts": "INTEGER NOT NULL DEFAULT 0",  # 1 = in the radio's contact list at last import
    "contact_path": "TEXT",                         # radio's route to the node (radio side first); '' = direct
    "contact_synced_at": "REAL",
}

GROUP_PAYLOADS = ("grp_txt", "grp_data")


class Store:
    def __init__(self, path: str | Path) -> None:
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        self.db = sqlite3.connect(str(path))
        self.db.row_factory = sqlite3.Row
        self.db.execute("PRAGMA journal_mode=WAL")
        self.db.execute("PRAGMA foreign_keys=ON")
        self.db.executescript(SCHEMA)
        self._migrate()

    def _migrate(self) -> None:
        cols = {r[1] for r in self.db.execute("PRAGMA table_info(packets)")}
        if "channel_hash" not in cols:
            # v0.1 databases: add the column and fill it in from the stored raw packets.
            from .packets import DecodeError, decode_packet

            with self.db:
                try:
                    self.db.execute("ALTER TABLE packets ADD COLUMN channel_hash TEXT")
                except sqlite3.OperationalError as e:
                    if "duplicate column" not in str(e):
                        raise
                    return  # another process (listener vs web) migrated first
                rows = self.db.execute(
                    "SELECT id, raw FROM packets WHERE payload_type IN (?, ?)", GROUP_PAYLOADS
                ).fetchall()
                for pid, raw in rows:
                    try:
                        p = decode_packet(raw)
                    except DecodeError:
                        continue
                    if p.payload:
                        self.db.execute("UPDATE packets SET channel_hash = ? WHERE id = ?", (p.payload[:1].hex(), pid))
        self.db.execute("CREATE INDEX IF NOT EXISTS packets_channel_hash ON packets(channel_hash)")
        for table, columns in (("nodes", NODE_COLUMNS), ("radio_jobs", JOB_COLUMNS)):
            self._add_columns(table, columns)

    def _add_columns(self, table: str, columns: dict) -> None:
        have = {r[1] for r in self.db.execute(f"PRAGMA table_info({table})")}
        for col, decl in columns.items():
            if col not in have:
                try:
                    with self.db:
                        self.db.execute(f"ALTER TABLE {table} ADD COLUMN {col} {decl}")
                except sqlite3.OperationalError as e:
                    if "duplicate column" not in str(e):  # listener and web may migrate at once
                        raise

    def close(self) -> None:
        self.db.close()

    # meta -----------------------------------------------------------------
    def watched(self, pubkey: str) -> bool:
        return self.db.execute("SELECT 1 FROM telemetry_watch WHERE node = ?", (pubkey,)).fetchone() is not None

    def record_telemetry(self, node: str, readings, at: float) -> int:
        """readings: (channel, metric, unit, value) tuples. Returns how many were stored."""
        rows = [(at, node, ch, metric, unit, value) for ch, metric, unit, value in readings]
        with self.db:
            self.db.executemany(
                "INSERT INTO telemetry(at, node, channel, metric, unit, value) VALUES (?, ?, ?, ?, ?, ?)", rows)
        return len(rows)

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
            channel_hash = None
            if pkt and pkt.payload_name in GROUP_PAYLOADS and pkt.payload:
                channel_hash = pkt.payload[:1].hex()
            self.db.execute(
                "INSERT INTO packets(heard_at, route, payload_type, hops, path, snr, rssi, raw, decode_error,"
                " channel_hash) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
                    channel_hash,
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

    def set_channel(self, idx: int, name: str | None, hash_hex: str | None, configured: bool) -> None:
        with self.db:
            if configured:
                self.db.execute(
                    "INSERT OR REPLACE INTO channels(idx, name, hash, updated_at) VALUES (?, ?, ?, ?)",
                    (idx, name or f"Channel {idx}", hash_hex, time.time()),
                )
            else:
                self.db.execute("DELETE FROM channels WHERE idx = ?", (idx,))

    # radio contact list ---------------------------------------------------
    def import_contact(self, c, now: float | None = None) -> str:
        """Store one contact from the radio. Returns 'new', 'updated' or 'unchanged'.

        Never overwrites name/type/location with older information: a contact only wins if its
        advert timestamp is newer than the newest advert we heard live.
        """
        now = now or time.time()
        key = c.pubkey.hex()
        ts = c.last_advert
        plausible = 1_600_000_000 < ts < now + 3600  # node clocks can be wrong
        seen = ts if plausible else now
        path = c.out_path_hex
        row = self.db.execute("SELECT last_advert_ts FROM nodes WHERE pubkey = ?", (key,)).fetchone()
        with self.db:
            if row is None:
                self.db.execute(
                    "INSERT INTO nodes(pubkey, name, node_type, lat, lon, first_heard, last_heard, last_advert_ts,"
                    " receptions, from_contacts, contact_path, contact_synced_at)"
                    " VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, 1, ?, ?)",
                    (key, c.name or None, c.node_type, c.lat, c.lon, seen, seen, ts, path, now),
                )
                return "new"
            newer = ts > (row["last_advert_ts"] or 0)
            self.db.execute(
                """UPDATE nodes SET from_contacts = 1, contact_path = :path, contact_synced_at = :now,
                       name      = CASE WHEN :newer AND :name IS NOT NULL THEN :name ELSE name END,
                       node_type = CASE WHEN :newer THEN :type ELSE node_type END,
                       lat       = CASE WHEN :newer AND :lat IS NOT NULL THEN :lat ELSE lat END,
                       lon       = CASE WHEN :newer AND :lat IS NOT NULL THEN :lon ELSE lon END,
                       last_advert_ts = CASE WHEN :newer THEN :ts ELSE last_advert_ts END,
                       last_heard = CASE WHEN :plausible THEN MAX(last_heard, :ts) ELSE last_heard END
                   WHERE pubkey = :key""",
                {"path": path, "now": now, "newer": int(newer), "name": c.name or None, "type": c.node_type,
                 "lat": c.lat, "lon": c.lon, "ts": ts, "plausible": int(plausible), "key": key},
            )
        return "updated" if newer else "unchanged"

    def queue_job(self, kind: str, client: str | None = None, target: str | None = None,
                  args: dict | None = None) -> int:
        """Queue a radio job, or return the id of one of the same kind (and target) that is
        already waiting or running."""
        row = self.db.execute(
            "SELECT id FROM radio_jobs WHERE kind = ? AND COALESCE(target, '') = ? AND status IN ('queued', 'running')"
            " ORDER BY id LIMIT 1", (kind, target or "")
        ).fetchone()
        if row:
            return row["id"]
        import json

        with self.db:
            cur = self.db.execute(
                "INSERT INTO radio_jobs(kind, created_at, client, target, args) VALUES (?, ?, ?, ?, ?)",
                (kind, time.time(), client, target, json.dumps(args) if args else None),
            )
        return cur.lastrowid

    def next_job(self):
        return self.db.execute("SELECT * FROM radio_jobs WHERE status = 'queued' ORDER BY id LIMIT 1").fetchone()

    def job_update(self, jid: int, **fields) -> None:
        cols = ", ".join(f"{k} = ?" for k in fields)
        with self.db:
            self.db.execute(f"UPDATE radio_jobs SET {cols} WHERE id = ?", (*fields.values(), jid))

    # outbox ---------------------------------------------------------------
    def queue_message(self, kind: str, text: str, channel_idx: int | None = None, dest: str | None = None,
                      client: str | None = None) -> int:
        with self.db:
            cur = self.db.execute(
                "INSERT INTO outbox(created_at, kind, channel_idx, dest, text, client) VALUES (?, ?, ?, ?, ?, ?)",
                (time.time(), kind, channel_idx, dest, text, client),
            )
        return cur.lastrowid

    def next_outbox(self):
        return self.db.execute("SELECT * FROM outbox WHERE status = 'queued' ORDER BY id LIMIT 1").fetchone()

    def outbox_update(self, oid: int, **fields) -> None:
        if not fields:
            return
        cols = ", ".join(f"{k} = ?" for k in fields)
        with self.db:
            self.db.execute(f"UPDATE outbox SET {cols} WHERE id = ?", (*fields.values(), oid))

    def outbox_recover(self) -> int:
        """At listener start: anything left mid-send by a previous run is marked failed rather
        than sent twice."""
        with self.db:
            cur = self.db.execute(
                "UPDATE outbox SET status = 'failed', done_at = ?, error = 'logger restarted while sending'"
                " WHERE status = 'sending'",
                (time.time(),),
            )
            self.db.execute(
                "UPDATE radio_jobs SET status = 'failed', done_at = ?, error = 'logger restarted while running'"
                " WHERE status = 'running'",
                (time.time(),),
            )
        return cur.rowcount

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
