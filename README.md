# meshcore-mapper

Logs everything a USB-connected MeshCore companion node hears, so you can see how far the
mesh reaches and which repeaters get it there. There is no limit on node count (the radio's
own contact list stops at 350).

Each flood advert carries the list of repeaters it passed through, so every advert heard is a
recorded route from that node to you.

## Use

**Map: http://10.10.10.133/** (from the LAN). Nodes, the routes they were heard over, and
the furthest-reach list. The **Chat** tab lists every known channel and direct-message
conversation. Viewing is open; **Log in** (top right) to send messages and reply. The first
login uses the default password `meshcore-mapper` and must change it.

Command line, inside the container:

```bash
mesh summary                 # what has been collected
mesh reach                   # furthest nodes by distance
mesh reach --by hops         # furthest by hop count
mesh reach --type repeater   # edge of the repeater network
mesh paths NAME              # every route seen to one node
journalctl -u meshcore-mapper -f
mesh-backup                  # back up now (also runs daily)
mesh-restore FILE            # restore a backup
mesh reset-password          # forgot the web password: back to the default, change at next login
```

Currently running in Proxmox container 100 on eliteboard (10.10.10.122). Open it with `pct enter 100`.

## Install

Debian/Ubuntu (machine, VM or LXC container), as root, from the repo folder:

```bash
deploy/deploy.sh --home LAT,LON
```

Installs everything (logger, map, ~950 MB basemap, daily backups), then checks it all works.
Safe to re-run to update. `deploy/deploy.sh --help` for options, e.g. `--restore FILE` to move
an existing database onto a new machine.

On a development machine: `pip install -e .[test]`, `pytest`, `meshcore-mapper listen --port COM3`.

## Documentation

- [How it works](documentation/how-it-works.md): protocol, packet format, database, map API
- [Deployment](documentation/deployment.md): the eliteboard container, web map, updates, rebuilding
- [Daily logs](documentation/log/): everything done, including mistakes
- [Publishing](documentation/publishing.md): what to remove before making the repo public, and the check script
