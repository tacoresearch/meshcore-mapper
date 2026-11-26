"""Consistent database backups and backup verification.

Uses SQLite's online backup API, so a backup taken while the listener is writing is still a
consistent snapshot. Copying mesh.db with cp while it is in use can produce a corrupt copy
(and misses anything still in mesh.db-wal).
"""

from __future__ import annotations

import gzip
import os
import shutil
import sqlite3
import tempfile
from pathlib import Path

REQUIRED_TABLES = {"meta", "nodes", "receptions", "packets", "messages"}


class BackupError(Exception):
    pass


def backup_db(src: str | Path, dst: str | Path) -> dict:
    """Write a consistent copy of src to dst (gzip-compressed if dst ends in .gz)."""
    src, dst = Path(src), Path(dst)
    if not src.is_file():
        raise BackupError(f"database not found: {src}")
    dst.parent.mkdir(parents=True, exist_ok=True)
    tmp_fd, tmp_name = tempfile.mkstemp(suffix=".db", dir=dst.parent)
    os.close(tmp_fd)
    try:
        source = sqlite3.connect(f"file:{src.as_posix()}?mode=ro", uri=True)
        target = sqlite3.connect(tmp_name)
        try:
            source.backup(target)
            # Self-contained file: no WAL sidecar needed.
            target.execute("PRAGMA journal_mode=DELETE")
        finally:
            target.close()
            source.close()
        info = verify_db(tmp_name)
        partial = dst.with_name(dst.name + ".partial")
        if dst.suffix == ".gz":
            with open(tmp_name, "rb") as fin, gzip.open(partial, "wb", compresslevel=6) as fout:
                shutil.copyfileobj(fin, fout)
        else:
            shutil.copyfile(tmp_name, partial)
        os.replace(partial, dst)  # never leave a half-written backup under the final name
    finally:
        if os.path.exists(tmp_name):
            os.remove(tmp_name)
    info["file"] = str(dst)
    info["bytes"] = dst.stat().st_size
    return info


def verify_db(path: str | Path) -> dict:
    """Check a database (or .gz backup) is intact and is a meshcore-mapper database.

    Returns counts on success, raises BackupError otherwise.
    """
    path = Path(path)
    if not path.is_file():
        raise BackupError(f"file not found: {path}")
    if path.suffix == ".gz":
        fd, tmp = tempfile.mkstemp(suffix=".db")
        os.close(fd)
        try:
            try:
                with gzip.open(path, "rb") as fin, open(tmp, "wb") as fout:
                    shutil.copyfileobj(fin, fout)
            except (OSError, EOFError) as e:
                raise BackupError(f"not a valid gzip file: {e}") from e
            return verify_db(tmp)
        finally:
            os.remove(tmp)

    try:
        db = sqlite3.connect(f"file:{path.as_posix()}?mode=ro", uri=True)
    except sqlite3.Error as e:
        raise BackupError(f"cannot open: {e}") from e
    try:
        try:
            result = db.execute("PRAGMA integrity_check").fetchone()[0]
        except sqlite3.DatabaseError as e:
            raise BackupError(f"not a SQLite database: {e}") from e
        if result != "ok":
            raise BackupError(f"integrity check failed: {result}")
        tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        missing = REQUIRED_TABLES - tables
        if missing:
            raise BackupError(f"not a meshcore-mapper database (missing tables: {', '.join(sorted(missing))})")
        count = lambda t: db.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0]  # noqa: E731
        last = db.execute("SELECT MAX(heard_at) FROM packets").fetchone()[0]
        return {
            "nodes": count("nodes"),
            "receptions": count("receptions"),
            "packets": count("packets"),
            "messages": count("messages"),
            "last_packet_at": last,
        }
    finally:
        db.close()
