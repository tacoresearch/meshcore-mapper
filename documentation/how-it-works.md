# How meshcore-mapper works

## The program

Everything is Rust, in two crates:

| Crate | What it is |
|---|---|
| `server/` | one binary, `meshcore-mapper`. `run` connects to the radio (USB serial or Bluetooth LE), logs everything to SQLite, and serves the web app, the JSON API and the map tiles on port 80. The other subcommands are the CLI (reports, backups, password reset). Module map and CLI: [server/README-dev.md](../server/README-dev.md); every endpoint: [server/API.md](../server/API.md). |
| `webui/` | the browser app, written with Leptos and compiled to WebAssembly. `webui/build.sh` produces `webui/dist/`, which the server serves as static files. MapLibre GL and pmtiles stay JavaScript libraries (vendored in `webui/vendor/`), called from Rust. |

Inside `run`, the logger and the web side share nothing but the database: the web side queues
rows (`outbox`, `radio_jobs`, `telemetry_watch`) and the logger picks them up. The database
format, API and behaviour are the same as the earlier Python version's, so a `mesh.db` or a
backup from either works in the other.

## The radio

A RAK4631 running MeshCore **Companion USB** firmware (tested: v1.18.0). Companion firmware
speaks a binary protocol over USB serial (115200 baud). It does not answer the text CLI
(`ver`, `get name`) used by repeater/room-server firmware.

The radio keeps at most **350 contacts** (`CMD_DEVICE_QUERY` reports 175, x2). That limit is
why this project keeps its own database instead of using the radio's contact list.

## Companion protocol (what we use)

Frames: host to radio `<` + uint16 LE length + payload; radio to host `>` + uint16 LE length + payload.

| Code | Name | Use here |
|---|---|---|
| 0x01 | CMD_APP_START | start session; reply 0x05 self-info (key, name, radio settings, location) |
| 0x16 | CMD_DEVICE_QUERY | firmware version, board, max contacts |
| 0x0A | CMD_SYNC_NEXT_MESSAGE | pull one queued message; 0x0A reply = none left |
| 0x02 | CMD_SEND_TXT_MSG | DM `[txt_type][attempt][timestamp u32][recipient key prefix 6][text]`; reply 0x06 SENT `[flood][ack 4][timeout u32]`, later push 0x82 with the same ack when delivered (verified) |
| 0x07 | CMD_SEND_SELF_ADVERT | advertise (arg 1 = flood, 0 = zero hop); the chat tab's "Send advert" button |
| 0x03 | CMD_SEND_CHANNEL_TXT_MSG | `[txt_type][channel][timestamp u32][text]`; reply OK or ERR (verified 2026-11-27: a Public post from the phone, OK on the first try) |
| 0x05 / 0x06 | CMD_GET/SET_DEVICE_TIME | clock read (reply 0x09) and set from the host on every connect (verified) |
| 0x0E | CMD_SET_ADVERT_LATLON | set the radio's location |
| 0x1F | CMD_GET_CHANNEL | one channel slot; reply 0x12 `[idx][name 32][key 16]` (verified on the radio) |
| 0x26 | CMD_SET_OTHER_PARAMS | `[manual_add, telemetry, advert_loc_policy, multi_acks]` |
| 0x88 | PUSH_RX_LOG | every received packet: `[snr*4][rssi][raw packet]` |
| 0x83 | PUSH_MSG_WAITING | a message is queued; triggers a sync |
| 0x27 | CMD_SEND_TELEMETRY_REQ | with 3 reserved bytes and no key: this radio's own sensors; push 0x8B `[0][key prefix 6][CayenneLPP]` (verified 2026-11-27 on ZP69) |
| 0x27 + key | CMD_SEND_TELEMETRY_REQ | with 3 reserved bytes and a full 32-byte key: ask another node (must be a contact, else ERR 2); reply 0x06 SENT, later 0x8B tagged with that node's prefix, only if it allows it |
| 0x14 | CMD_GET_BATT_AND_STORAGE | reply 0x0C `[battery mV u16][storage used KB u32][total KB u32]` |
| 0x10 / 0x11 | DM / channel message (v3) | stored in `messages` |

Self-info bytes 44-47 are multi_acks, advert_loc_policy, telemetry, manual_add (verified by
changing advert_loc_policy and reading it back).

## Over-the-air packets

```
header     1 byte   bits 0-1 route (0 transport-flood, 1 flood, 2 direct, 3 transport-direct)
                    bits 2-5 payload type (2 txt_msg, 4 advert, 5 grp_txt, 8 path, ...)
transport  4 bytes  only for transport-* routes
path_len   1 byte   bits 0-5 hop count
path       one hash per repeater, origin side first
payload
```

Bits 6-7 of `path_len` give the hash size minus 1. **Verified 2026-11-27** on real traffic via
ZP69: paths with 2-byte repeater IDs (e.g. `9f76,3d7d,...,9b26`, 9 and 14 hops) and with 1-byte
IDs (`5b,2e,88,9b`) both decode into consistent routes ending at the same nearby repeater.

Advert payload: public key (32), timestamp (4), signature (64), flags (1), then optional
lat/lon (int32 x 1e6 each, flag 0x10), two optional feature words (0x20, 0x40), name (0x80).
The low 4 bits of flags are the node type (1 chat, 2 repeater, 3 room, 4 sensor).

## Channels

Group messages (`grp_txt`, `grp_data`) carry a 1-byte channel ID as the first payload byte:
the first byte of SHA-256 of the channel key. Verified on 2026-11-26: the radio's "Public"
channel key hashes to `11`, and both group packets logged on the mesh started with `11`.

On every connect the logger asks the radio for each channel slot (`CMD_GET_CHANNEL`, 40 slots
on this firmware), stores the name and derived ID, and drops the key. Each group packet's ID is
stored in `packets.channel_hash`, so the Chat view can list channels that are active on the air
but not configured on this radio. Different keys can share an ID (it is 1 byte), so an ID is a
hint, not an identity.

## Why adverts give us routes

Each repeater that forwards a flood packet adds its hash to the path. So a flood advert from
a distant node arrives carrying the list of repeaters it passed through. Every reception is
stored, so a node heard over several routes keeps all of them.

Repeater hashes are 1 byte by default. With hundreds of nodes, several repeaters can share a
hash. Reports show ambiguous hops as `NameA|NameB` and unknown ones as `#3f`.

## Database (`mesh.db`, SQLite)

| Table | Contents |
|---|---|
| `nodes` | one row per public key: latest name, type, location, first/last heard, fewest hops |
| `receptions` | each advert reception: route, hops, SNR, RSSI; unique per (node, advert, path) |
| `packets` | every raw packet heard, decoded fields + raw bytes |
| `messages` | DMs to this node and channel messages it can decrypt |
| `channels` | channels configured on the radio: slot, name, 1-byte channel ID. **The channel key is never stored.** |
| `outbox` | messages sent from the web page: text, destination, status, attempts, route, round-trip time, error |
| `sessions` | web logins: SHA-256 of the session token (never the token), expiry, must-change flag |
| `meta` | home location, this node's identity and radio settings |
| `telemetry` | sensor readings, one row per value: time, node (key prefix), LPP channel, metric, unit, value |
| `telemetry_watch` | other nodes chosen for logging: key, when added, by whom, interval (1 h), last request |

An older advert (lower timestamp) never overwrites a newer name or location.

## Telemetry

Every 10 minutes (first one a minute after the logger starts) the logger asks the radio for
its own sensors (0x27) and then for storage use (0x14). This goes over the existing link, so it
uses no radio airtime and does not need the app's "Allow Telemetry Requests" setting, which only
covers requests from other nodes. The answer is CayenneLPP (`[channel][type][value]...`, values
big-endian; sizes, scales and signedness from the ElectronicCats CayenneLPP 1.6.1 library that
MeshCore v1.18 builds with; voltage and current are signed there, despite the header comments).
MeshCore puts the battery voltage and chip temperature on channel 1 and attached sensors on 2+.
**GPS entries are never stored**, so the radio's position is not logged this way.

The Telemetry tab (no login needed to view) shows the latest values, one chart per measurement
over 1 hour to all time (long ranges are averaged so each chart has at most 300 points; gaps
in the readings break the line), and the newest 30 readings. Logged in, "Read now" takes a
reading straight away (at most one every 30 s). Battery charge is an estimate from the voltage
of a single lithium cell.

### Other nodes' telemetry (only on purpose)

From a node's card ("…", then Telemetry), a logged-in user can **Request telemetry**: a one-off
question whose answer is shown on the card and **not stored**. **Log every hour** adds the node
to `telemetry_watch`; from then on the logger asks it every hour and stores the answers, and
the node appears in the Telemetry tab's "Show" list (also reachable as `#telemetry/<prefix>`).
Starting to log keeps the answer just shown if it is under an hour old. **Stop logging** stops
the requests and keeps the history. An answer nobody asked for is ignored.

Who answers (MeshCore v1.18 source): companions only if their owner set "Allow Telemetry
Requests" to Yes (or gave our node permission); repeaters and room servers only to a client
logged in to them (a guest gets battery and chip temperature only), which this app does not do
yet. The node must be in the radio's contact list. One awaited request (trace, route search or
telemetry) is in flight at a time, because the firmware tracks one pending request. Page
requests: one every 10 s, 30 per hour; the hourly logged requests are not counted.

## Web map

`meshcore-mapper run` (or `web` on its own) serves the JSON API under `/api/` (full list in
[server/API.md](../server/API.md)):

| Endpoint | Contents |
|---|---|
| `/api/map` | home, listening node, located nodes (distance, direction, best route as names and as map coordinates), unlocated nodes, hop-to-hop links with counts, totals |
| `/api/node?key=<pubkey>` | one node and every distinct route it was heard over, each hop with a status (below) |
| `/api/chats` | channels (name, message count, last message, packets heard), channels heard but not readable (by channel ID), DM conversations |
| `/api/chat?channel=<idx>` / `?dm=<12 hex>` | one conversation, oldest first (latest 500); channel messages split into sender and text |
| `/api/messages` | latest 100 messages, with sender names where known |
| `GET /api/auth` | `{logged_in, must_change}` (does not reveal whether the default password is still set) |
| `POST /api/login` `{password}` | sets the session cookie; `must_change` true for the default password |
| `POST /api/password` `{current, new}` | change; ends every other session |
| `POST /api/logout` | |
| `POST /api/send` `{text, channel}` or `{text, dm}` | puts the message in the outbox; needs a session that is not `must_change` |

Every POST must carry `X-Requested-With: meshcore-mapper` and `Content-Type: application/json`,
and an `Origin` matching the host if the browser sends one. Otherwise 403.
| `/api/health` | `{"ok": true}` |

Hop status in `/api/node`:

| Status | Meaning | Drawn as |
|---|---|---|
| `located` | one repeater has this ID and shares its location | orange ring on the repeater |
| `no-location` | one repeater has this ID, no location shared | black box |
| `ambiguous` | several repeaters share this ID; all their names are listed | black box |
| `unknown` | no repeater with this ID has advertised yet (`#3f`) | black box |

Black boxes get a stand-in position (route layout in `webui/`): evenly spaced on the line between
the known stops around them, or, when the node itself has no location, continued outward
from the first known repeater, away from home. These positions show order, not geography.

Overview links (grey lines) count every hop-to-hop segment seen in any advert reception where
both ends have a known location.

The page is the WebAssembly app from `webui/` (built by `webui/build.sh`). Map libraries are
vendored in `webui/vendor/` (see `VERSIONS.txt`). Everything shown from the mesh (names, messages) is
HTML-escaped, because it comes from other people's radios.

## Contact list import

`CMD_GET_CONTACTS` (0x04) -> `0x02 [count]`, one `0x03` frame per contact (148 bytes:
`[pubkey 32][type][flags][out_path_len][out_path 64][name 32][last_advert u32][lat i32][lon i32]
[lastmod u32]`), then `0x04`. Verified on ZP69 (2026-11-27): 350 announced, 350 read; all 309
locations inside the expected region.

The web page queues a `radio_jobs` row; the logger runs it when the radio is free (same
one-command-at-a-time queue as sending). Each contact becomes or updates a node with
`from_contacts = 1`, its route in `contact_path`, and `contact_synced_at`:
- new node: inserted (first/last heard = its advert time, or the import time if its clock is
  implausible);
- existing node: name/type/location only replaced if the contact's advert is **newer** than the
  newest advert heard live.

Nodes known only from the contact list show "(contact list)" on the map; their route is the
radio's stored route when it has one. `out_path_len` 0xFF means no known route: on ZP69 that was
349 of 350 contacts (a route is learned only after exchanging messages with a node).
`[SPECULATION]` stored routes run radio-side first and are reversed for display; with a single
(direct) route available this could not be checked.

## Sending

Only the logger talks to the radio, so the web service never sends directly:

```
page --POST /api/send--> web service --INSERT--> outbox (SQLite) <--polled every 1 s-- logger --> radio
```

The logger runs one radio command at a time, because several replies (OK, ERR) look the same
whatever the command was. Order when idle: set clock, channel scan, download queued messages,
then the next outbox message. A command with no reply in 15 s is given up on.

Outbox status: `queued` -> `sending` -> `sent` -> `delivered` (DMs, when the recipient's ack
arrives) or `failed` (reason in `error`). A DM with no ack within max(10 s, 2x the radio's
estimate) is retried, up to 3 tries. Messages left `sending` by a crash are marked failed at
the next start rather than sent twice.

Login: one shared password, stored as a scrypt hash in `meta.auth_hash`; absent means the
default `meshcore-mapper`, which only allows changing the password. Sessions are random tokens
in an HttpOnly, SameSite=Strict cookie; the database stores only their SHA-256.

`[SPECULATION]` Text limits: 140 bytes for DMs, and for channels 160 minus the node's name and
": " (the radio puts its name in the channel text). Chosen conservatively; not measured against
the firmware.

## Known limits

- The radio only decrypts DMs to itself and channels configured on it. Other traffic is stored
  as raw packets.
- `[SPECULATION]` The radio forwards packets not addressed to it as RX-log frames. Not yet
  observed: from its indoor position with the stock antenna, it heard only ZP69.
