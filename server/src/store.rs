//! SQLite storage. Same schema, indexes and migrations as the Python version, so either can
//! open a database the other wrote.
//!
//! Tables
//!   nodes       one row per public key: latest name/type/location, first/last heard
//!   receptions  every advert reception: which route (path) it took to reach us, SNR/RSSI
//!   packets     every raw packet heard (any type), for later analysis
//!   messages    decrypted DMs to our node and channel messages
//!   meta        key/value (home location, our node's identity)

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::types::Value as SqlValue;
use rusqlite::{named_params, params, params_from_iter, Connection, ErrorCode};
use serde_json::Value;

use crate::db::{self, Row, RowExt};
use crate::packets::{decode_packet, Packet};
use crate::protocol::{Contact, RxLog, TextMessage};
use crate::pyfmt;

pub const SCHEMA: &str = r#"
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
"#;

/// Columns added after v1 (added to existing databases by `migrate`).
pub const JOB_COLUMNS: &[(&str, &str)] = &[
    ("target", "TEXT"), // node public key a trace/discovery is for
    ("args", "TEXT"),   // JSON details (e.g. the exact trace path)
];
pub const NODE_COLUMNS: &[(&str, &str)] = &[
    ("from_contacts", "INTEGER NOT NULL DEFAULT 0"), // 1 = in the radio's contact list at last import
    ("contact_path", "TEXT"),                        // radio's route to the node (radio side first); '' = direct
    ("contact_synced_at", "REAL"),
];

pub const GROUP_PAYLOADS: [&str; 2] = ["grp_txt", "grp_data"];

/// Seconds since the epoch, as Python's `time.time()`.
pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn is_duplicate_column(e: &rusqlite::Error) -> bool {
    e.to_string().contains("duplicate column")
}

pub struct Store {
    pub db: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Store> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?; // Python sqlite3's default timeout
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        db.execute_batch(SCHEMA)?;
        let s = Store { db };
        s.migrate()?;
        Ok(s)
    }

    fn migrate(&self) -> Result<()> {
        let cols = self.columns("packets")?;
        if !cols.iter().any(|c| c == "channel_hash") {
            // v0.1 databases: add the column and fill it in from the stored raw packets.
            match self.db.execute_batch("ALTER TABLE packets ADD COLUMN channel_hash TEXT") {
                Ok(()) => {
                    let tx = self.db.unchecked_transaction()?;
                    let rows: Vec<(i64, Vec<u8>)> = {
                        let mut st = tx.prepare("SELECT id, raw FROM packets WHERE payload_type IN (?, ?)")?;
                        let r = st
                            .query_map(params![GROUP_PAYLOADS[0], GROUP_PAYLOADS[1]], |r| Ok((r.get(0)?, r.get(1)?)))?
                            .collect::<rusqlite::Result<_>>()?;
                        r
                    };
                    for (pid, raw) in rows {
                        let Ok(p) = decode_packet(&raw) else { continue };
                        if !p.payload.is_empty() {
                            tx.execute("UPDATE packets SET channel_hash = ? WHERE id = ?",
                                       params![hex::encode(&p.payload[..1]), pid])?;
                        }
                    }
                    tx.commit()?;
                }
                Err(e) if is_duplicate_column(&e) => return Ok(()), // another process migrated first
                Err(e) => return Err(e.into()),
            }
        }
        self.db.execute_batch("CREATE INDEX IF NOT EXISTS packets_channel_hash ON packets(channel_hash)")?;
        self.add_columns("nodes", NODE_COLUMNS)?;
        self.add_columns("radio_jobs", JOB_COLUMNS)?;
        Ok(())
    }

    fn columns(&self, table: &str) -> Result<Vec<String>> {
        let mut st = self.db.prepare(&format!("PRAGMA table_info({table})"))?;
        let v = st.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    fn add_columns(&self, table: &str, columns: &[(&str, &str)]) -> Result<()> {
        let have = self.columns(table)?;
        for (col, decl) in columns {
            if !have.iter().any(|c| c == col) {
                if let Err(e) = self.db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}")) {
                    if !is_duplicate_column(&e) {
                        return Err(e.into()); // listener and web may migrate at once
                    }
                }
            }
        }
        Ok(())
    }

    // meta -----------------------------------------------------------------
    pub fn watched(&self, pubkey: &str) -> Result<bool> {
        Ok(db::row(&self.db, "SELECT 1 FROM telemetry_watch WHERE node = ?", [pubkey])?.is_some())
    }

    /// readings: (channel, metric, unit, value). Returns how many were stored.
    pub fn record_telemetry(&self, node: &str, readings: &[(i64, String, String, f64)], at: f64) -> Result<usize> {
        let tx = self.db.unchecked_transaction()?;
        for (ch, metric, unit, value) in readings {
            tx.execute("INSERT INTO telemetry(at, node, channel, metric, unit, value) VALUES (?, ?, ?, ?, ?, ?)",
                       params![at, node, ch, metric, unit, value])?;
        }
        tx.commit()?;
        Ok(readings.len())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO meta(key, value) VALUES (?, ?)", params![key, value])?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(db::row(&self.db, "SELECT value FROM meta WHERE key = ?", [key])?
            .and_then(|r| r.s("value").map(|s| s.to_string())))
    }

    // writes ---------------------------------------------------------------
    pub fn record_packet(&self, rx: &RxLog, pkt: Option<&Packet>, error: Option<&str>, heard_at: Option<f64>) -> Result<()> {
        let heard_at = match heard_at {
            Some(t) if t != 0.0 => t,
            _ => now(),
        };
        let tx = self.db.unchecked_transaction()?;
        let mut channel_hash = None;
        if let Some(p) = pkt {
            if GROUP_PAYLOADS.contains(&p.payload_name().as_str()) && !p.payload.is_empty() {
                channel_hash = Some(hex::encode(&p.payload[..1]));
            }
        }
        tx.execute(
            "INSERT INTO packets(heard_at, route, payload_type, hops, path, snr, rssi, raw, decode_error, channel_hash) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                heard_at,
                pkt.map(|p| p.route_name()),
                pkt.map(|p| p.payload_name()),
                pkt.map(|p| p.hops() as i64),
                pkt.map(|p| p.path_hex()),
                rx.snr,
                rx.rssi,
                rx.raw,
                error,
                channel_hash
            ],
        )?;
        if let Some(p) = pkt {
            if p.advert.is_some() {
                record_advert(&tx, rx, p, heard_at)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_message(&self, msg: &TextMessage, received_at: Option<f64>) -> Result<()> {
        let at = match received_at {
            Some(t) if t != 0.0 => t,
            _ => now(),
        };
        self.db.execute(
            "INSERT INTO messages(received_at, kind, channel_idx, sender_prefix, sender_ts, hops, snr, text) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                at,
                msg.kind,
                msg.channel_idx,
                msg.sender_prefix.as_ref().filter(|p| !p.is_empty()).map(hex::encode),
                msg.sender_ts,
                msg.hops,
                msg.snr,
                msg.text
            ],
        )?;
        Ok(())
    }

    pub fn set_channel(&self, idx: i64, name: Option<&str>, hash_hex: Option<&str>, configured: bool) -> Result<()> {
        if configured {
            let name = match name {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => format!("Channel {idx}"),
            };
            self.db.execute("INSERT OR REPLACE INTO channels(idx, name, hash, updated_at) VALUES (?, ?, ?, ?)",
                            params![idx, name, hash_hex, now()])?;
        } else {
            self.db.execute("DELETE FROM channels WHERE idx = ?", [idx])?;
        }
        Ok(())
    }

    // radio contact list ---------------------------------------------------
    /// Store one contact from the radio. Returns "new", "updated" or "unchanged".
    ///
    /// Never overwrites name/type/location with older information: a contact only wins if its
    /// advert timestamp is newer than the newest advert we heard live.
    pub fn import_contact(&self, c: &Contact, now_: Option<f64>) -> Result<&'static str> {
        let now_ = match now_ {
            Some(t) if t != 0.0 => t,
            _ => now(),
        };
        let key = hex::encode(&c.pubkey);
        let ts = c.last_advert as i64;
        let plausible = 1_600_000_000.0 < ts as f64 && (ts as f64) < now_ + 3600.0; // node clocks can be wrong
        let seen: SqlValue = if plausible { SqlValue::Integer(ts) } else { SqlValue::Real(now_) };
        let path = c.out_path_hex();
        let name = if c.name.is_empty() { None } else { Some(c.name.as_str()) };
        let row = db::row(&self.db, "SELECT last_advert_ts FROM nodes WHERE pubkey = ?", [&key])?;
        let Some(row) = row else {
            self.db.execute(
                "INSERT INTO nodes(pubkey, name, node_type, lat, lon, first_heard, last_heard, last_advert_ts, \
                 receptions, from_contacts, contact_path, contact_synced_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, 1, ?, ?)",
                params![key, name, c.node_type, c.lat, c.lon, seen, seen, ts, path, now_],
            )?;
            return Ok("new");
        };
        let newer = ts > row.i("last_advert_ts").unwrap_or(0);
        self.db.execute(
            "UPDATE nodes SET from_contacts = 1, contact_path = :path, contact_synced_at = :now,
                       name      = CASE WHEN :newer AND :name IS NOT NULL THEN :name ELSE name END,
                       node_type = CASE WHEN :newer THEN :type ELSE node_type END,
                       lat       = CASE WHEN :newer AND :lat IS NOT NULL THEN :lat ELSE lat END,
                       lon       = CASE WHEN :newer AND :lat IS NOT NULL THEN :lon ELSE lon END,
                       last_advert_ts = CASE WHEN :newer THEN :ts ELSE last_advert_ts END,
                       last_heard = CASE WHEN :plausible THEN MAX(last_heard, :ts) ELSE last_heard END
                   WHERE pubkey = :key",
            named_params! {
                ":path": path, ":now": now_, ":newer": newer as i64, ":name": name, ":type": c.node_type,
                ":lat": c.lat, ":lon": c.lon, ":ts": ts, ":plausible": plausible as i64, ":key": key,
            },
        )?;
        Ok(if newer { "updated" } else { "unchanged" })
    }

    /// Queue a radio job, or return the id of one of the same kind (and target) that is
    /// already waiting or running.
    pub fn queue_job(&self, kind: &str, client: Option<&str>, target: Option<&str>, args: Option<&Value>) -> Result<i64> {
        if let Some(r) = db::row(
            &self.db,
            "SELECT id FROM radio_jobs WHERE kind = ? AND COALESCE(target, '') = ? AND status IN ('queued', 'running') \
             ORDER BY id LIMIT 1",
            params![kind, target.unwrap_or("")],
        )? {
            return Ok(r.i("id").unwrap_or(0));
        }
        let args = args.filter(|a| db::truthy(a)).map(pyfmt::dumps_db);
        self.db.execute(
            "INSERT INTO radio_jobs(kind, created_at, client, target, args) VALUES (?, ?, ?, ?, ?)",
            params![kind, now(), client, target, args],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn next_job(&self) -> Result<Option<Row>> {
        Ok(db::row(&self.db, "SELECT * FROM radio_jobs WHERE status = 'queued' ORDER BY id LIMIT 1", [])?)
    }

    pub fn job_update(&self, jid: i64, fields: &[(&str, SqlValue)]) -> Result<()> {
        update(&self.db, "radio_jobs", jid, fields)
    }

    // outbox ---------------------------------------------------------------
    pub fn queue_message(&self, kind: &str, text: &str, channel_idx: Option<i64>, dest: Option<&str>,
                         client: Option<&str>) -> Result<i64> {
        self.db.execute(
            "INSERT INTO outbox(created_at, kind, channel_idx, dest, text, client) VALUES (?, ?, ?, ?, ?, ?)",
            params![now(), kind, channel_idx, dest, text, client],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn next_outbox(&self) -> Result<Option<Row>> {
        Ok(db::row(&self.db, "SELECT * FROM outbox WHERE status = 'queued' ORDER BY id LIMIT 1", [])?)
    }

    pub fn outbox_update(&self, oid: i64, fields: &[(&str, SqlValue)]) -> Result<()> {
        if fields.is_empty() {
            return Ok(());
        }
        update(&self.db, "outbox", oid, fields)
    }

    /// At listener start: anything left mid-send by a previous run is marked failed rather
    /// than sent twice.
    pub fn outbox_recover(&self) -> Result<usize> {
        let tx = self.db.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE outbox SET status = 'failed', done_at = ?, error = 'logger restarted while sending' \
             WHERE status = 'sending'",
            [now()],
        )?;
        tx.execute(
            "UPDATE radio_jobs SET status = 'failed', done_at = ?, error = 'logger restarted while running' \
             WHERE status = 'running'",
            [now()],
        )?;
        tx.commit()?;
        Ok(n)
    }

    // reads ----------------------------------------------------------------
    pub fn nodes_with_prefix(&self, prefix_hex: &str) -> Result<Vec<Row>> {
        Ok(db::rows(
            &self.db,
            "SELECT * FROM nodes WHERE pubkey LIKE ? ORDER BY node_type = 'repeater' DESC, last_heard DESC",
            [format!("{}%", prefix_hex.to_lowercase())],
        )?)
    }

    pub fn find_nodes(&self, query: &str) -> Result<Vec<Row>> {
        let q = query.to_lowercase();
        Ok(db::rows(
            &self.db,
            "SELECT * FROM nodes WHERE pubkey LIKE ? OR lower(name) LIKE ? ORDER BY last_heard DESC",
            params![format!("{q}%"), format!("%{q}%")],
        )?)
    }
}

fn update(db: &Connection, table: &str, id: i64, fields: &[(&str, SqlValue)]) -> Result<()> {
    let cols = fields.iter().map(|(k, _)| format!("{k} = ?")).collect::<Vec<_>>().join(", ");
    let mut vals: Vec<SqlValue> = fields.iter().map(|(_, v)| v.clone()).collect();
    vals.push(SqlValue::Integer(id));
    db.execute(&format!("UPDATE {table} SET {cols} WHERE id = ?"), params_from_iter(vals))?;
    Ok(())
}

/// Returns true if this (node, advert, path) combination is new.
fn record_advert(db: &Connection, rx: &RxLog, pkt: &Packet, heard_at: f64) -> Result<bool> {
    let adv = pkt.advert.as_ref().expect("advert");
    let key = adv.pubkey_hex();
    db.execute(
        "INSERT INTO nodes(pubkey, first_heard, last_heard) VALUES (?, ?, ?) ON CONFLICT(pubkey) DO NOTHING",
        params![key, heard_at, heard_at],
    )?;
    let n = db.execute(
        "INSERT OR IGNORE INTO receptions(pubkey, advert_ts, heard_at, route, hash_size, hops, path, \
         snr, rssi, lat, lon, name) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            key,
            adv.timestamp,
            heard_at,
            pkt.route_name(),
            pkt.hash_size as i64,
            pkt.hops() as i64,
            pkt.path_hex(),
            rx.snr,
            rx.rssi,
            adv.lat,
            adv.lon,
            adv.name
        ],
    )?;
    // Only let a newer advert overwrite name/location (adverts can be replayed late by the mesh).
    db.execute(
        "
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
            ",
        named_params! {
            ":heard_at": heard_at, ":new": n as i64, ":hops": pkt.hops() as i64, ":ts": adv.timestamp,
            ":name": adv.name, ":type": adv.node_type, ":lat": adv.lat, ":lon": adv.lon, ":key": key,
        },
    )?;
    Ok(n > 0)
}

/// Convenience for building job/outbox updates.
pub fn sv_text(s: impl Into<String>) -> SqlValue {
    SqlValue::Text(s.into())
}
pub fn sv_real(x: f64) -> SqlValue {
    SqlValue::Real(x)
}
pub fn sv_int(x: i64) -> SqlValue {
    SqlValue::Integer(x)
}
pub fn sv_opt_text(s: Option<String>) -> SqlValue {
    s.map(SqlValue::Text).unwrap_or(SqlValue::Null)
}

/// True if the error is SQLite telling us the file is not a database.
pub fn is_not_a_db(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::NotADatabase)
}
