# meshcore-mapper HTTP API

The Rust server answers exactly like the Python `web.py`: same paths, query parameters, status
codes, error messages, JSON keys (in the same order), int/float types and cookies. Bodies are
serialised like Python's `json.dumps(obj, ensure_ascii=False)` (separators `", "` and `": "`,
floats in Python `repr` form such as `1800000000.0`).

Every JSON response has `Content-Type: application/json; charset=utf-8` and
`Cache-Control: no-store`. Errors are `{"error": "<message>"}` with the status shown below.
`<now>` values are seconds since the epoch (float).

## Site (what Caddy did before)

| Path | Served from | Notes |
|---|---|---|
| `/api/*` | this API | not compressed |
| `/tiles/*` | `--tiles-dir` | HTTP Range (206, `Content-Range`), `Cache-Control: public, max-age=86400`, not re-compressed |
| everything else | `--web-dir` | `index.html` for directories, `Cache-Control: no-cache`, zstd or gzip when the client accepts it |

A missing web or tiles folder gives 404 for those paths; the API keeps working. Unknown
`/api/...` GET paths return Python's HTML 404 page; other methods than GET and POST on `/api/*`
return its HTML 501 page.

## Authentication

- One shared password. Until it is changed the default `meshcore-mapper` works but the session
  has `must_change` set and may only change the password.
- Session cookie: `mm_session=<token>; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000`
  (plus `; Secure` when the request carries `X-Forwarded-Proto: https`). Logout sets
  `mm_session=; ...; Max-Age=0`.
- Only SHA-256 of the token is stored (`sessions`), the password only as
  `scrypt$16384$8$1$<salt hex>$<hash hex>` in `meta.auth_hash`.
- Failed logins: 5 within 300 s locks that client out for 300 s (429
  `Too many failed logins. Try again in N s.`). The client is the peer address, or the last
  `X-Forwarded-For` entry when the peer is 127.0.0.1 / ::1.

### POST rules (all POST paths, checked first, in this order)

1. Header `X-Requested-With: meshcore-mapper`, `Content-Type` starting with `application/json`,
   and, if `Origin` is sent, its host:port equal to `X-Forwarded-Host` or `Host`; else
   403 `request refused (cross-site check)`.
2. `Content-Length` over 4096: 413 `request too large`.
3. Body must be a JSON object (empty body = `{}`): else 400 `body must be a JSON object`.
4. Unknown POST path: 404 `not found`.

"Session required" below means: no valid session 401 `Log in first.`; a `must_change`
session 403 `Change the default password first.`

## GET endpoints (no login unless stated)

| Path | Parameters | Response |
|---|---|---|
| `/api/health` | | `{"ok": true}` |
| `/api/auth` | cookie | `{"logged_in", "must_change"}` |
| `/api/map` | | `{"generated_at", "home": {lat, lon} or null, "self": {name, radio}, "nodes": [...], "unlocated": [...], "links": [{"a": [lon, lat], "b": [lon, lat], "count"}], "stats": {nodes, located, packets, since, messages}}`. Node items: `pubkey, name, type, min_hops, receptions, last_heard, first_heard, route (names), path, source ("advert"/"contacts"), route_known` and, when located, `lat, lon, miles, dir, route_coords, route_complete` |
| `/api/node` | `key` = 64 hex (case-insensitive) | `{"node": {all nodes columns, miles, dir, route_action}, "home", "routes": [{path, hops: [{hash, lat, lon, pubkey, names, status}], heard, best_snr, first_heard, last_heard, source}], "route_job", "telemetry": {job, watched, interval_s, in_contacts, logged_readings}}`. 400 `key must be a 64-char hex public key`, 404 `unknown node` |
| `/api/chats` | | `{"channels": [{idx, name, hash, messages, last_at, last_text, packets}], "encrypted": [{hash, packets, last_at}], "dms": [{prefix, name, messages, last_at, last_text}]}` |
| `/api/chat` | `channel` = 1-3 digits, or `dm` = 12 hex (case-insensitive) | `{"title", "kind", "messages": [...], "prefix", "node", "pending", "max_bytes"}`; received items `received_at, sender_ts, sender, text, snr, hops, mine: false, node`; sent items `received_at, sender, text, mine: true, id, status, error, rtt_ms, route, attempts`. 400 `need channel=<number> or dm=<12 hex>` |
| `/api/messages` | | latest 100 `messages` rows plus `sender` |
| `/api/telemetry` | `range` in `1h, 24h, 1w, 2w, 1m, all` (default 24h); `node` = 12 hex (default this radio) | `{"node": {node, key, self, name, watched}, "profiles", "range", "from", "to", "bucket_s", "interval_s", "first_at", "last_at", "series": [{channel, metric, unit, points: [[t, v]], latest}], "readings": [{at, values}], "job"}`. 400 `range must be one of 1h, 24h, 1w, 2w, 1m, all`, 400 `node must be 12 hex characters` |
| `/api/settings` | session required | `{"radio": {name, pubkey, settings}, "nodes": {total, heard_live, from_contacts, contacts_only}, "last_import": {id, status, created_at, started_at, done_at, error, result} or null}` |
| `/api/radio/job` | `id` (digits); valid session that is not `must_change`, else 401 `Log in first.` | advert/telemetry: `{id, kind, status, created_at, done_at, error, flood}`; telemetry_remote: `{..., scheduled, stage, late_s, readings}`; trace/discover: `{..., stage, late_s}` plus `legs` (done trace) or `out_path`/`in_path` (done discovery). 400 `id required`, 404 `not found` |

## POST endpoints

| Path | Body | Response |
|---|---|---|
| `/api/login` | `{"password"}` | `{"ok": true, "must_change"}` + cookie. 400 `password required`, 401 `Wrong password.`, 429 lockout |
| `/api/logout` | `{}` | `{"ok": true}` + expired cookie |
| `/api/password` | `{"current", "new"}` (valid session, may be `must_change`) | `{"ok": true}`; ends every other session. 400 `current and new password required`, 401 `Log in first.`, 403 `Current password is wrong.`, 400 `New password must be at least 10 characters.` / `Choose a password other than the default.` / `New password is the same as the current one.` |
| `/api/send` | `{"text", "channel": int}` or `{"text", "dm": "12 hex"}`; session required | `{"id", "status": "queued"}`. 400 `Message is empty.` / `Message contains control characters.` / `That channel is not configured on the radio.` / `Say where to send: channel (number) or dm (12 hex).` / `Message is N bytes; the limit is L.`; 429 `Slow down: one message every 5 s (shared airtime).` / `Limit of 30 messages per hour reached.` |
| `/api/radio/import-contacts` | `{}`; session required | `{"id", "status": "queued"}` (an existing queued/running import is returned instead of a new one) |
| `/api/radio/trace` | `{"key"}`; session required | `{"id", "kind": "trace"/"discover"}`. 400 `key must be a 64-char hex public key`, 404 `Unknown node.`, 400 `The known route mixes repeater-ID sizes; use Find route first.`, 429 `One route check every 10 s (shared airtime).` / `Limit of 30 route checks per hour reached.` |
| `/api/radio/advert` | `{"flood": bool}`; session required | `{"id", "kind": "advert", "flood"}`. 400 `flood must be true or false`, 429 `One advert every 30 s.` / `A flood advert goes to every repeater; one every 5 minutes (try again in N s).` |
| `/api/radio/telemetry` | `{}` (this radio) or `{"key"}` (another node); session required | `{"id", "kind": "telemetry"/"telemetry_remote"}`. 400 key format, 404 `Unknown node.`, 429 `One reading every 30 s.` / `One telemetry request every 10 s (shared airtime).` / `Limit of 30 telemetry requests per hour reached.` |
| `/api/telemetry/watch` | `{"key", "on": bool}`; session required | the node's `telemetry` object (as in `/api/node`). 400 `key and on (true/false) required`, 400 key format, 404 `Unknown node.` |

Any unexpected failure is 500 `{"error": "internal error"}` and is logged.

## How requests reach the radio

The web side never talks to the radio. POSTs write `outbox` rows (messages) or `radio_jobs`
rows (`import_contacts`, `trace`, `discover`, `advert`, `telemetry`, `telemetry_remote`); the
logger polls them every second and runs one radio command at a time, exactly as in Python, so a
Python logger and a Rust web server (or the reverse) can share one database.
