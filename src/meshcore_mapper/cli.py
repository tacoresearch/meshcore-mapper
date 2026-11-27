from __future__ import annotations

import argparse
import logging
import os
import sys

from . import listener, report
from .store import Store

DEFAULT_DB = os.environ.get("MESHCORE_MAPPER_DB", "data/mesh.db")
DEFAULT_PORT = os.environ.get("MESHCORE_MAPPER_PORT", "COM3" if os.name == "nt" else "/dev/ttyACM0")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="meshcore-mapper", description="Log a MeshCore mesh and map its reach.")
    ap.add_argument("--db", default=DEFAULT_DB, help=f"SQLite database (default {DEFAULT_DB}, env MESHCORE_MAPPER_DB)")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("listen", help="connect to the radio and log forever")
    p.add_argument("--port", default=DEFAULT_PORT, help=f"serial port (default {DEFAULT_PORT}, env MESHCORE_MAPPER_PORT)")
    p.add_argument("--baud", type=int, default=115200)

    p = sub.add_parser("replay", help="load a capture file made by tools/capture_raw.py")
    p.add_argument("file")

    p = sub.add_parser("set-home", help="set the listening location used for distances")
    p.add_argument("lat", type=float)
    p.add_argument("lon", type=float)

    p = sub.add_parser("reach", help="furthest nodes heard")
    p.add_argument("-n", "--limit", type=int, default=25)
    p.add_argument("--by", choices=["distance", "hops"], default="distance")
    p.add_argument("--type", choices=["chat", "repeater", "room", "sensor"])

    p = sub.add_parser("paths", help="every route seen to a node")
    p.add_argument("node", help="name fragment or pubkey prefix")

    sub.add_parser("summary", help="overview of what has been collected")

    p = sub.add_parser("web", help="serve the map API (and, for development, the page and tiles)")
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--port", type=int, default=8081)
    p.add_argument("--static", help="serve the map page from this folder (dev; Caddy does this in production)")
    p.add_argument("--tiles", help="serve basemap tiles/fonts/sprites from this folder (dev)")

    p = sub.add_parser("backup", help="write a consistent copy of the database (safe while the listener runs)")
    p.add_argument("out", help="backup file; ends in .gz to compress")

    p = sub.add_parser("verify", help="check a database or backup is intact; exit 1 if not")
    p.add_argument("file")

    sub.add_parser("reset-password",
                   help="web login back to the default password (must be changed at next login); ends all sessions")

    args = ap.parse_args(argv)
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")  # node names are full of emoji

    # These must not create or touch a database as a side effect.
    if args.cmd in ("backup", "verify"):
        from .backup import BackupError, backup_db, verify_db

        try:
            info = backup_db(args.db, args.out) if args.cmd == "backup" else verify_db(args.file)
        except BackupError as e:
            print(f"{args.cmd} FAILED: {e}", file=sys.stderr)
            return 1
        print(" ".join(f"{k}={v}" for k, v in info.items()))
        return 0

    store = Store(args.db)
    try:
        if args.cmd == "listen":
            import signal

            # systemd stops the service with SIGTERM. Turn it into a normal exit so the radio
            # link is closed properly (a Bluetooth link left open keeps the radio "connected").
            def _stop(signum, frame):
                raise SystemExit(0)

            signal.signal(signal.SIGTERM, _stop)
            listener.run(args.port, store, args.baud)
        elif args.cmd == "replay":
            with open(args.file, encoding="utf-8") as fh:
                print(listener.replay(fh, store))
        elif args.cmd == "set-home":
            store.set_meta("home", f"{args.lat},{args.lon}")
            print(f"home set to {args.lat},{args.lon}")
        elif args.cmd == "reach":
            rows = report.reach(store, args.limit, args.type, args.by)
            print(report.format_reach(store, rows))
        elif args.cmd == "paths":
            matches = store.find_nodes(args.node)
            if not matches:
                print(f"no node matching {args.node!r}")
                return 1
            for i, m in enumerate(matches[:5]):
                if i:
                    print()
                print(report.format_paths(store, m["pubkey"]))
        elif args.cmd == "summary":
            print(report.summary(store))
        elif args.cmd == "reset-password":
            from . import auth

            auth.reset_password(store)
            print(f"web password reset to the default ({auth.DEFAULT_PASSWORD}); it must be changed at the next login")
        elif args.cmd == "web":
            from . import web

            store.close()  # the web server opens its own connection per request
            web.serve(args.db, args.host, args.port, args.static, args.tiles)
    except KeyboardInterrupt:
        pass
    finally:
        store.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
