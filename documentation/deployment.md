# Deployment

## Main deployment: VM 1500 with ZP69 over Bluetooth (since 2026-11-27)

| | |
|---|---|
| Host | `eliteboard`, Proxmox VE 9.2.2 |
| VM | **VM 1500** `meshcore-mapper`, Debian 13 (cloud image + standard kernel), 1 core, 512 MB, 6 GB on `local-lvm`, starts on boot |
| VM IP | 10.10.10.8 (DHCP; a reservation in the router would keep it fixed) |
| **Web map** | **http://10.10.10.8/** |
| Radio | RAK4631 `ZP69.🐈‍⬛🤖` over **Bluetooth**: `--port ble:<address>`, paired and trusted in BlueZ |
| Bluetooth adapter | USB dongle Broadcom BCM20702A0 (`0a5c:21e8`) passed through (`usb0`). The host's built-in Intel AX201 Bluetooth hears nothing and is not used. |
| SSH | `debian@<VM IP>` with the eliteboard SSH key (cloud-init); `sudo` for root |
| Everything else | as in the table below (same paths, services, backups, Caddy) |

Deployed with:
```bash
deploy/deploy.sh --port ble:<ZP69 address> --home <LAT,LON> --tiles-from <tiles dir>
```
Building such a VM, the Bluetooth set-up and pairing: [bluetooth.md](bluetooth.md).

The phone app cannot use ZP69 while the logger holds the Bluetooth link (one connection at a
time). To hand it back temporarily: `sudo systemctl stop meshcore-mapper` on the VM.

## CT 100: the first deployment (kept for testing)

Still running with ZingerC3 on USB, its own database and map at http://10.10.10.133/. Kept
until the user says to clean it up.

| | |
|---|---|
| Host | `eliteboard`, 10.10.10.122, Proxmox VE 9.2.2 (amd64) |
| Container | **CT 100** `meshcore-mapper`, Debian 13, unprivileged, 1 core, 256 MB RAM, 10 GB on `local-lvm`, starts on boot |
| Container IP | 10.10.10.133 (DHCP) |
| **Web map** | **http://10.10.10.133/** (Caddy on port 80, LAN only, no HTTPS) |
| Radio | RAK4631 `ZingerC3🐈‍⬛`, passed in as `/dev/serial/by-id/usb-RAKwireless_WisCore_RAK4631_Board_AB32CE7C9DFEBF7E-if00` (gid 20 = dialout) |
| Services | `meshcore-mapper` (listener), `meshcore-mapper-web` (map API on 127.0.0.1:8081), both as user `meshcore`; `caddy`; `meshcore-mapper-backup.timer` (daily) |
| Code | `/opt/meshcore-mapper` (venv in `.venv`; map page in `web/`) |
| Database | `/var/lib/meshcore-mapper/mesh.db` |
| Backups | `/var/lib/meshcore-mapper/backups/` daily, newest 14 kept |
| Basemap | `/var/lib/meshcore-mapper/tiles/` (947 MB, NJ to southern Quebec, zoom 0-14) |
| Caddy config | `/etc/caddy/Caddyfile` from `deploy/Caddyfile` |
| Home location | 41.679614, -72.940745 |

Nothing is installed on the Proxmox host itself; only the template and the container were added.
Inside the container, apt installed: python3-venv, rsync, curl, caddy.

## Web map

Open **http://10.10.10.133/** from any machine on the LAN.

- Map: listening node (dark dot, yellow ring), nodes colored by type, grey lines for every
  hop-to-hop link heard (thicker = heard more often). Hover a node for details.
- **Route view:** click a node (or its row in the side panel) to draw its route to you in orange,
  with a card listing every hop. A node heard over several routes gets one button per route.
  Repeaters whose location is unknown appear as **black boxes** (dark square, white dot) at a
  stand-in position between their neighbors; legs touching a black box are dashed. Close with × or Esc.
- Side panel: **Furthest** (nodes with a location, by distance), **No location** (by hop
  count). Refreshes every 60 s.
- **Chat** tab (top bar, `http://10.10.10.133/#chat`): every known conversation, read-only.
  - **Channels** configured on the radio (read from it on every connect), with their messages.
  - **Heard, not readable**: channel traffic on the air for channels this radio has no key for,
    listed by channel ID with a packet count.
  - **Direct messages** to this node, one conversation per sender.
  - Channel messages show the sender name (MeshCore puts it in the text as `Name: message`),
    time, SNR and hops; day separators; refreshes every 20 s. The address keeps the open
    conversation (`#chat/ch/0`, `#chat/dm/<id>`), so it can be bookmarked.
- Follows the computer's light/dark setting.
- The basemap, fonts, sprites and map libraries are all served from the container, so no
  internet access is needed to view it.

The same stack as taco-analyzer: MapLibre GL + Protomaps PMTiles, with Caddy serving the
tiles file by range requests and proxying `/api/*` to `meshcore-mapper web`.

Refreshing the basemap later (inside the container, from the repo copy):

```bash
OUT=/var/lib/meshcore-mapper/tiles bash /root/meshcore-mapper/deploy/fetch-tiles.sh
```

## Settings tab (login required)

Visible in the top bar only when logged in (and the default password has been changed); the
server refuses `/api/settings` and the import otherwise.

- **Radio**: the connected node's name, radio settings and key.
- **Contacts**: node counts (in the database, heard live, from the contact list, never heard
  live) and **Import contacts from radio**: reads the radio's contact list (up to 350 nodes) and
  adds them to the map. Shows progress and a summary (new / updated / unchanged, with location).
  The radio's list is only read. A contact never overwrites newer information heard live.
- **Change password** (moved here from the top bar). The forced change at first login still
  uses the pop-up.

## Sending messages (login)

Viewing the map and chat needs no login. Sending does.

- **Log in** button, top right. First login: password **`meshcore-mapper`**. That login can do
  nothing until a new password is chosen (at least 10 characters, not the default). The
  server enforces this, not only the page.
- Then each conversation in **Chat** has a message box (Enter sends, Shift+Enter new line),
  with a byte counter (limit 140 bytes; emoji count 4). A **Message** button on companion
  nodes in the map's route card starts a direct-message conversation.
- Your messages appear on the right with their status: waiting to send, sent (direct or
  flood), **delivered** with round-trip time (DMs only), or not sent with the reason.
  Channel messages have no delivery confirmation in MeshCore.
- Limits: one message every 5 s, 30 per hour (shared airtime on the whole mesh).
- Messages are sent as this node (ZingerC3), not as your phone node.
- **Forgot the password:** `mesh reset-password` in the container (back to the default, all
  sessions logged out, must be changed at the next login).
- **Change it:** "Change password" next to Log out. Changing it logs out every other browser.

Security notes:
- Until someone logs in and changes the default password, anyone on the LAN who knows the
  default could do that first. Log in once right after installing.
- The site is plain HTTP on the LAN, so the password crosses the network unencrypted when
  logging in. The session cookie is HttpOnly and SameSite=Strict, and every send needs a
  custom header and matching Origin, so other websites cannot send through your browser.
- After 5 wrong passwords from one address, logins from it are refused for 5 minutes.

## Day-to-day

From the Proxmox host:

```bash
pct enter 100
journalctl -u meshcore-mapper -f      # live log: adverts and messages as they arrive
mesh summary
mesh reach                            # furthest by distance
mesh reach --by hops                  # furthest by hop count
mesh reach --type repeater
mesh paths NAME
```

`mesh` is a shortcut that runs the CLI as the service user against the service database.
Under `pct exec` (non-login shell) use `bash -lc "mesh summary"`, because `/usr/local/bin` is
not on that PATH. The same applies to `mesh-backup` and `mesh-restore`.

## Deploy script

`deploy/deploy.sh` sets up everything on a Debian/Ubuntu machine, VM or LXC container, and is
safe to re-run (updates code and config; keeps the database, tiles and home location).

```bash
deploy/deploy.sh --home 41.679614,-72.940745        # fresh install
deploy/deploy.sh                                    # update an existing install
deploy/deploy.sh --tiles-from /path/to/tiles        # copy the basemap instead of downloading it
deploy/deploy.sh --restore mesh-....db.gz           # new machine, bring the old database along
deploy/deploy.sh --no-map                           # logger only
```

It installs `python3 python3-venv rsync curl` (+ `caddy` unless `--no-map`), the `meshcore`
user, the code in `/opt/meshcore-mapper`, the three services and the backup timer, the Caddy
config (backing up an existing one), the basemap if missing, and the `mesh`, `mesh-backup`,
`mesh-restore` commands. It finishes with a checklist (services running, API answering, map
page and basemap served through Caddy, database readable) and exits non-zero if any fail.

Permissions: `/var/lib/meshcore-mapper` is 755 so Caddy can reach `tiles/`; `mesh.db` is 640
and `backups/` is 750 (owner `meshcore`).

## Backups

```bash
mesh-backup                           # now -> /var/lib/meshcore-mapper/backups/mesh-<UTC>.db.gz
mesh-backup --dir /mnt/nas --keep 30  # elsewhere, keep 30
mesh-restore /var/lib/meshcore-mapper/backups/mesh-20261126T133504Z.db.gz
```

- Backups use SQLite's online backup, so they are consistent while the listener keeps
  writing. (Copying `mesh.db` with `cp` while it runs can give a corrupt copy and misses data
  still in `mesh.db-wal`.)
- A daily systemd timer runs `mesh-backup` and keeps the newest 14 (`BACKUP_KEEP` in
  `/etc/default/meshcore-mapper`). `systemctl list-timers meshcore-mapper-backup.timer` shows the next run.
- Backups are on the same disk as the database. For real protection, copy them off the
  machine (or point `--dir` at another disk).
- `mesh-restore` checks the backup first (gzip, SQLite integrity, expected tables) and refuses
  a bad one without touching anything. Then it stops the services, saves the current database
  as `pre-restore-<UTC>.db.gz`, swaps the backup in (deleting any leftover WAL file from the
  old database), and starts the services again. To undo a restore, restore the
  `pre-restore-*` file. Pruning never deletes `pre-restore-*` files.

Moving to a new machine:

```bash
mesh-backup                                    # on the old machine
deploy/deploy.sh --restore mesh-<UTC>.db.gz    # on the new machine, backup copied over
```

## Updating the code

From a Windows checkout (Git Bash), with the host's SSH key:

```bash
tar --exclude=.git --exclude=data -czf /tmp/mcm.tgz .
scp /tmp/mcm.tgz root@10.10.10.122:/tmp/
ssh root@10.10.10.122 'pct push 100 /tmp/mcm.tgz /root/mcm.tgz && pct exec 100 -- bash -c \
  "rm -rf /root/meshcore-mapper && mkdir /root/meshcore-mapper && \
   tar --no-same-owner -xzf /root/mcm.tgz -C /root/meshcore-mapper && \
   bash /root/meshcore-mapper/deploy/deploy.sh"'
```

`--no-same-owner` is required: without it, tar fails trying to restore Windows user IDs.

## Building a container like this from scratch

```bash
pveam update
pveam download local debian-13-standard_13.6-1_amd64.tar.zst   # pick amd64 explicitly
DEV=$(ls /dev/serial/by-id/*RAK4631*-if00)
pct create 100 local:vztmpl/debian-13-standard_13.6-1_amd64.tar.zst \
  --hostname meshcore-mapper --cores 1 --memory 256 --swap 256 \
  --rootfs local-lvm:10 --net0 name=eth0,bridge=vmbr0,ip=dhcp \
  --unprivileged 1 --features nesting=1 --onboot 1 \
  --dev0 "$DEV,gid=20,mode=0660"
pct start 100
```

Then copy the repo in and run `deploy/deploy.sh` as above. Inside a container the script
skips udev and uses the by-id device as the port.

Pick the template architecture explicitly. Sorting `pveam available` by name picks `arm64`
over `amd64`.

## Other Linux machines

On bare metal or a VM, `sudo deploy/deploy.sh` installs a udev rule that names the radio
`/dev/meshcore` (USB ID `239a:8029`) and points the service at it.

## Test container CT 101

`meshcore-mapper-test`, 10.10.10.209 (DHCP), Debian 13, 10 GB, not started at boot, no radio.
Created to test `deploy.sh`, `mesh-backup` and `mesh-restore`; holds a restored copy of CT 100's
database. Safe to delete (`pct stop 101 && pct destroy 101`).

## Developing the map locally

```bash
python tools/demo_db.py data/demo.db          # fictional DEMO nodes
meshcore-mapper --db data/demo.db web --port 8091 --static web --tiles <tiles dir>
```

`<tiles dir>` needs `basemap.pmtiles`, `fonts/`, `sprites/`. On the Windows PC,
`data/tiles-dev/` links to taco-analyzer's New England tiles (hard link + junctions, no copy).
The dev server supports Range requests itself, so Caddy is not needed locally.

## Untested

- `[SPECULATION]` After unplugging and replugging the radio, CT 100 needs a restart
  (`pct reboot 100`) to see the device again.
- Recovery after an eliteboard reboot (`onboot: 1` is set, but a reboot has not been tested).
- The route view in a visible browser (the map itself was confirmed working by the user in
  Chrome; the route drawing and card were added afterwards).
