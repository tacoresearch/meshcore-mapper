# How meshcore-mapper works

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
| 0x02 | CMD_SEND_TXT_MSG | send a DM (used manually, not by the service) |
| 0x07 | CMD_SEND_SELF_ADVERT | advertise (arg 1 = flood) |
| 0x0E | CMD_SET_ADVERT_LATLON | set the radio's location |
| 0x26 | CMD_SET_OTHER_PARAMS | `[manual_add, telemetry, advert_loc_policy, multi_acks]` |
| 0x88 | PUSH_RX_LOG | every received packet: `[snr*4][rssi][raw packet]` |
| 0x83 | PUSH_MSG_WAITING | a message is queued; triggers a sync |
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

`[SPECULATION]` bits 6-7 of `path_len` give the hash size minus 1 (multi-byte hashes). Every
real packet observed so far had 0 hops, so this is unit-tested on synthetic data only.

Advert payload: public key (32), timestamp (4), signature (64), flags (1), then optional
lat/lon (int32 x 1e6 each, flag 0x10), two optional feature words (0x20, 0x40), name (0x80).
The low 4 bits of flags are the node type (1 chat, 2 repeater, 3 room, 4 sensor).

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
| `meta` | home location, this node's identity and radio settings |

An older advert (lower timestamp) never overwrites a newer name or location.

## Web map

`meshcore-mapper web` serves a read-only JSON API:

| Endpoint | Contents |
|---|---|
| `/api/map` | home, listening node, located nodes (distance, direction, best route as names and as map coordinates), unlocated nodes, hop-to-hop links with counts, totals |
| `/api/node?key=<pubkey>` | one node and every distinct route it was heard over, each hop with a status (below) |
| `/api/messages` | latest 100 messages, with sender names where known |
| `/api/health` | `{"ok": true}` |

Hop status in `/api/node`:

| Status | Meaning | Drawn as |
|---|---|---|
| `located` | one repeater has this ID and shares its location | orange ring on the repeater |
| `no-location` | one repeater has this ID, no location shared | black box |
| `ambiguous` | several repeaters share this ID; all their names are listed | black box |
| `unknown` | no repeater with this ID has advertised yet (`#3f`) | black box |

Black boxes get a stand-in position (`web/route-layout.js`): evenly spaced on the line between
the known stops around them, or, when the node itself has no location, continued outward
from the first known repeater, away from home. These positions show order, not geography.

Overview links (grey lines) count every hop-to-hop segment seen in any advert reception where
both ends have a known location.

The page (`web/`) is plain HTML and JavaScript modules, no build step. Map libraries are vendored
in `web/vendor/` (see `VERSIONS.txt`). Everything shown from the mesh (names, messages) is
HTML-escaped, because it comes from other people's radios.

## Known limits

- The radio only decrypts DMs to itself and channels configured on it. Other traffic is stored
  as raw packets.
- `[SPECULATION]` The radio forwards packets not addressed to it as RX-log frames. Not yet
  observed: from its indoor position with the stock antenna, it heard only ZP69.
