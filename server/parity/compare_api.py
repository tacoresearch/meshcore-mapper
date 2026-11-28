"""Send the same requests to the Python and the Rust server (each on its own copy of the same
database) and diff status, headers and bodies."""
import http.client, json, re, sys, time

PY, RS = ("127.0.0.1", 8091), ("127.0.0.1", 8092)
results = {"same_bytes": 0, "same_after_time_norm": 0, "diff": 0}
diffs = []


def norm(v):
    if isinstance(v, float) and abs(v - time.time()) < 600:
        return "<now>"
    if isinstance(v, dict):
        # telemetry: the window and bucket size are computed from the moment of the request
        return {k: ("<t>" if k in ("from", "to", "bucket_s", "generated_at") else norm(x)) for k, x in v.items()}
    if isinstance(v, list):
        return [norm(x) for x in v]
    return v


def req(host, method, path, body=None, headers=None):
    c = http.client.HTTPConnection(*host, timeout=20)
    h = {"Content-Type": "application/json", "X-Requested-With": "meshcore-mapper"} if headers is None else dict(headers)
    data = None
    if body is not None:
        data = body if isinstance(body, (bytes, str)) else json.dumps(body)
    c.request(method, path, body=data, headers=h)
    r = c.getresponse()
    out = (r.status, {k.lower(): v for k, v in r.getheaders()}, r.read())
    c.close()
    return out


cookies = {PY: None, RS: None}


def both(method, path, body=None, headers=None, auth=False, label=None):
    outs = {}
    for host in (PY, RS):
        h = None if headers is None else dict(headers)
        if auth and cookies[host]:
            h = h or {"Content-Type": "application/json", "X-Requested-With": "meshcore-mapper"}
            h["Cookie"] = cookies[host]
        outs[host] = req(host, method, path, body, h)
        sc = outs[host][1].get("set-cookie")
        if sc and "mm_session=" in sc:
            tok = sc.split(";")[0]
            cookies[host] = tok if tok != "mm_session=" else None
    (ps, ph, pb), (rs, rh, rb) = outs[PY], outs[RS]
    name = label or f"{method} {path}"
    problems = []
    if ps != rs:
        problems.append(f"status {ps} vs {rs}")
    for k in ("content-type", "cache-control"):
        if ph.get(k) != rh.get(k):
            problems.append(f"{k}: {ph.get(k)!r} vs {rh.get(k)!r}")
    psc, rsc = ph.get("set-cookie"), rh.get("set-cookie")
    if (psc is None) != (rsc is None) or (psc and re.sub(r"mm_session=[^;]*", "T", psc) != re.sub(r"mm_session=[^;]*", "T", rsc)):
        problems.append(f"set-cookie {psc!r} vs {rsc!r}")
    if "json" in (ph.get("content-type") or ""):
        if pb == rb:
            results["same_bytes"] += 1
        else:
            pj, rj = json.loads(pb), json.loads(rb)
            if json.dumps(norm(pj), ensure_ascii=False) == json.dumps(norm(rj), ensure_ascii=False):
                results["same_after_time_norm"] += 1
            else:
                problems.append("body differs")
                diffs.append((name, pb[:4000], rb[:4000]))
    elif pb == rb:
        results["same_bytes"] += 1
    else:
        problems.append("non-JSON body differs")
        diffs.append((name, pb[:1000], rb[:1000]))
    if problems:
        results["diff"] += 1
        print("DIFF", name, "; ".join(problems))
    return outs


# ---------------------------------------------------------------- GET
both("GET", "/api/health")
both("GET", "/api/auth")
m = json.loads(both("GET", "/api/map")[PY][2])
keys = [n["pubkey"] for n in m["nodes"] + m["unlocated"]]
for k in keys:
    both("GET", "/api/node?key=" + k)
both("GET", "/api/node?key=" + keys[0].upper())
for bad in ("", "?key=zz", "?key=" + "00" * 32):
    both("GET", "/api/node" + bad)
chats = json.loads(both("GET", "/api/chats")[PY][2])
for c in chats["channels"]:
    both("GET", f"/api/chat?channel={c['idx']}")
for d in chats["dms"]:
    both("GET", f"/api/chat?dm={d['prefix']}")
    both("GET", f"/api/chat?dm={d['prefix'].upper()}")
for bad in ("", "?channel=x", "?dm=12", "?channel=0;drop", "?channel=1234", "?channel=", "?channel=9", "?channel=0&dm=zz"):
    both("GET", "/api/chat" + bad)
both("GET", "/api/messages")
for r in ("1h", "24h", "1w", "2w", "1m", "all", "5y", ""):
    both("GET", "/api/telemetry" + (f"?range={r}" if r else ""))
for k in keys:
    both("GET", "/api/telemetry?range=all&node=" + k[:12])
both("GET", "/api/telemetry?node=" + "ab" * 6)
both("GET", "/api/telemetry?node=xyz")
both("GET", "/api/settings")
for i in range(0, 10):
    both("GET", f"/api/radio/job?id={i}")
both("GET", "/api/nope")
both("GET", "/api/")

# ---------------------------------------------------------------- POST
both("POST", "/api/login", {"password": "wrong"})
both("POST", "/api/login", {"password": 5})
both("POST", "/api/login", {"password": "meshcore-mapper"})
both("GET", "/api/auth", auth=True, label="GET /api/auth (logged in, must change)")
both("GET", "/api/settings", auth=True, label="GET /api/settings (must change)")
both("GET", "/api/radio/job?id=1", auth=True, label="GET job (must change)")
both("POST", "/api/send", {"text": "x", "channel": 0}, auth=True, label="send before change")
both("POST", "/api/password", {"current": "meshcore-mapper", "new": "short"}, auth=True)
both("POST", "/api/password", {"current": "meshcore-mapper", "new": "meshcore-mapper"}, auth=True)
both("POST", "/api/password", {"current": "nope", "new": "a much better one"}, auth=True)
both("POST", "/api/password", {"current": "meshcore-mapper"}, auth=True)
both("POST", "/api/password", {"current": "meshcore-mapper", "new": "a much better one"}, auth=True)
both("GET", "/api/auth", auth=True, label="GET /api/auth (logged in)")
both("GET", "/api/settings", auth=True, label="GET /api/settings (logged in)")
for i in range(0, 10):
    both("GET", f"/api/radio/job?id={i}", auth=True, label=f"GET job {i} (logged in)")
both("GET", "/api/radio/job", auth=True, label="GET job no id")
both("GET", "/api/radio/job?id=x", auth=True, label="GET job bad id")
for body in ({"text": "  ", "channel": 0}, {"text": "hi", "channel": 5}, {"text": "hi", "dm": "zz"},
             {"text": "\U0001F600" * 36, "dm": "930d693c1a35"}, {"text": "a\x00b", "dm": "930d693c1a35"},
             {"text": "hi", "channel": True}, {"text": "hi", "channel": 1.0}, {"text": 5, "channel": 0},
             {"text": "x" * 200, "channel": 0}):
    both("POST", "/api/send", body, auth=True, label=f"send {json.dumps(body)[:40]}")
both("POST", "/api/send", {"text": "parity test", "channel": 0}, auth=True)
both("POST", "/api/send", {"text": "again", "channel": 0}, auth=True, label="send again (rate limit)")
both("POST", "/api/radio/advert", {"flood": "yes"}, auth=True)
both("POST", "/api/radio/advert", {"flood": False}, auth=True)
both("POST", "/api/radio/advert", {"flood": True}, auth=True, label="advert again")
rpt = [n["pubkey"] for n in m["nodes"] if n["type"] == "repeater"]
both("POST", "/api/radio/trace", {"key": "zz"}, auth=True)
both("POST", "/api/radio/trace", {"key": "00" * 32}, auth=True)
both("POST", "/api/radio/trace", {"key": rpt[3]}, auth=True)
both("POST", "/api/radio/trace", {"key": rpt[4]}, auth=True, label="trace again")
both("POST", "/api/radio/telemetry", {}, auth=True)
both("POST", "/api/radio/telemetry", {}, auth=True, label="telemetry again")
both("POST", "/api/radio/telemetry", {"key": "zz"}, auth=True)
both("POST", "/api/radio/telemetry", {"key": "00" * 32}, auth=True)
both("POST", "/api/radio/telemetry", {"key": keys[1]}, auth=True)
both("POST", "/api/radio/telemetry", {"key": keys[2]}, auth=True, label="remote telemetry again")
both("POST", "/api/telemetry/watch", {"key": keys[1]}, auth=True)
both("POST", "/api/telemetry/watch", {"key": keys[1], "on": True}, auth=True)
both("POST", "/api/telemetry/watch", {"key": keys[1], "on": False}, auth=True)
both("POST", "/api/telemetry/watch", {"key": "00" * 32, "on": True}, auth=True)
both("POST", "/api/radio/import-contacts", {}, auth=True)
both("POST", "/api/radio/import-contacts", {}, auth=True, label="import again")
for i in range(8, 16):
    both("GET", f"/api/radio/job?id={i}", auth=True, label=f"GET new job {i}")
for k in keys[:6]:
    both("GET", "/api/node?key=" + k, label="node after jobs " + k[:8])
both("GET", "/api/chats", label="chats after send")
both("GET", "/api/chat?channel=0", label="chat 0 after send")
both("GET", "/api/telemetry?node=" + keys[1][:12], label="telemetry after watch")
both("POST", "/api/nope", {}, auth=True)
both("POST", "/api/login", "[1, 2]", label="login list body")
both("POST", "/api/login", "{not json", label="login bad json")
both("POST", "/api/login", "x" * 5000, label="login too large")
both("POST", "/api/login", {"password": "x"}, headers={"Content-Type": "application/json"}, label="no csrf header")
both("POST", "/api/login", {"password": "x"}, headers={"Content-Type": "text/plain", "X-Requested-With": "meshcore-mapper"}, label="text/plain")
both("POST", "/api/login", {"password": "x"}, headers={"Content-Type": "application/json", "X-Requested-With": "meshcore-mapper", "Origin": "http://evil.example"}, label="foreign origin")
both("POST", "/api/logout", {}, auth=True)
both("GET", "/api/auth", auth=True, label="auth after logout")
for i in range(6):
    both("POST", "/api/login", {"password": "wrong"}, label=f"lockout {i}")

print(json.dumps(results))
with open("api_diffs.txt", "w") as fh:
    for name, a, b in diffs:
        fh.write(f"=== {name}\nPY: {a.decode(errors='replace')}\nRS: {b.decode(errors='replace')}\n\n")
