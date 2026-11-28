//! Consistent database backups and backup verification.
//!
//! Uses SQLite's online backup API, so a backup taken while the listener is writing is still a
//! consistent snapshot (including anything still in mesh.db-wal). `.gz` output is gzip, as the
//! Python version writes it, so deploy/mesh-backup and mesh-restore work unchanged.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use flate2::read::MultiGzDecoder;
use flate2::{Compression, GzBuilder};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};

use crate::db::{self};

pub const REQUIRED_TABLES: [&str; 5] = ["meta", "nodes", "receptions", "packets", "messages"];

#[derive(Debug)]
pub struct BackupError(pub String);

impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for BackupError {}

fn err(s: impl Into<String>) -> BackupError {
    BackupError(s.into())
}

fn sqlite_msg(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(f, Some(m)) => {
            let _ = f;
            m.clone()
        }
        other => other.to_string(),
    }
}

fn is_gz(p: &Path) -> bool {
    p.extension().map(|e| e == "gz").unwrap_or(false)
}

fn open_ro(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
}

/// Write a consistent copy of src to dst (gzip-compressed if dst ends in .gz).
pub fn backup_db(src: &Path, dst: &Path) -> Result<Map<String, Value>, BackupError> {
    if !src.is_file() {
        return Err(err(format!("database not found: {}", src.display())));
    }
    let parent = match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    fs::create_dir_all(&parent).map_err(|e| err(e.to_string()))?;
    let tmp = tempfile::Builder::new().prefix("tmp").suffix(".db").tempfile_in(&parent).map_err(|e| err(e.to_string()))?;
    let tmp_path = tmp.path().to_path_buf();
    let result = (|| {
        {
            let source = open_ro(src).map_err(|e| err(sqlite_msg(&e)))?;
            let mut target = Connection::open(&tmp_path).map_err(|e| err(sqlite_msg(&e)))?;
            {
                let b = rusqlite::backup::Backup::new(&source, &mut target).map_err(|e| err(sqlite_msg(&e)))?;
                // All pages in one step, retrying while the source is busy (as Python's
                // Connection.backup(pages=-1) does).
                loop {
                    match b.step(-1).map_err(|e| err(sqlite_msg(&e)))? {
                        rusqlite::backup::StepResult::Done => break,
                        rusqlite::backup::StepResult::More => {}
                        _ => std::thread::sleep(std::time::Duration::from_millis(250)),
                    }
                }
            }
            // Self-contained file: no WAL sidecar needed.
            target.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(|e| err(sqlite_msg(&e)))?;
        }
        let mut info = verify_db(&tmp_path)?;
        let partial = dst.with_file_name(format!("{}.partial", dst.file_name().unwrap_or_default().to_string_lossy()));
        let copy = || -> io::Result<()> {
            if is_gz(dst) {
                let fname = partial.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let out = BufWriter::new(File::create(&partial)?);
                let mtime = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as u32)
                    .unwrap_or(0);
                let mut gz = GzBuilder::new().filename(fname).mtime(mtime).write(out, Compression::new(6));
                io::copy(&mut BufReader::new(File::open(&tmp_path)?), &mut gz)?;
                gz.finish()?.flush()?;
            } else {
                fs::copy(&tmp_path, &partial)?;
            }
            fs::rename(&partial, dst) // never leave a half-written backup under the final name
        };
        copy().map_err(|e| {
            let _ = fs::remove_file(&partial);
            err(e.to_string())
        })?;
        info.insert("file".into(), Value::String(dst.to_string_lossy().into_owned()));
        let size = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
        info.insert("bytes".into(), Value::from(size));
        Ok(info)
    })();
    drop(tmp); // removes the temporary copy
    result
}

/// Check a database (or .gz backup) is intact and is a meshcore-mapper database.
/// Returns counts on success.
pub fn verify_db(path: &Path) -> Result<Map<String, Value>, BackupError> {
    if !path.is_file() {
        return Err(err(format!("file not found: {}", path.display())));
    }
    if is_gz(path) {
        let tmp = tempfile::Builder::new().prefix("tmp").suffix(".db").tempfile().map_err(|e| err(e.to_string()))?;
        {
            let f = File::open(path).map_err(|e| err(e.to_string()))?;
            let mut dec = MultiGzDecoder::new(BufReader::new(f));
            let mut out = BufWriter::new(File::create(tmp.path()).map_err(|e| err(e.to_string()))?);
            io::copy(&mut dec, &mut out).map_err(|e| err(format!("not a valid gzip file: {e}")))?;
            out.flush().map_err(|e| err(e.to_string()))?;
        }
        return verify_db(tmp.path());
    }
    let conn = open_ro(path).map_err(|e| err(format!("cannot open: {}", sqlite_msg(&e))))?;
    let result: String = match conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)) {
        Ok(r) => r,
        Err(e) => return Err(err(format!("not a SQLite database: {}", sqlite_msg(&e)))),
    };
    if result != "ok" {
        return Err(err(format!("integrity check failed: {result}")));
    }
    let tables: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'").map_err(|e| err(sqlite_msg(&e)))?;
        let v = st
            .query_map([], |r| r.get(0))
            .and_then(|it| it.collect::<rusqlite::Result<Vec<String>>>())
            .map_err(|e| err(sqlite_msg(&e)))?;
        v
    };
    let mut missing: Vec<&str> = REQUIRED_TABLES.iter().copied().filter(|t| !tables.iter().any(|x| x == t)).collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(err(format!("not a meshcore-mapper database (missing tables: {})", missing.join(", "))));
    }
    let count = |t: &str| -> Result<Value, BackupError> {
        db::scalar(&conn, &format!("SELECT COUNT(*) FROM {t}"), []).map_err(|e| err(sqlite_msg(&e)))
    };
    let mut info = Map::new();
    info.insert("nodes".into(), count("nodes")?);
    info.insert("receptions".into(), count("receptions")?);
    info.insert("packets".into(), count("packets")?);
    info.insert("messages".into(), count("messages")?);
    info.insert(
        "last_packet_at".into(),
        db::scalar(&conn, "SELECT MAX(heard_at) FROM packets", []).map_err(|e| err(sqlite_msg(&e)))?,
    );
    Ok(info)
}

/// `" ".join(f"{k}={v}" for k, v in info.items())`
pub fn format_info(info: &Map<String, Value>) -> String {
    info.iter().map(|(k, v)| format!("{}={}", k, crate::pyfmt::py_str(v))).collect::<Vec<_>>().join(" ")
}
