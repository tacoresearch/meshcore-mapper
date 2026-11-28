# Deployment

The quick way is in the [README](../README.md): `proxmox.sh` on a Proxmox host makes a VM, and
`install.sh` installs on any Debian/Ubuntu machine and pairs the radio. Both end up running
`deploy/deploy.sh`, described here.

## What gets installed

| | |
|---|---|
| Program | `/opt/meshcore-mapper/bin/meshcore-mapper` (one binary: logger, web app, API, tiles) |
| Web app | `/opt/meshcore-mapper/web/` (built from `webui/`) |
| Database | `/var/lib/meshcore-mapper/mesh.db` (SQLite) |
| Basemap | `/var/lib/meshcore-mapper/tiles/` (`basemap.pmtiles`, `fonts/`, `sprites/`, about 1 GB for 250 miles around home) |
| Backups | `/var/lib/meshcore-mapper/backups/` |
| Services | `meshcore-mapper` (as user `meshcore`, serves port 80 itself), `meshcore-mapper-backup.timer` (daily) |
| Commands | `mesh` (the CLI as the service user), `mesh-backup`, `mesh-restore`, `meshcore-mapper` |
| Build tools | Rust in `/opt/rust`, build cache in `/var/cache/meshcore-mapper` (kept so updates compile faster) |

The radio is the `MESHCORE_MAPPER_PORT` line in `/etc/systemd/system/meshcore-mapper.service`:
a serial device (`/dev/meshcore` from the udev rule, USB ID `239a:8029`) or `ble:<address>`.

## deploy.sh

Run as root from a checkout. Safe to re-run: it rebuilds, keeps the database, tiles and the
radio already set (unless `--port` says otherwise).

```bash
deploy/deploy.sh --home 41.68,-72.94               # USB radio; map for 250 miles around home
deploy/deploy.sh --home 41.68,-72.94 --map-radius 100   # smaller map download
deploy/deploy.sh --port ble:AA:BB:CC:DD:EE:FF      # Bluetooth radio (pair it first, see bluetooth.md)
deploy/deploy.sh --tiles-from /path/to/tiles       # copy the basemap instead of downloading
deploy/deploy.sh --restore mesh-<UTC>.db.gz        # move a database over from another machine
deploy/deploy.sh --help                            # every option
```

It installs `build-essential pkg-config libdbus-1-dev curl rsync` (plus `bluez` for Bluetooth),
Rust (first run only), compiles the server and the web app, installs the files and services,
downloads the basemap, and finishes with a check list (service running, database readable,
radio connected, page and API served, basemap range request) that exits non-zero if anything
failed.

Compiling needs more memory than running: on a machine with under 3 GB of memory plus swap,
the script adds a temporary 3 GB swap file for the build and compiles one job at a time. The
first build takes 5-20 minutes; later ones only rebuild what changed.

## Moving from the Python version

The database, backups and paths are the same, so running `deploy/deploy.sh` from this version
on a machine with the Python version replaces it in place: same `mesh.db`, same radio setting.
It removes the old code and virtualenv from `/opt/meshcore-mapper`, disables the old
`meshcore-mapper-web` service, and stops Caddy (if its Caddyfile was ours), because the one
program serves port 80 itself. Caddy stays installed. Going back: check out the Python version
and run its `deploy.sh`; the database works unchanged.

## Day-to-day

```bash
journalctl -u meshcore-mapper -f      # live log: adverts and messages as they arrive
mesh summary
mesh reach                            # furthest by distance
mesh reach --by hops                  # furthest by hop count
mesh reach --type repeater
mesh paths NAME
mesh reset-password                   # forgot the web password: back to the default
```

To hand a Bluetooth radio to the phone app for a while: `sudo systemctl stop meshcore-mapper`
(the radio takes one connection at a time); `start` it again afterwards.

## Backups

```bash
mesh-backup                           # now -> /var/lib/meshcore-mapper/backups/mesh-<UTC>.db.gz
mesh-backup --dir /mnt/nas --keep 30  # elsewhere, keep 30
mesh-restore /var/lib/meshcore-mapper/backups/mesh-20261126T133504Z.db.gz
```

- Backups use SQLite's online backup, so they are consistent while the logger keeps writing.
  (Copying `mesh.db` with `cp` while it runs can give a corrupt copy.)
- The daily timer keeps the newest 14 (`BACKUP_KEEP` in `/etc/default/meshcore-mapper`).
- Backups sit on the same disk as the database; copy them off the machine for real protection.
- `mesh-restore` checks the backup first and refuses a bad one without touching anything, saves
  the current database as `pre-restore-<UTC>.db.gz`, swaps the backup in and restarts the
  service. Pruning never deletes `pre-restore-*` files.

## Updating

Run the install line from the README again (it downloads the latest code and keeps the radio),
or from a checkout: `sudo ./install.sh`, or `sudo deploy/deploy.sh`.

## Containers and VMs

- **USB radio:** a Proxmox LXC container works. Pass the radio in (`--dev0
  /dev/serial/by-id/...RAK4631...-if00,gid=20,mode=0660`); in a container the script uses the
  by-id device as the port and skips udev.
- **Bluetooth radio:** needs a VM or a real machine; containers cannot use Bluetooth (see
  [bluetooth.md](bluetooth.md)). `proxmox.sh` makes a suitable VM (Debian 13 generic image,
  which has the full kernel, 2 GB, 24 GB disk) and passes a USB Bluetooth dongle through.

### Adding the dongle or radio to an existing VM

In the Proxmox web UI, open the VM, then Hardware, Add, USB Device. Choose
"Use USB Vendor/Device ID" and pick the device: the Bluetooth dongle (here Broadcom
BCM20702A0, `0a5c:21e8`) or the USB radio (RAKwireless WisCore RAK4631, `239a:...`). Click Add.
It hot-plugs, so no reboot is needed. The same from the host's shell:
`qm set <vmid> --usb0 host=0a5c:21e8`.

![Proxmox: Add USB Device, Use USB Vendor/Device ID](artifacts/proxmox-add-usb.png)

Then pair from inside the VM: `sudo bash install.sh` from the checkout and pick Bluetooth or
USB. The `systemd-ssh-generator` and `Bluetooth: BNEP` lines are kernel messages printed on the
console while bluez installs; they are harmless.

![install.sh: choose Bluetooth](artifacts/install-choose-bluetooth.png)

It scans for 20 seconds and lists the MeshCore radios it heard. Pick one, then type its PIN.

![install.sh: pick the radio](artifacts/install-pick-radio.png)

Until the Rust version is merged to `main`, use the checkout's `install.sh`, not the curl
one-liner (that still installs the Python version).

## Developing

```bash
cd server && cargo test                                   # server tests
meshcore-mapper demo-db data/demo.db                      # fictional DEMO nodes
meshcore-mapper --db data/demo.db web --port 8091 --static webui/dist --tiles <tiles dir>
cd webui && ./build.sh                                    # rebuild the web app into webui/dist
```

Details: [server/README-dev.md](../server/README-dev.md) and `webui/README-dev.md`.
