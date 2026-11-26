"""Queries over the collected data: reach, paths, node listings."""

from __future__ import annotations

import time
from dataclasses import dataclass

from .geo import bearing_deg, compass, distance_km
from .store import Store

KM_PER_MILE = 1.609344


def get_home(store: Store) -> tuple[float, float] | None:
    home = store.get_meta("home")
    if home:
        lat, lon = (float(x) for x in home.split(","))
        return lat, lon
    pub = store.get_meta("self_pubkey")
    if pub:
        row = store.db.execute("SELECT lat, lon FROM nodes WHERE pubkey = ?", (pub,)).fetchone()
        if row and row["lat"] is not None:
            return row["lat"], row["lon"]
    return None


def resolve_hash(store: Store, h: str) -> str:
    """Name for a repeater hash. 'a?' / 'a|b' when ambiguous, '#h' when unknown."""
    cands = [r for r in store.nodes_with_prefix(h) if r["node_type"] in ("repeater", "room")]
    if not cands:
        return f"#{h}"
    names = [r["name"] or r["pubkey"][:8] for r in cands]
    if len(names) == 1:
        return names[0]
    return "|".join(names[:3]) + ("|..." if len(names) > 3 else "")


def resolve_path(store: Store, path: str) -> str:
    if not path:
        return "(direct)"
    return " -> ".join(resolve_hash(store, h) for h in path.split(","))


def ago(ts: float) -> str:
    s = time.time() - ts
    for unit, n in (("d", 86400), ("h", 3600), ("m", 60)):
        if s >= n:
            return f"{s / n:.0f}{unit} ago"
    return "just now"


@dataclass
class ReachRow:
    name: str
    pubkey: str
    node_type: str
    distance_km: float | None
    bearing: str | None
    min_hops: int | None
    best_path: str
    receptions: int
    last_heard: float


def reach(store: Store, limit: int = 25, node_type: str | None = None, by: str = "distance") -> list[ReachRow]:
    home = get_home(store)
    where = "WHERE pubkey != COALESCE((SELECT value FROM meta WHERE key='self_pubkey'), '')"
    args: list = []
    if node_type:
        where += " AND node_type = ?"
        args.append(node_type)
    rows = store.db.execute(f"SELECT * FROM nodes {where}", args).fetchall()

    out = []
    for r in rows:
        dist = brg = None
        if home and r["lat"] is not None:
            dist = distance_km(home[0], home[1], r["lat"], r["lon"])
            brg = compass(bearing_deg(home[0], home[1], r["lat"], r["lon"]))
        best = store.db.execute(
            "SELECT path FROM receptions WHERE pubkey = ? ORDER BY hops, snr DESC LIMIT 1", (r["pubkey"],)
        ).fetchone()
        out.append(
            ReachRow(
                name=r["name"] or r["pubkey"][:12],
                pubkey=r["pubkey"],
                node_type=r["node_type"] or "?",
                distance_km=dist,
                bearing=brg,
                min_hops=r["min_hops"],
                best_path=resolve_path(store, best["path"]) if best else "",
                receptions=r["receptions"],
                last_heard=r["last_heard"],
            )
        )
    if by == "hops":
        out.sort(key=lambda x: (-(x.min_hops or 0), -(x.distance_km or 0)))
    else:
        out = [x for x in out if x.distance_km is not None]
        out.sort(key=lambda x: -x.distance_km)
    return out[:limit]


def format_reach(store: Store, rows: list[ReachRow]) -> str:
    home = get_home(store)
    lines = []
    if not home:
        lines.append("(no home location set: run `meshcore-mapper set-home LAT LON` to get distances)")
    lines.append(f"{'node':<26} {'type':<8} {'miles':>6} {'dir':<4} {'hops':>4} {'heard':>5}  last       best route (origin -> us)")
    for r in rows:
        miles = f"{r.distance_km / KM_PER_MILE:6.1f}" if r.distance_km is not None else "     -"
        lines.append(
            f"{r.name[:26]:<26} {r.node_type:<8} {miles} {(r.bearing or '-'):<4} "
            f"{r.min_hops if r.min_hops is not None else '-':>4} {r.receptions:>5}  {ago(r.last_heard):<10} {r.best_path}"
        )
    return "\n".join(lines)


def format_paths(store: Store, pubkey: str) -> str:
    node = store.db.execute("SELECT * FROM nodes WHERE pubkey = ?", (pubkey,)).fetchone()
    rows = store.db.execute(
        "SELECT path, hops, COUNT(*) n, MAX(snr) best_snr, MAX(heard_at) last FROM receptions"
        " WHERE pubkey = ? GROUP BY path ORDER BY hops, n DESC",
        (pubkey,),
    ).fetchall()
    lines = [f"{node['name'] or pubkey[:12]} ({node['node_type']}) {pubkey}"]
    home = get_home(store)
    if node["lat"] is not None:
        loc = f"  location {node['lat']:.5f},{node['lon']:.5f}"
        if home:
            d = distance_km(home[0], home[1], node["lat"], node["lon"])
            loc += f"  {d / KM_PER_MILE:.1f} mi {compass(bearing_deg(home[0], home[1], node['lat'], node['lon']))}"
        lines.append(loc)
    lines.append(f"  {len(rows)} distinct route(s):")
    for r in rows:
        lines.append(
            f"  {r['hops']:>2} hops  x{r['n']:<4} snr<= {r['best_snr']:5.1f}  {ago(r['last']):<10} "
            f"{resolve_path(store, r['path'])}   [{r['path'] or '-'}]"
        )
    return "\n".join(lines)


def summary(store: Store) -> str:
    q = lambda sql: store.db.execute(sql).fetchone()[0]  # noqa: E731
    by_type = store.db.execute(
        "SELECT COALESCE(node_type,'?') t, COUNT(*) n FROM nodes GROUP BY t ORDER BY n DESC"
    ).fetchall()
    first = q("SELECT MIN(heard_at) FROM packets")
    lines = [
        f"listening node : {store.get_meta('self_name') or '?'}  {store.get_meta('radio') or ''}",
        f"home           : {store.get_meta('home') or '(not set)'}",
        f"since          : {time.strftime('%Y-%m-%d %H:%M', time.localtime(first)) if first else '-'}",
        f"packets heard  : {q('SELECT COUNT(*) FROM packets')}  (decode errors {q('SELECT COUNT(*) FROM packets WHERE decode_error IS NOT NULL')})",
        f"nodes          : {q('SELECT COUNT(*) FROM nodes')}  ("
        + ", ".join(f"{r['t']} {r['n']}" for r in by_type)
        + ")",
        f"with location  : {q('SELECT COUNT(*) FROM nodes WHERE lat IS NOT NULL')}",
        f"distinct routes: {q('SELECT COUNT(DISTINCT pubkey || path) FROM receptions')}",
        f"messages       : {q('SELECT COUNT(*) FROM messages')}",
    ]
    return "\n".join(lines)
