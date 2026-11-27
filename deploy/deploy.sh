#!/usr/bin/env bash
# Set up meshcore-mapper on a Debian/Ubuntu machine, VM or Proxmox LXC container.
# Safe to re-run: updates the code and config, keeps the database and tiles.
#
# Run as root from the repo folder:
#   deploy/deploy.sh --home 41.68,-72.94
#
# Options:
#   --home LAT,LON       listening location, for distances (can also be set later: mesh set-home)
#   --port DEVICE        radio serial device (default: auto-detect, see below), or
#                        ble:AA:BB:CC:DD:EE:FF for a radio over Bluetooth (pair it first, see
#                        documentation/bluetooth.md; needs a VM or bare metal, not a container)
#   --no-map             logger only: no Caddy, no web map, no tiles
#   --tiles-from DIR     copy the basemap from DIR (basemap.pmtiles, fonts/, sprites/) instead of downloading
#   --skip-tiles         don't fetch tiles now (map shows no basemap until deploy/fetch-tiles.sh is run)
#   --backup-keep N      daily backups to keep (default 14, 0 = keep all)
#   --restore FILE       after installing, restore this backup (from mesh-backup) into the new install
#
# Radio port auto-detect: in a container, the passed-through /dev/serial/by-id/*RAK4631*
# device; otherwise a udev rule creates /dev/meshcore for USB ID 239a:8029.
#
# Installs (apt): python3 python3-venv rsync curl, plus caddy unless --no-map, plus bluez for
# a Bluetooth radio.
# Downloads: pyserial (and bleak for Bluetooth) from PyPI; the basemap (~950 MB) unless
# --tiles-from/--skip-tiles.
set -euo pipefail

HOME_LL=""
PORT=""
MAP=yes
TILES_FROM=""
SKIP_TILES=no
BACKUP_KEEP=14
RESTORE=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --home) HOME_LL="$2"; shift 2 ;;
        --port) PORT="$2"; shift 2 ;;
        --no-map) MAP=no; shift ;;
        --tiles-from) TILES_FROM="$2"; shift 2 ;;
        --skip-tiles) SKIP_TILES=yes; shift ;;
        --backup-keep) BACKUP_KEEP="$2"; shift 2 ;;
        --restore) RESTORE="$2"; shift 2 ;;
        -h|--help) sed -n '2,28p' "$0"; exit 0 ;;
        *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
done

say() { printf '\033[1;33m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m!!\033[0m %s\n' "$*" >&2; exit 1; }

[[ $EUID -eq 0 ]] || die "run as root (sudo deploy/deploy.sh ...)"
command -v apt-get >/dev/null || die "needs a Debian/Ubuntu system (apt-get not found)"
command -v systemctl >/dev/null || die "needs systemd"
if [[ -n "$HOME_LL" ]]; then
    [[ "$HOME_LL" =~ ^-?[0-9]+(\.[0-9]+)?,-?[0-9]+(\.[0-9]+)?$ ]] || die "--home must look like 41.68,-72.94"
fi
[[ "$BACKUP_KEEP" =~ ^[0-9]+$ ]] || die "--backup-keep must be a number"
[[ -z "$TILES_FROM" || -f "$TILES_FROM/basemap.pmtiles" ]] || die "--tiles-from: no basemap.pmtiles in $TILES_FROM"
[[ -z "$RESTORE" || -f "$RESTORE" ]] || die "--restore: file not found: $RESTORE"

REPO="$(cd "$(dirname "$0")/.." && pwd)"
[[ -f "$REPO/pyproject.toml" && -d "$REPO/src/meshcore_mapper" ]] || die "run from a meshcore-mapper checkout"
OPT=/opt/meshcore-mapper
VAR=/var/lib/meshcore-mapper
export DEBIAN_FRONTEND=noninteractive

IN_CONTAINER=no
systemd-detect-virt --container --quiet 2>/dev/null && IN_CONTAINER=yes

if [[ -z "$PORT" ]]; then
    if [[ $IN_CONTAINER == yes ]]; then
        PORT="$(ls /dev/serial/by-id/*RAK4631* 2>/dev/null | head -1 || true)"
        PORT="${PORT:-/dev/ttyACM0}"
    else
        PORT=/dev/meshcore
    fi
fi
BLE=no
BLE_MAC=""
if [[ "${PORT,,}" == ble:* ]]; then
    BLE=yes
    BLE_MAC="${PORT:4}"
    BLE_MAC="${BLE_MAC^^}"
    [[ "$BLE_MAC" =~ ^([0-9A-F]{2}:){5}[0-9A-F]{2}$ ]] || die "--port ble: needs a Bluetooth address like ble:AA:BB:CC:DD:EE:FF"
    [[ $IN_CONTAINER == yes ]] && die "Bluetooth does not work inside a container (see documentation/bluetooth.md); use a VM"
    PORT="ble:$BLE_MAC"
fi
say "container: $IN_CONTAINER   radio: $PORT   map: $MAP"
if [[ $BLE == no && ! -e "$PORT" ]]; then
    echo "   (radio not present at $PORT right now; the listener keeps retrying until it is)"
fi

# ---------------------------------------------------------------- packages
say "Installing packages"
PKGS=(python3 python3-venv rsync curl)
[[ $MAP == yes ]] && PKGS+=(caddy)
[[ $BLE == yes ]] && PKGS+=(bluez)
apt-get update -q >/dev/null
apt-get install -y -q "${PKGS[@]}" >/dev/null
python3 -c 'import sys; sys.exit(sys.version_info < (3, 10))' || die "Python 3.10+ required"

# ---------------------------------------------------------------- user and code
say "Installing code to $OPT"
id meshcore &>/dev/null || useradd --system --home "$VAR" --shell /usr/sbin/nologin -G dialout meshcore
id -nG meshcore | grep -qw dialout || usermod -aG dialout meshcore
# $VAR must be traversable so Caddy can reach $VAR/tiles; the database and backups stay private.
install -d -o meshcore -g meshcore "$VAR" "$VAR/backups"
chmod 755 "$VAR"
chmod 750 "$VAR/backups"
[[ -f "$VAR/mesh.db" ]] && chmod 640 "$VAR/mesh.db"
install -d "$OPT"
rsync -a --delete --exclude .git --exclude data --exclude .venv --exclude '*.egg-info' --exclude __pycache__ "$REPO"/ "$OPT"/
[[ -x "$OPT/.venv/bin/python" ]] || python3 -m venv "$OPT/.venv"
if [[ $BLE == yes ]]; then
    "$OPT/.venv/bin/pip" install -q --upgrade "$OPT[ble]"
    # BlueZ's D-Bus policy lets the 'bluetooth' group use the adapter.
    id -nG meshcore | grep -qw bluetooth || usermod -aG bluetooth meshcore
else
    "$OPT/.venv/bin/pip" install -q --upgrade "$OPT"
fi

ln -sf "$OPT/.venv/bin/meshcore-mapper" /usr/local/bin/meshcore-mapper
install -m 755 "$REPO/deploy/mesh-backup" /usr/local/bin/mesh-backup
install -m 755 "$REPO/deploy/mesh-restore" /usr/local/bin/mesh-restore
cat > /usr/local/bin/mesh <<'EOF'
#!/bin/sh
# Shortcut: run meshcore-mapper as the service user against the service database.
exec runuser -u meshcore -- env MESHCORE_MAPPER_DB=/var/lib/meshcore-mapper/mesh.db \
    /opt/meshcore-mapper/.venv/bin/meshcore-mapper "$@"
EOF
chmod 755 /usr/local/bin/mesh

cat > /etc/default/meshcore-mapper <<EOF
# Read by meshcore-mapper-backup.service
BACKUP_KEEP=$BACKUP_KEEP
EOF

# ---------------------------------------------------------------- systemd
say "Installing services"
UNIT=/etc/systemd/system/meshcore-mapper.service
if [[ $PORT == /dev/meshcore ]]; then
    install -m 644 "$REPO/deploy/99-meshcore.rules" /etc/udev/rules.d/99-meshcore.rules
    udevadm control --reload-rules && udevadm trigger --subsystem-match=tty || true
    install -m 644 "$REPO/deploy/meshcore-mapper.service" "$UNIT"
else
    # No udev symlink: drop the device-unit ordering and point at the given port.
    sed -e '/dev-meshcore.device/d' \
        -e "s|^Environment=MESHCORE_MAPPER_PORT=.*|Environment=MESHCORE_MAPPER_PORT=$PORT|" \
        "$REPO/deploy/meshcore-mapper.service" > "$UNIT"
    if [[ $BLE == yes ]]; then  # start after the Bluetooth stack
        sed -i -e 's|^After=network.target.*|After=network.target bluetooth.service|' \
               -e '/^After=/a Wants=bluetooth.service' "$UNIT"
    fi
    chmod 644 "$UNIT"
fi
for f in meshcore-mapper-web.service meshcore-mapper-backup.service meshcore-mapper-backup.timer; do
    install -m 644 "$REPO/deploy/$f" "/etc/systemd/system/$f"
done
systemctl daemon-reload
START="$(date '+%Y-%m-%d %H:%M:%S')"
systemctl enable -q meshcore-mapper meshcore-mapper-web meshcore-mapper-backup.timer
systemctl restart meshcore-mapper meshcore-mapper-web
systemctl start meshcore-mapper-backup.timer

# ---------------------------------------------------------------- web map
if [[ $MAP == yes ]]; then
    say "Configuring Caddy"
    if [[ -f /etc/caddy/Caddyfile ]] && ! cmp -s /etc/caddy/Caddyfile "$REPO/deploy/Caddyfile"; then
        cp /etc/caddy/Caddyfile "/etc/caddy/Caddyfile.bak.$(date +%Y%m%d%H%M%S)"
    fi
    install -m 644 "$REPO/deploy/Caddyfile" /etc/caddy/Caddyfile
    caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile >/dev/null 2>&1 || die "Caddyfile invalid"
    systemctl enable -q caddy
    systemctl reload-or-restart caddy

    TILES="$VAR/tiles"
    if [[ -f "$TILES/basemap.pmtiles" ]]; then
        say "Basemap already present ($(du -sh "$TILES" | cut -f1)); keeping it"
    elif [[ -n "$TILES_FROM" ]]; then
        say "Copying basemap from $TILES_FROM"
        install -d "$TILES"
        rsync -a "$TILES_FROM"/basemap.pmtiles "$TILES_FROM"/fonts "$TILES_FROM"/sprites "$TILES"/
    elif [[ $SKIP_TILES == yes ]]; then
        say "Skipping basemap (--skip-tiles). Later: OUT=$TILES $OPT/deploy/fetch-tiles.sh"
    else
        say "Downloading basemap (~950 MB)"
        OUT="$TILES" bash "$REPO/deploy/fetch-tiles.sh"
    fi
    [[ -d "$TILES" ]] && chmod -R a+rX "$TILES"
fi

# ---------------------------------------------------------------- data
if [[ -n "$RESTORE" ]]; then
    say "Restoring $RESTORE"
    /usr/local/bin/mesh-restore "$RESTORE" --yes
fi
if [[ -n "$HOME_LL" ]]; then
    /usr/local/bin/mesh set-home "${HOME_LL%,*}" "${HOME_LL#*,}" 2>/dev/null
fi

# ---------------------------------------------------------------- smoke test
say "Checking"
FAIL=0
check() { if eval "$2" >/dev/null 2>&1; then printf '   ok    %s\n' "$1"; else printf '   FAIL  %s\n' "$1"; FAIL=1; fi; }
sleep 2
# Caddy was just reloaded; give it a few seconds rather than failing on the first try.
RETRY="--retry 5 --retry-delay 1 --retry-all-errors"
check "listener service running"     "systemctl is-active --quiet meshcore-mapper"
check "web API service running"      "systemctl is-active --quiet meshcore-mapper-web"
check "backup timer scheduled"       "systemctl is-active --quiet meshcore-mapper-backup.timer"
check "API answers"                  "curl -fsS --retry 5 --retry-delay 1 --retry-connrefused http://127.0.0.1:8081/api/health"
check "database readable"            "$OPT/.venv/bin/meshcore-mapper verify $VAR/mesh.db"
if [[ $BLE == yes ]]; then
    check "radio paired over Bluetooth" "bluetoothctl info $BLE_MAC | grep 'Paired: yes' >/dev/null"
fi
# The listener logs "connected to <name>" once the radio answers. Bluetooth can take ~20 s.
radio_connected() {
    local i
    for i in $(seq 1 45); do
        journalctl -u meshcore-mapper --since "$START" -o cat 2>/dev/null | grep 'connected to' >/dev/null && return 0
        sleep 1
    done
    return 1
}
check "listener connected to radio"  "radio_connected"
if [[ $MAP == yes ]]; then
    check "caddy running"            "systemctl is-active --quiet caddy"
    check "map page served"          "curl -fsS $RETRY http://127.0.0.1/ | grep 'Mesh reach' >/dev/null"
    check "API through caddy"        "curl -fsS $RETRY http://127.0.0.1/api/map"
    if [[ -f "$VAR/tiles/basemap.pmtiles" ]]; then
        check "basemap range request" "curl -fsS $RETRY -o /dev/null -w '%{http_code}' -H 'Range: bytes=0-126' http://127.0.0.1/tiles/basemap.pmtiles | grep 206 >/dev/null"
    fi
fi
if [[ $BLE == no && ! -e "$PORT" ]]; then printf '   note  radio not present at %s\n' "$PORT"; fi

echo
echo "Logger log:  journalctl -u meshcore-mapper -f"
echo "Reports:     mesh summary | mesh reach | mesh paths NAME"
echo "Backups:     daily to $VAR/backups (keep $BACKUP_KEEP); now: mesh-backup; restore: mesh-restore FILE"
[[ $MAP == yes ]] && echo "Map:         http://$(hostname -I | awk '{print $1}')/"
exit $FAIL
