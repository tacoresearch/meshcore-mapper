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
from http.cookies import SimpleCookie
from urllib.parse import parse_qs, urlparse

from . import auth, report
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
    for r in routes:
        r["source"] = "advert"
    # The route the radio itself uses to reach this node (from its contact list).
    cpath = contact_route(node["contact_path"]) if node["from_contacts"] else None
    if cpath is not None and cpath not in {r["path"] for r in routes}:
        routes.append({
            "path": cpath,
            "hops": [res.hop(h) for h in (cpath.split(",") if cpath else [])],
            "heard": 0,
            "best_snr": None,
            "first_heard": None,
            "last_heard": node["contact_synced_at"],
            "source": "contacts",
        })
    n = dict(node)
    if home and n["lat"] is not None:
        d = distance_km(home[0], home[1], n["lat"], n["lon"])
        n["miles"] = round(d / KM_PER_MILE, 1)
        n["dir"] = compass(bearing_deg(home[0], home[1], n["lat"], n["lon"]))
    # What the route button will do, and the last result for this node.
    n["route_action"] = ("trace" if n["node_type"] == "repeater" and best_route(store, node) is not None
                         else "discover")
    return {
        "node": n,
        "home": {"lat": home[0], "lon": home[1]} if home else None,
        "routes": routes,
        "route_job": route_job_view(store, latest_route_job(store, pubkey)),
        "telemetry": node_telemetry(store, node),
    }


def contact_route(contact_path: str | None) -> str | None:
    """A contact's stored route (radio side first) as an origin-first path like advert paths.
    None = no known route. Direction checked against real data: see the 2026-11-27 log."""
    if contact_path is None:
        return None
    return ",".join(reversed(contact_path.split(","))) if contact_path else ""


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
        path = best.get(r["pubkey"])
        source = "advert"
        min_hops = r["min_hops"]
        if path is None:
            # Never heard live: fall back to the route in the radio's contact list, if any.
            source = "contacts" if r["from_contacts"] else "advert"
            path = contact_route(r["contact_path"])
            if path is not None and min_hops is None:
                min_hops = len(path.split(",")) if path else 0
            path = path or ""
        hops = path.split(",") if path else []
        item = {
            "pubkey": r["pubkey"],
            "name": r["name"] or r["pubkey"][:12],
            "type": r["node_type"] or "?",
            "min_hops": min_hops,
            "receptions": r["receptions"],
            "last_heard": r["last_heard"],
            "first_heard": r["first_heard"],
            "route": [res.name(h) for h in hops],
            "path": path,
            "source": source,  # 'advert' = heard live; 'contacts' = only from the radio's contact list
            "route_known": source == "advert" or r["contact_path"] is not None,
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


def _split_channel_text(text: str) -> tuple[str | None, str]:
    """Channel messages arrive as 'SenderName: message' (MeshCore puts the name in the text)."""
    name, sep, body = text.partition(": ")
    if sep and name and len(name) <= 40:
        return name, body
    return None, text


def _dm_name(store: Store, prefix: str) -> str:
    m = store.db.execute("SELECT name FROM nodes WHERE pubkey LIKE ?", (prefix + "%",)).fetchone()
    return m["name"] if m and m["name"] else f"#{prefix[:8]}"


class SenderLookup:
    """Which node sent a message, for the clickable names in the chat. Channel messages carry only
    the sender's name, so it is matched by name; when several nodes share it, the one heard most
    recently wins and `matches` says how many there were. DMs carry a key prefix."""

    def __init__(self, store: Store):
        self.store = store
        self.self_key = store.get_meta("self_pubkey") or ""
        self.cache: dict[tuple, dict | None] = {}

    def _info(self, rows) -> dict | None:
        rows = [r for r in rows if r["pubkey"] != self.self_key]
        if not rows:
            return None
        r = rows[0]
        return {"key": r["pubkey"], "name": r["name"], "type": r["node_type"] or "?",
                "located": r["lat"] is not None, "last_heard": r["last_heard"],
                "heard_live": r["receptions"] > 0, "matches": len(rows)}

    def by_name(self, name: str | None) -> dict | None:
        if not name:
            return None
        if ("n", name) not in self.cache:
            rows = self.store.db.execute(
                "SELECT * FROM nodes WHERE name = ? ORDER BY last_heard DESC", (name,)).fetchall()
            self.cache[("n", name)] = self._info(rows)
        return self.cache[("n", name)]

    def by_prefix(self, prefix: str) -> dict | None:
        if ("p", prefix) not in self.cache:
            rows = self.store.db.execute(
                "SELECT * FROM nodes WHERE pubkey LIKE ? ORDER BY last_heard DESC", (prefix + "%",)).fetchall()
            self.cache[("p", prefix)] = self._info(rows)
        return self.cache[("p", prefix)]


def chats(store: Store) -> dict:
    """Every known conversation: radio channels, channels heard but not readable, and DMs."""
    channels = []
    known_hashes = set()
    for c in store.db.execute("SELECT * FROM channels ORDER BY idx"):
        known_hashes.add(c["hash"])
        s = store.db.execute(
            "SELECT COUNT(*) n, MAX(received_at) last FROM messages WHERE kind='channel' AND channel_idx=?", (c["idx"],)
        ).fetchone()
        last = store.db.execute(
            "SELECT text FROM messages WHERE kind='channel' AND channel_idx=? ORDER BY received_at DESC LIMIT 1",
            (c["idx"],),
        ).fetchone()
        heard = store.db.execute("SELECT COUNT(*) FROM packets WHERE channel_hash=?", (c["hash"],)).fetchone()[0]
        channels.append(
            {"idx": c["idx"], "name": c["name"], "hash": c["hash"], "messages": s["n"], "last_at": s["last"],
             "last_text": last["text"] if last else None, "packets": heard}
        )
    # Channel messages stored before the channel list was read (or for a since-removed channel).
    for r in store.db.execute(
        "SELECT channel_idx, COUNT(*) n, MAX(received_at) last FROM messages WHERE kind='channel'"
        " AND channel_idx NOT IN (SELECT idx FROM channels) GROUP BY channel_idx"
    ):
        channels.append({"idx": r["channel_idx"], "name": f"Channel {r['channel_idx']}", "hash": None,
                         "messages": r["n"], "last_at": r["last"], "last_text": None, "packets": None})

    encrypted = [
        {"hash": r["channel_hash"], "packets": r["n"], "last_at": r["last"]}
        for r in store.db.execute(
            "SELECT channel_hash, COUNT(*) n, MAX(heard_at) last FROM packets"
            " WHERE channel_hash IS NOT NULL GROUP BY channel_hash ORDER BY n DESC"
        )
        if r["channel_hash"] not in known_hashes
    ]

    # DM conversations: received (messages) and sent (outbox), one per 12-hex key prefix.
    dms = []
    for r in store.db.execute(
        """SELECT prefix, SUM(n) n, MAX(last) last FROM (
               SELECT sender_prefix prefix, COUNT(*) n, MAX(received_at) last FROM messages
                   WHERE kind='dm' GROUP BY sender_prefix
               UNION ALL
               SELECT dest, COUNT(*), MAX(created_at) FROM outbox WHERE kind='dm' GROUP BY dest
           ) WHERE prefix IS NOT NULL GROUP BY prefix ORDER BY last DESC"""
    ):
        last = store.db.execute(
            """SELECT text, at, mine FROM (
                   SELECT text, received_at at, 0 mine FROM messages WHERE kind='dm' AND sender_prefix=?
                   UNION ALL SELECT text, created_at, 1 FROM outbox WHERE kind='dm' AND dest=?
               ) ORDER BY at DESC LIMIT 1""",
            (r["prefix"], r["prefix"]),
        ).fetchone()
        dms.append({"prefix": r["prefix"], "name": _dm_name(store, r["prefix"]),
                    "messages": r["n"], "last_at": r["last"],
                    "last_text": (("You: " if last["mine"] else "") + last["text"]) if last else None})
    return {"channels": channels, "encrypted": encrypted, "dms": dms}


def chat_thread(store: Store, channel: int | None = None, dm: str | None = None, limit: int = 500) -> dict:
    if channel is not None:
        c = store.db.execute("SELECT name FROM channels WHERE idx=?", (channel,)).fetchone()
        title = c["name"] if c else f"Channel {channel}"
        rows = store.db.execute(
            "SELECT * FROM (SELECT * FROM messages WHERE kind='channel' AND channel_idx=?"
            " ORDER BY received_at DESC LIMIT ?) ORDER BY received_at",
            (channel, limit),
        ).fetchall()
    else:
        title = _dm_name(store, dm)
        rows = store.db.execute(
            "SELECT * FROM (SELECT * FROM messages WHERE kind='dm' AND sender_prefix=?"
            " ORDER BY received_at DESC LIMIT ?) ORDER BY received_at",
            (dm, limit),
        ).fetchall()
    out = []
    who = SenderLookup(store)
    dm_node = who.by_prefix(dm) if dm is not None else None
    for r in rows:
        if r["kind"] == "channel":
            sender, text = _split_channel_text(r["text"])
            node = who.by_name(sender)
        else:
            sender, text, node = title, r["text"], dm_node
        hops = r["hops"]
        if hops is not None and hops >= 0:
            hops &= 0x3F  # rows stored before 2026-11-27 kept the raw byte (e.g. 69 = 5 hops)
        out.append({"received_at": r["received_at"], "sender_ts": r["sender_ts"], "sender": sender,
                    "text": text, "snr": r["snr"], "hops": hops, "mine": False, "node": node})

    # Messages sent from this page, with their delivery status.
    if channel is not None:
        sent = store.db.execute("SELECT * FROM outbox WHERE kind='channel' AND channel_idx=? ORDER BY id DESC LIMIT ?",
                                (channel, limit)).fetchall()
    else:
        sent = store.db.execute("SELECT * FROM outbox WHERE kind='dm' AND dest=? ORDER BY id DESC LIMIT ?",
                                (dm, limit)).fetchall()
    me = store.get_meta("self_name") or "this node"
    for s in sent:
        out.append({"received_at": s["created_at"], "sender": me, "text": s["text"], "mine": True,
                    "id": s["id"], "status": s["status"], "error": s["error"], "rtt_ms": s["rtt_ms"],
                    "route": s["route"], "attempts": s["attempts"]})
    out.sort(key=lambda m: m["received_at"])
    out = out[-limit:]
    # Still in flight: queued/sending, or a DM sent but not yet confirmed. The page polls faster then.
    in_flight = ("queued", "sending") if channel is not None else ("queued", "sending", "sent")
    pending = any(m.get("mine") and m["status"] in in_flight for m in out)
    return {"title": title, "kind": "channel" if channel is not None else "dm", "messages": out,
            "prefix": dm, "node": dm_node,
            "pending": pending, "max_bytes": max_text_bytes(store, channel is not None)}


# MeshCore text payloads are small. 140 bytes is a conservative cap for DMs; channel messages
# also carry "<our name>: " inside the same payload.
MAX_TEXT_BYTES = 140
SEND_MIN_INTERVAL = 5  # s between messages
SEND_MAX_PER_HOUR = 30


def max_text_bytes(store: Store, channel: bool) -> int:
    if not channel:
        return MAX_TEXT_BYTES
    name = (store.get_meta("self_name") or "").encode()
    return max(40, min(MAX_TEXT_BYTES, 160 - len(name) - 2))


def queue_send(store: Store, body: dict, client: str) -> dict:
    """Validate a send request and put it in the outbox. Raises AuthError-like ValueError."""
    text = body.get("text")
    if not isinstance(text, str) or not text.strip():
        raise SendError("Message is empty.")
    text = text.strip()
    if any(ord(ch) < 32 and ch not in "\n" for ch in text):
        raise SendError("Message contains control characters.")
    channel, dm = body.get("channel"), body.get("dm")
    if isinstance(channel, int) and not isinstance(channel, bool):
        if not store.db.execute("SELECT 1 FROM channels WHERE idx=?", (channel,)).fetchone():
            raise SendError("That channel is not configured on the radio.")
        kind, dest = "channel", None
    elif isinstance(dm, str) and re.fullmatch(r"[0-9a-f]{12}", dm):
        kind, dest, channel = "dm", dm, None
    else:
        raise SendError("Say where to send: channel (number) or dm (12 hex).")
    limit = max_text_bytes(store, kind == "channel")
    if len(text.encode()) > limit:
        raise SendError(f"Message is {len(text.encode())} bytes; the limit is {limit}.")
    now = time.time()
    last = store.db.execute("SELECT MAX(created_at) FROM outbox").fetchone()[0]
    if last and now - last < SEND_MIN_INTERVAL:
        raise SendError(f"Slow down: one message every {SEND_MIN_INTERVAL} s (shared airtime).", 429)
    hour = store.db.execute("SELECT COUNT(*) FROM outbox WHERE created_at > ?", (now - 3600,)).fetchone()[0]
    if hour >= SEND_MAX_PER_HOUR:
        raise SendError(f"Limit of {SEND_MAX_PER_HOUR} messages per hour reached.", 429)
    oid = store.queue_message(kind, text, channel_idx=channel, dest=dest, client=client)
    return {"id": oid, "status": "queued"}


ROUTE_JOB_MIN_INTERVAL = 10  # s between traces/discoveries (each one transmits on the mesh)
ROUTE_JOB_MAX_PER_HOUR = 30


def best_route(store: Store, node) -> str | None:
    """Origin-first route to a node: fewest-hop advert reception, else the radio's stored route.
    None = no route known."""
    r = store.db.execute(
        "SELECT path FROM receptions WHERE pubkey = ? ORDER BY hops, snr DESC LIMIT 1", (node["pubkey"],)
    ).fetchone()
    if r:
        return r["path"]
    return contact_route(node["contact_path"]) if node["from_contacts"] else None


def plan_route_job(store: Store, key: str) -> tuple[str, dict]:
    """Decide what the route button does for this node: ('trace', {path}) for a repeater with a
    known route, otherwise ('discover', {})."""
    node = store.db.execute("SELECT * FROM nodes WHERE pubkey = ?", (key,)).fetchone()
    if not node:
        raise SendError("Unknown node.", 404)
    route = best_route(store, node)
    if node["node_type"] != "repeater" or route is None:
        return "discover", {}
    hops = route.split(",") if route else []          # origin (the repeater) side first
    size = len(hops[0]) // 2 if hops else 4           # direct: 4 bytes of its key, to be unique
    if any(len(h) != size * 2 for h in hops):
        raise SendError("The known route mixes repeater-ID sizes; use Find route first.")
    out = list(reversed(hops))                         # from us outward
    target = key[: size * 2]
    # One way only: go out, through the target, and back, so the result returns to us.
    return "trace", {"path": out + [target] + list(reversed(out)), "route": route}


def queue_route_job(store: Store, key: str, client: str) -> dict:
    now = time.time()
    last = store.db.execute(
        "SELECT MAX(created_at) FROM radio_jobs WHERE kind IN ('trace', 'discover')").fetchone()[0]
    if last and now - last < ROUTE_JOB_MIN_INTERVAL:
        raise SendError(f"One route check every {ROUTE_JOB_MIN_INTERVAL} s (shared airtime).", 429)
    hour = store.db.execute(
        "SELECT COUNT(*) FROM radio_jobs WHERE kind IN ('trace', 'discover') AND created_at > ?",
        (now - 3600,)).fetchone()[0]
    if hour >= ROUTE_JOB_MAX_PER_HOUR:
        raise SendError(f"Limit of {ROUTE_JOB_MAX_PER_HOUR} route checks per hour reached.", 429)
    kind, args = plan_route_job(store, key)
    jid = store.queue_job(kind, client, target=key, args=args)
    return {"id": jid, "kind": kind}


ADVERT_MIN_INTERVAL = 30   # s between any two adverts
FLOOD_ADVERT_MIN_INTERVAL = 300  # s between flood adverts: every repeater re-sends one


def queue_advert(store: Store, flood: bool, client: str) -> dict:
    now = time.time()
    last = store.db.execute("SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'advert'").fetchone()[0]
    if last and now - last < ADVERT_MIN_INTERVAL:
        raise SendError(f"One advert every {ADVERT_MIN_INTERVAL} s.", 429)
    if flood:
        last = store.db.execute("SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'advert' AND args LIKE "
                                "'%\"flood\": true%'").fetchone()[0]
        if last and now - last < FLOOD_ADVERT_MIN_INTERVAL:
            wait = int(FLOOD_ADVERT_MIN_INTERVAL - (now - last)) + 1
            raise SendError(f"A flood advert goes to every repeater; one every {FLOOD_ADVERT_MIN_INTERVAL // 60} "
                            f"minutes (try again in {wait} s).", 429)
    jid = store.queue_job("advert", client, args={"flood": bool(flood)})
    return {"id": jid, "kind": "advert", "flood": bool(flood)}


TELEMETRY_RANGES = {"1h": 3600, "24h": 86400, "1w": 7 * 86400, "2w": 14 * 86400, "1m": 30 * 86400, "all": None}
TELEMETRY_MAX_POINTS = 300  # per metric; longer ranges are averaged into buckets
TELEMETRY_READ_MIN_INTERVAL = 30  # s between "Read now" presses
TELEMETRY_LIST = 30  # newest readings listed under the charts


def telemetry_data(store: Store, rng: str = "24h", now: float | None = None, node: str | None = None) -> dict:
    """A node's sensor history (default: this radio), one series per (channel, metric)."""
    now = time.time() if now is None else now
    self_node = (store.get_meta("self_pubkey") or "")[:12]
    node = node or self_node
    is_self = node == self_node
    span = TELEMETRY_RANGES[rng]
    first = store.db.execute("SELECT MIN(at), MAX(at) FROM telemetry WHERE node = ?", (node,)).fetchone()
    start = now - span if span else (first[0] or now)
    bucket = max(1.0, (now - start) / TELEMETRY_MAX_POINTS)
    series = {}
    for r in store.db.execute(
            "SELECT channel, metric, unit, CAST(at / ? AS INTEGER) b, AVG(at) t, AVG(value) v, COUNT(*) n"
            " FROM telemetry WHERE node = ? AND at >= ? GROUP BY channel, metric, b ORDER BY t",
            (bucket, node, start)):
        s = series.setdefault((r["channel"], r["metric"]),
                              {"channel": r["channel"], "metric": r["metric"], "unit": r["unit"], "points": []})
        s["points"].append([round(r["t"], 1), round(r["v"], 3)])
    latest = {}
    for r in store.db.execute(
            "SELECT channel, metric, unit, at, value FROM telemetry t WHERE node = ? AND at = "
            "(SELECT MAX(at) FROM telemetry WHERE node = t.node AND channel = t.channel AND metric = t.metric)",
            (node,)):
        latest[(r["channel"], r["metric"])] = {"at": r["at"], "value": r["value"]}
    for k, s in series.items():
        s["latest"] = latest.get(k)
    # Newest readings, one entry per poll (all values stored at the same moment).
    times = [r[0] for r in store.db.execute(
        "SELECT DISTINCT at FROM telemetry WHERE node = ? ORDER BY at DESC LIMIT ?", (node, TELEMETRY_LIST))]
    readings = []
    if times:
        rows = store.db.execute(
            f"SELECT at, channel, metric, unit, value FROM telemetry WHERE node = ? AND at IN ({','.join('?' * len(times))})"
            " ORDER BY at DESC, channel, metric", (node, *times)).fetchall()
        for r in rows:
            if not readings or readings[-1]["at"] != r["at"]:
                readings.append({"at": r["at"], "values": []})
            readings[-1]["values"].append({"channel": r["channel"], "metric": r["metric"], "unit": r["unit"],
                                           "value": r["value"]})
    me = store.db.execute("SELECT name FROM nodes WHERE pubkey LIKE ?", (node + "%",)).fetchone() if node else None
    from .listener import TELEMETRY_INTERVAL
    full = store.db.execute("SELECT pubkey FROM nodes WHERE pubkey LIKE ?", (node + "%",)).fetchone() if node else None
    w = store.db.execute("SELECT * FROM telemetry_watch WHERE node = ?", (full["pubkey"],)).fetchone() if full else None
    if is_self:
        row = store.db.execute("SELECT * FROM radio_jobs WHERE kind = 'telemetry' ORDER BY id DESC LIMIT 1").fetchone()
        job = advert_job_view(row) if row else None
    else:
        job = remote_job_view(store.db.execute(
            "SELECT * FROM radio_jobs WHERE kind = 'telemetry_remote' AND target = ? ORDER BY id DESC LIMIT 1",
            (full["pubkey"] if full else "",)).fetchone())
    return {
        "node": {"node": node, "key": full["pubkey"] if full else None, "self": is_self,
                 "name": (me["name"] if me else None) or (store.get_meta("self_name") if is_self else None) or node,
                 "watched": bool(w)},
        "profiles": telemetry_profiles(store),
        "range": rng, "from": start, "to": now, "bucket_s": bucket,
        "interval_s": TELEMETRY_INTERVAL if is_self else (w["interval_s"] if w else WATCH_INTERVAL),
        "first_at": first[0], "last_at": first[1],
        "series": sorted(series.values(), key=lambda s: (s["channel"], s["metric"])),
        "readings": readings,
        "job": job,
    }


def queue_telemetry_read(store: Store, client: str) -> dict:
    last = store.db.execute("SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'telemetry'").fetchone()[0]
    if last and time.time() - last < TELEMETRY_READ_MIN_INTERVAL:
        raise SendError(f"One reading every {TELEMETRY_READ_MIN_INTERVAL} s.", 429)
    return {"id": store.queue_job("telemetry", client), "kind": "telemetry"}


def advert_job_view(job) -> dict:
    out = {k: job[k] for k in ("id", "kind", "status", "created_at", "done_at", "error")}
    out["flood"] = bool(json.loads(job["args"] or "{}").get("flood"))  # adverts only
    return out


def route_job_view(store: Store, job) -> dict | None:
    """A trace/discovery job with hop names filled in, for the route card."""
    if job is None:
        return None
    res = Resolver(store)
    out = {k: job[k] for k in ("id", "kind", "status", "created_at", "done_at", "error")}
    result = json.loads(job["result"]) if job["result"] else {}
    out["stage"] = result.get("stage")
    out["late_s"] = result.get("late_s")  # answered after the wait had timed out
    if job["status"] == "done" and job["kind"] == "trace":
        node = store.db.execute("SELECT name FROM nodes WHERE pubkey = ?", (job["target"],)).fetchone()
        target_hex = (json.loads(job["args"] or "{}").get("path") or [""])[len(result["path"]) // 2]
        names = ["you"] + [
            (node["name"] if node and h == target_hex else res.name(h)) for h in result["path"]] + ["you"]
        snrs = result["snrs"] + [result["final_snr"]]
        out["legs"] = [{"from": names[i], "to": names[i + 1], "snr": snrs[i]} for i in range(len(snrs))]
    elif job["status"] == "done" and job["kind"] == "discover":
        for k in ("out_path", "in_path"):
            p = result.get(k)
            out[k] = None if p is None else [res.name(h) for h in (p.split(",") if p else [])]
    return out


def remote_job_view(job) -> dict | None:
    if job is None:
        return None
    out = {k: job[k] for k in ("id", "kind", "status", "created_at", "done_at", "error")}
    out["scheduled"] = job["client"] == "scheduled"
    result = json.loads(job["result"]) if job["result"] else {}
    out["stage"] = result.get("stage")
    out["late_s"] = result.get("late_s")
    out["readings"] = result.get("readings")
    return out


def node_telemetry(store: Store, node) -> dict:
    """Telemetry state for one node's card: last request and answer, and whether it is logged."""
    job = store.db.execute(
        "SELECT * FROM radio_jobs WHERE kind = 'telemetry_remote' AND target = ? ORDER BY id DESC LIMIT 1",
        (node["pubkey"],)).fetchone()
    w = store.db.execute("SELECT * FROM telemetry_watch WHERE node = ?", (node["pubkey"],)).fetchone()
    logged = store.db.execute("SELECT COUNT(DISTINCT at) FROM telemetry WHERE node = ?",
                              (node["pubkey"][:12],)).fetchone()[0]
    return {"job": remote_job_view(job), "watched": bool(w), "interval_s": w["interval_s"] if w else None,
            "in_contacts": bool(node["from_contacts"]), "logged_readings": logged}


REMOTE_TELEMETRY_MIN_INTERVAL = 10  # s between requests from the page (shared airtime)
REMOTE_TELEMETRY_MAX_PER_HOUR = 30
WATCH_INTERVAL = 3600  # s between requests for a logged node


def queue_remote_telemetry(store: Store, key: str, client: str) -> dict:
    if not store.db.execute("SELECT 1 FROM nodes WHERE pubkey = ?", (key,)).fetchone():
        raise SendError("Unknown node.", 404)
    now = time.time()
    last = store.db.execute("SELECT MAX(created_at) FROM radio_jobs WHERE kind = 'telemetry_remote'"
                            " AND client != 'scheduled'").fetchone()[0]
    if last and now - last < REMOTE_TELEMETRY_MIN_INTERVAL:
        raise SendError(f"One telemetry request every {REMOTE_TELEMETRY_MIN_INTERVAL} s (shared airtime).", 429)
    hour = store.db.execute("SELECT COUNT(*) FROM radio_jobs WHERE kind = 'telemetry_remote' AND created_at > ?"
                            " AND client != 'scheduled'", (now - 3600,)).fetchone()[0]
    if hour >= REMOTE_TELEMETRY_MAX_PER_HOUR:
        raise SendError(f"Limit of {REMOTE_TELEMETRY_MAX_PER_HOUR} telemetry requests per hour reached.", 429)
    return {"id": store.queue_job("telemetry_remote", client, target=key), "kind": "telemetry_remote"}


def set_watch(store: Store, key: str, on: bool, client: str) -> dict:
    """Start or stop logging a node. Starting also keeps the answer just requested (if any, and
    less than an hour old), so the log begins with what was on screen. Stopping keeps history."""
    node = store.db.execute("SELECT * FROM nodes WHERE pubkey = ?", (key,)).fetchone()
    if not node:
        raise SendError("Unknown node.", 404)
    now = time.time()
    with store.db:
        if not on:
            store.db.execute("DELETE FROM telemetry_watch WHERE node = ?", (key,))
        else:
            job = store.db.execute(
                "SELECT * FROM radio_jobs WHERE kind = 'telemetry_remote' AND target = ? AND status = 'done'"
                " ORDER BY id DESC LIMIT 1", (key,)).fetchone()
            fresh = job and job["done_at"] and now - job["done_at"] < 3600
            store.db.execute(
                "INSERT OR IGNORE INTO telemetry_watch(node, added_at, client, interval_s, last_request_at)"
                " VALUES (?, ?, ?, ?, ?)", (key, now, client, WATCH_INTERVAL, job["done_at"] if fresh else None))
            readings = (json.loads(job["result"] or "{}").get("readings") or []) if fresh else []
            if readings and not store.db.execute("SELECT 1 FROM telemetry WHERE node = ? AND at = ?",
                                                 (key[:12], job["done_at"])).fetchone():
                store.db.executemany(
                    "INSERT INTO telemetry(at, node, channel, metric, unit, value) VALUES (?, ?, ?, ?, ?, ?)",
                    [(job["done_at"], key[:12], r["channel"], r["metric"], r["unit"], r["value"]) for r in readings])
    return node_telemetry(store, node)


def telemetry_profiles(store: Store) -> list[dict]:
    """Whose telemetry can be shown: this radio, then logged nodes, then nodes with history only."""
    self_key = store.get_meta("self_pubkey") or ""
    out = [{"node": self_key[:12], "key": self_key, "name": store.get_meta("self_name") or "This radio",
            "self": True, "watched": False}]
    seen = {self_key[:12]}
    rows = store.db.execute(
        """SELECT n.pubkey, n.name, n.node_type, w.node IS NOT NULL watched
           FROM nodes n LEFT JOIN telemetry_watch w ON w.node = n.pubkey
           WHERE w.node IS NOT NULL OR substr(n.pubkey, 1, 12) IN (SELECT DISTINCT node FROM telemetry)
           ORDER BY watched DESC, n.name COLLATE NOCASE""").fetchall()
    for r in rows:
        if r["pubkey"][:12] in seen:
            continue
        seen.add(r["pubkey"][:12])
        out.append({"node": r["pubkey"][:12], "key": r["pubkey"], "name": r["name"] or r["pubkey"][:12],
                    "type": r["node_type"], "self": False, "watched": bool(r["watched"])})
    return out


def latest_route_job(store: Store, key: str):
    return store.db.execute(
        "SELECT * FROM radio_jobs WHERE kind IN ('trace', 'discover') AND target = ? ORDER BY id DESC LIMIT 1",
        (key,)).fetchone()


def settings_data(store: Store) -> dict:
    """What the Settings tab shows (login required)."""
    q = lambda sql, *a: store.db.execute(sql, a).fetchone()[0]  # noqa: E731
    job = store.db.execute(
        "SELECT * FROM radio_jobs WHERE kind = 'import_contacts' ORDER BY id DESC LIMIT 1"
    ).fetchone()
    last = None
    if job:
        last = {k: job[k] for k in ("id", "status", "created_at", "started_at", "done_at", "error")}
        last["result"] = json.loads(job["result"]) if job["result"] else None
    return {
        "radio": {
            "name": store.get_meta("self_name"),
            "pubkey": store.get_meta("self_pubkey"),
            "settings": store.get_meta("radio"),
        },
        "nodes": {
            "total": q("SELECT COUNT(*) FROM nodes"),
            "heard_live": q("SELECT COUNT(*) FROM nodes WHERE receptions > 0"),
            "from_contacts": q("SELECT COUNT(*) FROM nodes WHERE from_contacts = 1"),
            "contacts_only": q("SELECT COUNT(*) FROM nodes WHERE from_contacts = 1 AND receptions = 0"),
        },
        "last_import": last,
    }


class SendError(Exception):
    def __init__(self, message: str, status: int = 400):
        super().__init__(message)
        self.status = status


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


CSRF_HEADER = "X-Requested-With"
CSRF_VALUE = "meshcore-mapper"
MAX_BODY = 4096


def make_handler(db_path: str, static_dir: Path | None, tiles_dir: Path | None):
    throttle = auth.LoginThrottle()

    class Handler(BaseHTTPRequestHandler):
        server_version = "meshcore-mapper"

        def log_message(self, fmt, *args):  # route through logging, quietly
            log.debug("%s %s", self.address_string(), fmt % args)

        def _json(self, obj, status=HTTPStatus.OK, cookie: str | None = None):
            body = json.dumps(obj, ensure_ascii=False).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            if cookie is not None:
                self.send_header("Set-Cookie", cookie)
            self.end_headers()
            self.wfile.write(body)

        # ---------------------------------------------------------- auth helpers
        def _client(self) -> str:
            # Behind Caddy (on 127.0.0.1) the real client is the last X-Forwarded-For entry,
            # the one Caddy itself appended.
            ip = self.client_address[0]
            xff = self.headers.get("X-Forwarded-For")
            if xff and ip in ("127.0.0.1", "::1"):
                ip = xff.split(",")[-1].strip()
            return ip

        def _token(self) -> str | None:
            c = SimpleCookie()
            try:
                c.load(self.headers.get("Cookie", ""))
            except Exception:
                return None
            m = c.get(auth.COOKIE)
            return m.value if m else None

        def _cookie(self, token: str, max_age: int) -> str:
            secure = "; Secure" if self.headers.get("X-Forwarded-Proto") == "https" else ""
            return f"{auth.COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"

        def _cross_site_ok(self) -> bool:
            """POSTs must come from this page: custom header (cross-site forms cannot set it
            without a CORS preflight, which we never approve), JSON body, and matching Origin."""
            if self.headers.get(CSRF_HEADER) != CSRF_VALUE:
                return False
            if not (self.headers.get("Content-Type") or "").startswith("application/json"):
                return False
            origin = self.headers.get("Origin")
            if origin:
                host = self.headers.get("X-Forwarded-Host") or self.headers.get("Host") or ""
                if urlparse(origin).netloc != host:
                    return False
            return True

        def do_POST(self):
            path = urlparse(self.path).path
            try:
                if not self._cross_site_ok():
                    return self._json({"error": "request refused (cross-site check)"}, HTTPStatus.FORBIDDEN)
                n = int(self.headers.get("Content-Length") or 0)
                if n > MAX_BODY:
                    return self._json({"error": "request too large"}, HTTPStatus.REQUEST_ENTITY_TOO_LARGE)
                try:
                    body = json.loads(self.rfile.read(n) or b"{}")
                    if not isinstance(body, dict):
                        raise ValueError
                except ValueError:
                    return self._json({"error": "body must be a JSON object"}, HTTPStatus.BAD_REQUEST)

                store = Store(db_path)
                try:
                    token = self._token()
                    if path == "/api/login":
                        pw = body.get("password")
                        if not isinstance(pw, str):
                            return self._json({"error": "password required"}, HTTPStatus.BAD_REQUEST)
                        token, must_change = auth.login(store, pw, self._client(), throttle)
                        log.info("login from %s%s", self._client(), " (default password)" if must_change else "")
                        return self._json({"ok": True, "must_change": must_change},
                                          cookie=self._cookie(token, auth.SESSION_DAYS * 86400))
                    if path == "/api/logout":
                        auth.logout(store, token)
                        return self._json({"ok": True}, cookie=self._cookie("", 0))
                    if path == "/api/password":
                        cur, new = body.get("current"), body.get("new")
                        if not isinstance(cur, str) or not isinstance(new, str):
                            return self._json({"error": "current and new password required"}, HTTPStatus.BAD_REQUEST)
                        auth.change_password(store, token, cur, new)
                        log.info("password changed from %s", self._client())
                        return self._json({"ok": True})
                    if path in ("/api/send", "/api/radio/import-contacts", "/api/radio/trace", "/api/radio/advert",
                                "/api/radio/telemetry", "/api/telemetry/watch"):
                        s = auth.session(store, token)
                        if not s:
                            return self._json({"error": "Log in first."}, HTTPStatus.UNAUTHORIZED)
                        if s["must_change"]:
                            return self._json({"error": "Change the default password first."}, HTTPStatus.FORBIDDEN)
                        if path == "/api/send":
                            return self._json(queue_send(store, body, self._client()))
                        key = body.get("key")
                        if path in ("/api/radio/telemetry", "/api/telemetry/watch") and key is not None and (
                                not isinstance(key, str) or not re.fullmatch(r"[0-9a-f]{64}", key)):
                            return self._json({"error": "key must be a 64-char hex public key"},
                                              HTTPStatus.BAD_REQUEST)
                        if path == "/api/telemetry/watch":
                            if key is None or not isinstance(body.get("on"), bool):
                                return self._json({"error": "key and on (true/false) required"},
                                                  HTTPStatus.BAD_REQUEST)
                            r = set_watch(store, key, body["on"], self._client())
                            log.info("telemetry logging %s for %s by %s", "on" if body["on"] else "off",
                                     key[:12], self._client())
                            return self._json(r)
                        if path == "/api/radio/telemetry" and key is not None:
                            r = queue_remote_telemetry(store, key, self._client())
                            log.info("telemetry request for %s by %s (job %d)", key[:12], self._client(), r["id"])
                            return self._json(r)
                        if path == "/api/radio/telemetry":
                            r = queue_telemetry_read(store, self._client())
                            log.info("telemetry reading requested by %s (job %d)", self._client(), r["id"])
                            return self._json(r)
                        if path == "/api/radio/advert":
                            if not isinstance(body.get("flood"), bool):
                                return self._json({"error": "flood must be true or false"}, HTTPStatus.BAD_REQUEST)
                            r = queue_advert(store, body["flood"], self._client())
                            log.info("%s advert requested by %s (job %d)", "flood" if r["flood"] else "zero-hop",
                                     self._client(), r["id"])
                            return self._json(r)
                        if path == "/api/radio/trace":
                            key = body.get("key")
                            if not isinstance(key, str) or not re.fullmatch(r"[0-9a-f]{64}", key):
                                return self._json({"error": "key must be a 64-char hex public key"},
                                                  HTTPStatus.BAD_REQUEST)
                            r = queue_route_job(store, key, self._client())
                            log.info("%s requested for %s by %s (job %d)", r["kind"], key[:12], self._client(), r["id"])
                            return self._json(r)
                        jid = store.queue_job("import_contacts", self._client())
                        log.info("contact import requested by %s (job %d)", self._client(), jid)
                        return self._json({"id": jid, "status": "queued"})
                    return self._json({"error": "not found"}, HTTPStatus.NOT_FOUND)
                finally:
                    store.close()
            except (auth.AuthError, SendError) as e:
                return self._json({"error": str(e)}, e.status)
            except Exception:
                log.exception("request failed: %s", path)
                return self._json({"error": "internal error"}, HTTPStatus.INTERNAL_SERVER_ERROR)

        def do_GET(self):
            url = urlparse(self.path)
            path = url.path
            try:
                if path == "/api/auth":
                    store = Store(db_path)
                    try:
                        s = auth.session(store, self._token())
                        # Deliberately does not reveal whether the default password is still set.
                        return self._json({"logged_in": bool(s), "must_change": bool(s and s["must_change"])})
                    finally:
                        store.close()
                if path == "/api/radio/job":
                    store = Store(db_path)
                    try:
                        s = auth.session(store, self._token())
                        if not s or s["must_change"]:
                            return self._json({"error": "Log in first."}, HTTPStatus.UNAUTHORIZED)
                        jid = parse_qs(url.query).get("id", [""])[0]
                        if not jid.isdigit():
                            return self._json({"error": "id required"}, HTTPStatus.BAD_REQUEST)
                        job = store.db.execute("SELECT * FROM radio_jobs WHERE id = ?", (int(jid),)).fetchone()
                        if job and job["kind"] in ("advert", "telemetry"):
                            return self._json(advert_job_view(job))
                        if job and job["kind"] == "telemetry_remote":
                            return self._json(remote_job_view(job))
                        if not job or job["kind"] not in ("trace", "discover"):
                            return self._json({"error": "not found"}, HTTPStatus.NOT_FOUND)
                        return self._json(route_job_view(store, job))
                    finally:
                        store.close()
                if path == "/api/telemetry":
                    q = parse_qs(url.query)
                    rng = q.get("range", ["24h"])[0]
                    if rng not in TELEMETRY_RANGES:
                        return self._json({"error": "range must be one of " + ", ".join(TELEMETRY_RANGES)},
                                          HTTPStatus.BAD_REQUEST)
                    node = q.get("node", [None])[0]
                    if node is not None and not re.fullmatch(r"[0-9a-f]{12}", node):
                        return self._json({"error": "node must be 12 hex characters"}, HTTPStatus.BAD_REQUEST)
                    store = Store(db_path)
                    try:
                        return self._json(telemetry_data(store, rng, node=node))
                    finally:
                        store.close()
                if path == "/api/settings":
                    store = Store(db_path)
                    try:
                        s = auth.session(store, self._token())
                        if not s:
                            return self._json({"error": "Log in first."}, HTTPStatus.UNAUTHORIZED)
                        if s["must_change"]:
                            return self._json({"error": "Change the default password first."}, HTTPStatus.FORBIDDEN)
                        return self._json(settings_data(store))
                    finally:
                        store.close()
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
                if path == "/api/chats":
                    store = Store(db_path)
                    try:
                        return self._json(chats(store))
                    finally:
                        store.close()
                if path == "/api/chat":
                    q = parse_qs(url.query)
                    ch, dm = q.get("channel", [None])[0], q.get("dm", [None])[0]
                    if ch is not None and re.fullmatch(r"\d{1,3}", ch):
                        args = {"channel": int(ch)}
                    elif dm is not None and re.fullmatch(r"[0-9a-f]{12}", dm.lower()):
                        args = {"dm": dm.lower()}
                    else:
                        return self._json({"error": "need channel=<number> or dm=<12 hex>"}, HTTPStatus.BAD_REQUEST)
                    store = Store(db_path)
                    try:
                        return self._json(chat_thread(store, **args))
                    finally:
                        store.close()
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
            self.send_header("Cache-Control", "no-cache")  # same as the Caddy config: no stale scripts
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
