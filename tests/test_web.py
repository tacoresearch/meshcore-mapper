import json
import threading
import urllib.request
from http.server import ThreadingHTTPServer

from meshcore_mapper import web
from meshcore_mapper.listener import Handler
from meshcore_mapper.store import Store

from test_decode import make_advert, rx_frame

HOME = (41.68, -72.94)


def build(tmp_path):
    store = Store(tmp_path / "t.db")
    store.set_meta("home", f"{HOME[0]},{HOME[1]}")
    h = Handler(store)
    # repeater with hash 0xaa, located; heard direct
    h.handle(rx_frame(make_advert(pubkey=b"\xaa" + bytes(31), name="Hill", latlon=(41.80, -72.80), path=())))
    # two repeaters sharing hash 0xbb: ambiguous
    h.handle(rx_frame(make_advert(pubkey=b"\xbb" + b"\x01" * 31, name="B1", latlon=(42.0, -72.0), path=())))
    h.handle(rx_frame(make_advert(pubkey=b"\xbb" + b"\x02" * 31, name="B2", latlon=(42.1, -72.1), path=())))
    # far chat node via bb -> aa
    h.handle(rx_frame(make_advert(pubkey=b"\x10" * 32, node_type=1, name="<b>Far</b>", latlon=(43.0, -70.8), path=(b"\xbb", b"\xaa"))))
    # node without location
    h.handle(rx_frame(make_advert(pubkey=b"\x20" * 32, node_type=1, name="NoGPS", latlon=None, path=(b"\xaa",))))
    return store


def test_map_data(tmp_path):
    d = web.map_data(build(tmp_path))
    assert d["home"] == {"lat": HOME[0], "lon": HOME[1]}
    far = next(n for n in d["nodes"] if n["name"] == "<b>Far</b>")
    assert far["route"] == ["B1|B2", "Hill"]
    # ambiguous hop skipped: node -> Hill -> home, flagged incomplete
    assert far["route_coords"] == [(-70.8, 43.0), (-72.8, 41.8), (HOME[1], HOME[0])]
    assert far["route_complete"] is False
    assert far["miles"] > 100 and far["dir"] in ("ENE", "NE", "E")
    assert [n["name"] for n in d["unlocated"]] == ["NoGPS"]
    # links: Far->Hill (ambiguous bb skipped, so Far connects straight to Hill), Hill->home (x3)
    counts = {tuple(sorted((tuple(l["a"]), tuple(l["b"])))): l["count"] for l in d["links"]}
    assert counts[tuple(sorted(((-72.8, 41.8), (HOME[1], HOME[0]))))] >= 2
    json.dumps(d)  # serialisable


def test_node_routes_hop_status(tmp_path):
    store = build(tmp_path)
    h = Handler(store)
    # a repeater that shares no location (hash 0xcc)
    h.handle(rx_frame(make_advert(pubkey=b"\xcc" + bytes(31), name="Hidden", latlon=None, path=())))
    far = b"\x10" * 32
    # Far again, a second (later) advert over a longer route: dd (never heard) -> cc (no location) -> aa
    h.handle(rx_frame(make_advert(pubkey=far, ts=1_764_150_100, node_type=1, name="<b>Far</b>",
                                  latlon=(43.0, -70.8), path=(b"\xdd", b"\xcc", b"\xaa"))))
    d = web.node_routes(store, far.hex())
    assert d["node"]["miles"] > 100
    assert [len(r["hops"]) for r in d["routes"]] == [2, 3]  # fewest hops first
    short, long_ = d["routes"]
    assert [x["status"] for x in short["hops"]] == ["ambiguous", "located"]
    assert sorted(short["hops"][0]["names"]) == ["B1", "B2"]
    assert [x["status"] for x in long_["hops"]] == ["unknown", "no-location", "located"]
    assert long_["hops"][1]["names"] == ["Hidden"] and long_["hops"][1]["lat"] is None
    assert long_["hops"][2]["lat"] == 41.80
    assert web.node_routes(store, "00" * 32) is None


def test_http_api_and_range(tmp_path):
    build(tmp_path).close()
    tiles = tmp_path / "tiles"
    tiles.mkdir()
    (tiles / "basemap.pmtiles").write_bytes(bytes(range(256)) * 4)
    srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_handler(str(tmp_path / "t.db"), None, tiles))
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    try:
        d = json.load(urllib.request.urlopen(base + "/api/map"))
        assert d["stats"]["nodes"] == 5
        nd = json.load(urllib.request.urlopen(base + "/api/node?key=" + "10" * 32))
        assert nd["node"]["name"] == "<b>Far</b>" and len(nd["routes"]) == 1
        for bad, code in (("zz", 400), ("00" * 32, 404)):
            try:
                urllib.request.urlopen(base + "/api/node?key=" + bad)
                raise AssertionError(bad)
            except urllib.error.HTTPError as e:
                assert e.code == code
        req = urllib.request.Request(base + "/tiles/basemap.pmtiles", headers={"Range": "bytes=10-19"})
        r = urllib.request.urlopen(req)
        assert r.status == 206 and r.read() == bytes(range(10, 20))
        assert r.headers["Content-Range"] == "bytes 10-19/1024"
        for bad in ("/tiles/../t.db", "/tiles/%2e%2e/t.db", "/tiles/..%2ft.db", "/tiles/..%5ct.db"):
            try:
                urllib.request.urlopen(base + bad)
                raise AssertionError(f"path traversal allowed: {bad}")
            except urllib.error.HTTPError as e:
                assert e.code in (403, 404), bad
    finally:
        srv.shutdown()
