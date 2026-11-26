"""Read-only web API for the map, plus an optional static/tiles server for development.

Production (as in taco-analyzer): Caddy serves web/ and tiles/ and reverse-proxies /api/*
to this process. Development: pass --static and --tiles and this serves everything,
including HTTP range requests, which PMTiles needs.
"""

from __future__ import annotations

import json
import logging
import mimetypes
import os
import re
import time
from collections import Counter
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

from . import report
from .geo import bearing_deg, compass, distance_km
from .store import Store

log = logging.getLogger("meshcore_mapper.web")
KM_PER_MILE = report.KM_PER_MILE
REPEATING_TYPES = ("repeater", "room")

mimetypes.add_type("text/javascript", ".mjs")
mimetypes.add_type("application/octet-stream", ".pmtiles")
mimetypes.add_type("application/x-protobuf", ".pbf")


class Resolver:
    """Maps path hashes to repeaters, built once per request."""

    def __init__(self, store: Store) -> None:
        self.by_prefix: dict[str, list[dict]] = {}
        for r in store.db.execute(
            "SELECT pubkey, name, node_type, lat, lon FROM nodes WHERE node_type IN (?, ?)", REPEATING_TYPES
        ):
            # Index every prefix length we might see (1-3 byte hashes).
            for n in (2, 4, 6):
                self.by_prefix.setdefault(r["pubkey"][:n], []).append(dict(r))

    def candidates(self, h: str) -> list[dict]:
        return self.by_prefix.get(h, [])

    def name(self, h: str) -> str:
        c = self.candidates(h)
        if not c:
            return f"#{h}"
        names = [x["name"] or x["pubkey"][:8] for x in c]
        return names[0] if len(names) == 1 else "|".join(names[:3]) + ("|..." if len(names) > 3 else "")

    def point(self, h: str) -> tuple[float, float] | None:
        """(lon, lat) of the hop if exactly one repeater has this hash and it shares a location."""
        c = self.candidates(h)
        if len(c) == 1 and c[0]["lat"] is not None:
            return (c[0]["lon"], c[0]["lat"])
        return None

    def hop(self, h: str) -> dict:
        """Everything known about one hop, for the route view.

        status: located     one repeater has this hash and it shares a location
                no-location one repeater has this hash, but it shares no location
                ambiguous   several repeaters share this hash
                unknown     no repeater with this hash has been heard yet
        """
        c = self.candidates(h)
        out = {"hash": h, "lat": None, "lon": None, "pubkey": None, "names": [x["name"] or x["pubkey"][:8] for x in c]}
        if not c:
            out["status"] = "unknown"
        elif len(c) > 1:
            out["status"] = "ambiguous"
        else:
            out["pubkey"] = c[0]["pubkey"]
            if c[0]["lat"] is None:
                out["status"] = "no-location"
            else:
                out["status"] = "located"
                out["lat"], out["lon"] = c[0]["lat"], c[0]["lon"]
        return out


def node_routes(store: Store, pubkey: str) -> dict | None:
    """One node and every distinct route it has been heard over, hop by hop."""
    node = store.db.execute("SELECT * FROM nodes WHERE pubkey = ?", (pubkey,)).fetchone()
    if not node:
        return None
    home = report.get_home(store)
    res = Resolver(store)
    routes = []
    for r in store.db.execute(
        """SELECT path, MIN(hops) hops, COUNT(*) heard, MAX(snr) best_snr, MAX(heard_at) last_heard,
                  MIN(heard_at) first_heard
           FROM receptions WHERE pubkey = ? GROUP BY path ORDER BY hops, heard DESC""",
        (pubkey,),
    ):
        routes.append(
            {
                "path": r["path"],
                "hops": [res.hop(h) for h in (r["path"].split(",") if r["path"] else [])],
                "heard": r["heard"],
                "best_snr": r["best_snr"],
                "first_heard": r["first_heard"],
                "last_heard": r["last_heard"],
            }
        )
    n = dict(node)
    if home and n["lat"] is not None:
        d = distance_km(home[0], home[1], n["lat"], n["lon"])
        n["miles"] = round(d / KM_PER_MILE, 1)
        n["dir"] = compass(bearing_deg(home[0], home[1], n["lat"], n["lon"]))
    return {
        "node": n,
        "home": {"lat": home[0], "lon": home[1]} if home else None,
        "routes": routes,
    }


def map_data(store: Store) -> dict:
    home = report.get_home(store)
    self_key = store.get_meta("self_pubkey") or ""
    res = Resolver(store)
    home_pt = (home[1], home[0]) if home else None

    best = {
        r["pubkey"]: r["path"]
        for r in store.db.execute(
            """SELECT pubkey, path FROM (
                   SELECT pubkey, path, ROW_NUMBER() OVER (PARTITION BY pubkey ORDER BY hops, snr DESC) rn
                   FROM receptions) WHERE rn = 1"""
        )
    }

    nodes, unlocated = [], []
    for r in store.db.execute("SELECT * FROM nodes WHERE pubkey != ? ORDER BY last_heard DESC", (self_key,)):
        path = best.get(r["pubkey"], "")
        hops = path.split(",") if path else []
        item = {
            "pubkey": r["pubkey"],
            "name": r["name"] or r["pubkey"][:12],
            "type": r["node_type"] or "?",
            "min_hops": r["min_hops"],
            "receptions": r["receptions"],
            "last_heard": r["last_heard"],
            "first_heard": r["first_heard"],
            "route": [res.name(h) for h in hops],
            "path": path,
        }
        if r["lat"] is None:
            unlocated.append(item)
            continue
        item["lat"], item["lon"] = r["lat"], r["lon"]
        if home:
            d = distance_km(home[0], home[1], r["lat"], r["lon"])
            item["miles"] = round(d / KM_PER_MILE, 1)
            item["dir"] = compass(bearing_deg(home[0], home[1], r["lat"], r["lon"]))
        # Route line: node -> each locatable repeater -> home. Unlocatable hops are skipped,
        # and the line is flagged incomplete so the page can draw it dashed.
        coords = [(r["lon"], r["lat"])]
        complete = True
        for h in hops:
            p = res.point(h)
            if p:
                coords.append(p)
            else:
                complete = False
        if home_pt:
            coords.append(home_pt)
        item["route_coords"] = coords
        item["route_complete"] = complete
        nodes.append(item)

    # Links: every hop-to-hop segment seen in any advert reception, where both ends are known.
    links: Counter = Counter()
    located = {x["pubkey"]: x for x in nodes}
    for (path, pubkey, n) in store.db.execute(
        "SELECT path, pubkey, COUNT(*) FROM receptions GROUP BY path, pubkey"
    ):
        origin = located.get(pubkey)
        pts = [(origin["lon"], origin["lat"]) if origin else None]
        pts += [res.point(h) for h in (path.split(",") if path else [])]
        pts.append(home_pt)
        for a, b in zip(pts, pts[1:]):
            if a and b and a != b:
                links[tuple(sorted((a, b)))] += n

    return {
        "generated_at": time.time(),
        "home": {"lat": home[0], "lon": home[1]} if home else None,
        "self": {"name": store.get_meta("self_name"), "radio": store.get_meta("radio")},
        "nodes": nodes,
        "unlocated": unlocated,
        "links": [{"a": a, "b": b, "count": c} for (a, b), c in links.most_common()],
        "stats": {
            "nodes": len(nodes) + len(unlocated),
            "located": len(nodes),
            "packets": store.db.execute("SELECT COUNT(*) FROM packets").fetchone()[0],
            "since": store.db.execute("SELECT MIN(heard_at) FROM packets").fetchone()[0],
            "messages": store.db.execute("SELECT COUNT(*) FROM messages").fetchone()[0],
        },
    }


def messages(store: Store, limit: int = 100) -> list[dict]:
    rows = store.db.execute("SELECT * FROM messages ORDER BY received_at DESC LIMIT ?", (limit,)).fetchall()
    out = []
    for r in rows:
        sender = None
        if r["sender_prefix"]:
            m = store.db.execute("SELECT name FROM nodes WHERE pubkey LIKE ?", (r["sender_prefix"] + "%",)).fetchone()
            sender = m["name"] if m else r["sender_prefix"]
        out.append({**dict(r), "sender": sender})
    return out


RANGE_RE = re.compile(r"bytes=(\d*)-(\d*)$")


def make_handler(db_path: str, static_dir: Path | None, tiles_dir: Path | None):
    class Handler(BaseHTTPRequestHandler):
        server_version = "meshcore-mapper"

        def log_message(self, fmt, *args):  # route through logging, quietly
            log.debug("%s %s", self.address_string(), fmt % args)

        def _json(self, obj, status=HTTPStatus.OK):
            body = json.dumps(obj, ensure_ascii=False).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            url = urlparse(self.path)
            path = url.path
            try:
                if path == "/api/node":
                    key = parse_qs(url.query).get("key", [""])[0].lower()
                    if not re.fullmatch(r"[0-9a-f]{64}", key):
                        return self._json({"error": "key must be a 64-char hex public key"}, HTTPStatus.BAD_REQUEST)
                    store = Store(db_path)
                    try:
                        d = node_routes(store, key)
                    finally:
                        store.close()
                    if d is None:
                        return self._json({"error": "unknown node"}, HTTPStatus.NOT_FOUND)
                    return self._json(d)
                if path == "/api/map":
                    store = Store(db_path)
                    try:
                        return self._json(map_data(store))
                    finally:
                        store.close()
                if path == "/api/messages":
                    store = Store(db_path)
                    try:
                        return self._json(messages(store))
                    finally:
                        store.close()
                if path == "/api/health":
                    return self._json({"ok": True})
                if path.startswith("/tiles/") and tiles_dir:
                    return self._file(tiles_dir, path[len("/tiles/"):])
                if static_dir and not path.startswith("/api/"):
                    return self._file(static_dir, path.lstrip("/") or "index.html")
                self.send_error(HTTPStatus.NOT_FOUND)
            except Exception:
                log.exception("request failed: %s", path)
                self._json({"error": "internal error"}, HTTPStatus.INTERNAL_SERVER_ERROR)

        def _file(self, root: Path, rel: str):
            from urllib.parse import unquote

            # Reject traversal by path segment rather than by resolving: the tiles folder may
            # legitimately contain symlinks/junctions to a shared basemap elsewhere.
            parts = [p for p in unquote(rel).replace("\\", "/").split("/") if p not in ("", ".")]
            if any(p == ".." or ":" in p for p in parts):
                return self.send_error(HTTPStatus.FORBIDDEN)
            target = root.joinpath(*parts) if parts else root
            if target.is_dir():
                target = target / "index.html"
            if not target.is_file():
                return self.send_error(HTTPStatus.NOT_FOUND)
            size = target.stat().st_size
            ctype = mimetypes.guess_type(target.name)[0] or "application/octet-stream"
            start, end = 0, size - 1
            m = RANGE_RE.match(self.headers.get("Range", ""))
            if m:
                a, b = m.groups()
                if a:
                    start, end = int(a), min(int(b), size - 1) if b else size - 1
                else:
                    start = max(size - int(b), 0)
                if start > end:
                    self.send_response(HTTPStatus.REQUESTED_RANGE_NOT_SATISFIABLE)
                    self.send_header("Content-Range", f"bytes */{size}")
                    self.end_headers()
                    return
                self.send_response(HTTPStatus.PARTIAL_CONTENT)
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            else:
                self.send_response(HTTPStatus.OK)
            self.send_header("Content-Type", ctype)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(end - start + 1))
            self.end_headers()
            with open(target, "rb") as fh:
                fh.seek(start)
                left = end - start + 1
                while left > 0:
                    chunk = fh.read(min(left, 1 << 16))
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    left -= len(chunk)

    return Handler


def serve(db_path: str, host: str, port: int, static_dir: str | None = None, tiles_dir: str | None = None) -> None:
    handler = make_handler(
        db_path,
        Path(static_dir) if static_dir else None,
        Path(tiles_dir) if tiles_dir else None,
    )
    httpd = ThreadingHTTPServer((host, port), handler)
    log.info("web on http://%s:%d (static=%s tiles=%s)", host, port, static_dir or "-", tiles_dir or "-")
    try:
        httpd.serve_forever()
    finally:
        httpd.server_close()


def default_static_dir() -> str | None:
    here = Path(__file__).resolve().parents[2] / "web"
    return str(here) if here.is_dir() else None


if __name__ == "__main__":  # pragma: no cover
    serve(os.environ.get("MESHCORE_MAPPER_DB", "data/mesh.db"), "127.0.0.1", 8081)
