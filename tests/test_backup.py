import gzip
import sqlite3
import threading

import pytest

from meshcore_mapper.backup import BackupError, backup_db, verify_db
from meshcore_mapper.cli import main
from meshcore_mapper.listener import Handler
from meshcore_mapper.store import Store

from test_decode import make_advert, rx_frame


def populated(path, n=3):
    store = Store(path)
    h = Handler(store)
    for i in range(n):
        h.handle(rx_frame(make_advert(pubkey=bytes([i + 1]) * 32, name=f"N{i}", path=())))
    return store


@pytest.mark.parametrize("name", ["b.db", "b.db.gz"])
def test_backup_roundtrip(tmp_path, name):
    populated(tmp_path / "mesh.db").close()
    info = backup_db(tmp_path / "mesh.db", tmp_path / "out" / name)
    assert info["nodes"] == 3 and info["packets"] == 3
    assert verify_db(tmp_path / "out" / name)["nodes"] == 3
    assert not list((tmp_path / "out").glob("*.partial"))


def test_backup_includes_uncheckpointed_wal(tmp_path):
    # Rows still sitting in mesh.db-wal (writer connection open) must be in the backup.
    store = populated(tmp_path / "mesh.db")
    assert (tmp_path / "mesh.db-wal").exists()
    info = backup_db(tmp_path / "mesh.db", tmp_path / "b.db")
    store.close()
    assert info["nodes"] == 3


def test_backup_while_writing(tmp_path):
    store = populated(tmp_path / "mesh.db", n=1)
    stop = threading.Event()

    def writer():
        s = Store(tmp_path / "mesh.db")
        h = Handler(s)
        i = 10
        while not stop.is_set():
            h.handle(rx_frame(make_advert(pubkey=bytes([i % 250 + 1]) * 32, ts=i, name=f"W{i}", path=())))
            i += 1
        s.close()

    t = threading.Thread(target=writer)
    t.start()
    try:
        for k in range(5):
            info = backup_db(tmp_path / "mesh.db", tmp_path / f"b{k}.db.gz")
            assert info["nodes"] >= 1
    finally:
        stop.set()
        t.join()
        store.close()


def test_verify_rejects_bad_files(tmp_path):
    (tmp_path / "junk.db").write_bytes(b"not a database at all" * 100)
    with pytest.raises(BackupError, match="not a SQLite database"):
        verify_db(tmp_path / "junk.db")

    (tmp_path / "junk.db.gz").write_bytes(b"\x1f\x8b garbage")
    with pytest.raises(BackupError, match="gzip"):
        verify_db(tmp_path / "junk.db.gz")

    db = sqlite3.connect(tmp_path / "other.db")
    db.execute("CREATE TABLE something (x)")
    db.commit()
    db.close()
    with pytest.raises(BackupError, match="missing tables"):
        verify_db(tmp_path / "other.db")

    populated(tmp_path / "mesh.db").close()
    backup_db(tmp_path / "mesh.db", tmp_path / "good.db.gz")
    raw = gzip.decompress((tmp_path / "good.db.gz").read_bytes())
    (tmp_path / "truncated.db.gz").write_bytes(gzip.compress(raw[: len(raw) // 2]))
    with pytest.raises(BackupError):
        verify_db(tmp_path / "truncated.db.gz")

    with pytest.raises(BackupError, match="not found"):
        backup_db(tmp_path / "missing.db", tmp_path / "x.db")


def test_cli_backup_does_not_create_db(tmp_path, capsys):
    assert main(["--db", str(tmp_path / "nope.db"), "backup", str(tmp_path / "b.db")]) == 1
    assert not (tmp_path / "nope.db").exists()
    populated(tmp_path / "mesh.db").close()
    assert main(["--db", str(tmp_path / "mesh.db"), "backup", str(tmp_path / "b.db.gz")]) == 0
    assert main(["--db", str(tmp_path / "unused.db"), "verify", str(tmp_path / "b.db.gz")]) == 0
    assert not (tmp_path / "unused.db").exists()
    assert "nodes=3" in capsys.readouterr().out
