# meshcore-mapper server (Rust): developer notes

One binary, `meshcore-mapper`, that replaces the two Python services (logger and web API) and
Caddy. It keeps the Python version's database format, JSON API, login, radio behaviour and
CLI, so a Python and a Rust install can use the same `mesh.db` and backups.

## Build

System packages (Debian 13): `build-essential pkg-config libdbus-1-dev` (Bluetooth via BlueZ
D-Bus). `libudev-dev` is not needed: the serial crate is built without libudev. No OpenSSL,
no TLS. A recent stable Rust (developed with 1.100 via rustup).

```sh
cargo build --release --locked            # target/release/meshcore-mapper (about 7.6 MB, stripped)
cargo test --locked                       # 90 tests
cargo clippy --all-targets --locked       # no warnings
# what the installer runs (works with -j 1; about 3.5 min on one core):
CARGO_TARGET_DIR=/var/cache/meshcore-mapper/server cargo build --release --locked -j 1 --manifest-path server/Cargo.toml
```

Runtime libraries: `libdbus-1-3` (and `bluez` running, for `ble:` ports). SQLite is compiled in
(`rusqlite` with `bundled`).

## CLI

Global option, before or after the subcommand: `--db PATH` (env `MESHCORE_MAPPER_DB`,
default `data/mesh.db`). Flags override environment variables.

| Command | What |
|---|---|
| `run [--port P] [--baud N] [--listen ADDR] [--web-dir DIR] [--tiles-dir DIR]` | logger + web server + static site + tiles in one process. Env: `MESHCORE_MAPPER_PORT` (default `/dev/ttyACM0`), `MESHCORE_MAPPER_LISTEN` (default `0.0.0.0:80`), `MESHCORE_MAPPER_WEB_DIR` (default `/opt/meshcore-mapper/web`), `MESHCORE_MAPPER_TILES_DIR` (default `/var/lib/meshcore-mapper/tiles`). Missing web/tiles folders just give 404. |
| `listen [--port P] [--baud N]` | logger only (Python `listen`) |
| `web [--host H] [--port N] [--static DIR] [--tiles DIR]` | web only (Python `web`, default 127.0.0.1:8081) |
| `replay FILE` | feed a capture (JSON lines `{"t", "hex"}` from tools/capture_raw.py); prints the stats dict like Python |
| `set-home LAT LON` | home location for distances |
| `reach [-n N] [--by distance\|hops] [--type chat\|repeater\|room\|sensor]` | furthest nodes |
| `paths NODE` | every route seen to a node (name fragment or key prefix) |
| `summary` | overview |
| `backup OUT` | consistent online copy (`.gz` = gzip); prints `nodes=N receptions=N packets=N messages=N last_packet_at=T file=OUT bytes=N`, or `backup FAILED: ...` on stderr and exit 1. Never creates a database. |
| `verify FILE` | integrity check of a database or `.gz` backup; same output format, exit 1 on failure |
| `reset-password` | back to the default web password, ends all sessions |
| `demo-db [OUT]` | tools/demo_db.py: a database of the same fictional DEMO nodes, routes, channels and messages (default `data/demo.db`, replaced if present); times relative to now; prints `wrote OUT: 20 demo nodes`. Keys come from a port of Python's `random` (MT19937), so they are byte-identical |
| `capture [--port P] [--baud N] [--minutes M] OUT` | tools/capture_raw.py: sends APP_START (`mapper-capture`), appends every frame as `{"t": <time>, "hex": "..."}` to OUT for M minutes (default 10), then prints `captured N frames` on stderr. The format `replay` reads. Works on serial and `ble:` ports. Neither command touches `--db`. |

Ports: a serial device path, or `ble:AA:BB:CC:DD:EE:FF` for Bluetooth LE (radio paired and
trusted with bluetoothctl first). A lost or failed link is retried every 5 s, as in Python.
SIGTERM/Ctrl-C stop cleanly (the radio link is closed; if a Bluetooth connect is still in
progress after 5 s, the process exits anyway). `run` needs permission to bind port 80
(root, or `AmbientCapabilities=CAP_NET_BIND_SERVICE` in the unit).

## Layout (each file mirrors a Python module)

| Rust | Python | Notes |
|---|---|---|
| `src/protocol.rs` | protocol.py | frames, commands, parsers, CayenneLPP |
| `src/packets.rs` | packets.py | over-the-air packet and advert decoding |
| `src/store.rs` | store.py | same SCHEMA text, indexes and migrations |
| `src/listener.rs` | listener.py | `Handler` (one command at a time, jobs, retries, timers) and `run` / `replay` |
| `src/link.rs`, `src/ble.rs` | protocol.SerialLink / BleLink | `Link` trait; serial (serialport crate); BLE (btleplug on BlueZ, own tokio runtime) behind a `BleBackend` trait so it can be faked |
| `src/web/api.rs` | web.py (data functions) | every JSON shape |
| `src/web/server.rs` | web.py (handler) + Caddyfile | axum + tower-http |
| `src/auth.rs`, `src/backup.rs`, `src/report.rs`, `src/geo.rs` | same names | |
| `src/tools.rs` | tools/demo_db.py, tools/capture_raw.py | includes `PyRandom`, Python's seeded Mersenne Twister |
| `src/pyfmt.rs` | | Python float repr, `json.dumps`, `%g`, `round()` so output is byte-identical |
| `src/db.rs` | | rows as ordered JSON maps with SQLite's dynamic types (like `dict(sqlite3.Row)`) |

Process design kept from Python: the logger and the web side share nothing but the database
(WAL mode, 5 s busy timeout). The web side queues `outbox` / `radio_jobs` rows; the logger
polls every second. In `run` they are two threads of one process; each web request opens its
own connection like Python did.

## Tests

`cargo test` runs ports of every case in the Python `tests/*.py` (same inputs, recorded packet
hex and expectations; HTTP tests start the real server on a free port), plus: Python-made
scrypt hash verification, Python float/json formatting, the static/tiles site, and the
listener's reconnect loop with a mock link (`tests/test_listener_run.rs`), and `demo-db` contents and `capture` (mock link) then `replay` (`tests/test_tools.rs`). The BLE tests use a
fake backend, like the Python tests used a fake bleak.

## Parity with the Python version (done, 2026-11-28)

The Python version now lives in its own repository. The scripts that compared the two
(`server/parity/run_parity.sh` and three Python helpers) were removed from main after the switch;
they are in the git history of the Dev branch. They did, against the Python code:

1. Fresh database from each: `.schema` identical.
2. A capture generated from `tools/demo_db.py` (plus self-info, v1 messages, signed DM,
   decode error, transport route, stray telemetry) replayed by both: identical stats output and
   identical contents of every table (except `channels.updated_at`, a wall-clock time).
3. CLI `summary`, `reach` (3 variants), `paths`, each program run on the other's database:
   identical output. `backup` from both on both, then `verify` crosswise and `gzip -t`: ok.
4. The same database copy served by Python `web` and Rust `web`, 180 request pairs (every GET
   endpoint with valid and invalid parameters, the full login/password flow, every POST with
   its error paths, rate limits, lockout, cross-site refusals, oversize and non-JSON bodies):
   0 differences in status, Content-Type, Cache-Control, Set-Cookie format and body. 141
   bodies are byte-identical; 39 differ only in values computed from the current time
   (`generated_at`, telemetry `from`/`to`/`bucket_s`, `created_at` of jobs made during the run).
6. `tools/demo_db.py` and `meshcore-mapper demo-db` run with the same fixed clock (Python
   `time.time` patched, Rust `MESHCORE_MAPPER_DEMO_NOW`, a testing aid only): same printed line
   and identical contents of every table.

Password hashes: a Rust-made hash verifies in Python and a Python-made one logs in on Rust.

Result on 2026-11-28: all of the above identical. `reach` output can differ only when the two
runs straddle a rounding boundary of "N m ago" (it is relative to the current time).

## Smoke test

`smoke_run.sh` (after `cargo build --release`) starts `run` configured only through the environment (as systemd does)
and checks the API, zstd/gzip on the page, Range and caching on tiles, 404s for missing
folders, reconnect logging, SIGTERM exit 0, and the error when port 80 is not allowed.

## Not identical, and why

- **Static files and tiles** are served by tower-http instead of Caddy: Range, 206/416,
  `Last-Modified`/304 and zstd/gzip work; there is no `ETag`, no HTTPS/automatic certificates,
  and MIME types come from `mime_guess` (`.wasm` is `application/wasm`, `.mjs` `text/javascript`).
  `web --static/--tiles` (the Python dev mode) now also uses the Caddy cache headers.
- **HTTP details outside the JSON**: no `Server: ... Python/3.x` header; the HTML 404/501 pages
  copy Python's text. HEAD and other methods on `/api/*` get 501 like Python.
- **Messages that quote a Python exception** are worded differently: `bad request: ...` /
  `bad message: ...` on malformed jobs or outbox rows written by hand, the text after
  `link error:` (serial/BLE errors), and gzip/OS details in `backup`/`verify` failures. SQLite's
  own messages (e.g. `not a SQLite database: file is not a database`) are the same.
- **Request parsing edge cases**: Python's `\d` and `isdigit()` accept non-ASCII digits in
  `channel=` and `id=`, Rust only ASCII (400 instead of a result); JSON bodies with `NaN` or
  integers beyond 64 bits are rejected as 400 instead of being accepted or failing with 500;
  unusual Cookie headers (escaped quoted values) are parsed more simply than `SimpleCookie`.
- **A send error on the link**: Python aborted the current frame handling with an exception;
  Rust records the error, finishes that handler step and then reconnects. The database ends up
  the same (the send is always the last action of a step).
- **Logs**: same format (`YYYY-MM-DD HH:MM:SS,mmm LEVEL message`) and messages; Python
  tracebacks are replaced by one-line errors; library debug output is not shown.
- **Backups**: gzip bytes differ (different deflate implementation) but the format, the stored
  file name and the counts printed are the same, and both versions verify each other's files.
- **Bluetooth**: btleplug instead of bleak. A stale BlueZ connection is dropped with a normal
  disconnect of the already-connected device rather than a raw D-Bus call; if BlueZ does not
  know the device yet, it scans for up to 30 s.

## Not tested on real hardware

No radio was used during this work (and `capture` was only run against a mock link). The serial link (DTR/RTS on, 0.3 s settle, input
flush, 0.2 s reads) and the Bluetooth link (btleplug connect, Nordic UART notify/write,
disconnect detection, stale-connection release) compile and are exercised only through mocks
and fakes; `run --port ble:...` was started on a VM without a Bluetooth service and retried
correctly. Everything above the link (frame handling, jobs, timers, database, API) is covered
by the ported tests and the parity checks.
