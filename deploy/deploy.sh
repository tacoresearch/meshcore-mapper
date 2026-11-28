#!/usr/bin/env bash
# Build and set up meshcore-mapper on a Debian/Ubuntu machine, VM or Proxmox LXC container.
# Safe to re-run: rebuilds and updates the program, keeps the database, tiles and radio choice.
#
# Run as root from the repo folder:
#   deploy/deploy.sh --home 41.68,-72.94
#
# Options:
#   --home LAT,LON       listening location, for distances (can also be set later: mesh set-home)
#   --map-radius MI      download the basemap for MI miles around --home (default 250, about 1 GB)
#   --port DEVICE       radio serial device (default: the current one, else auto-detect, see
#                        below), or ble:AA:BB:CC:DD:EE:FF for a radio over Bluetooth (pair it
#                        first, see documentation/bluetooth.md; needs a VM or bare metal, not a
#                        container)
#   --no-map             logger only: no web app, no tiles
#   --tiles-from DIR     copy the basemap from DIR (basemap.pmtiles, fonts/, sprites/) instead of downloading
#   --skip-tiles         don't fetch tiles now (map shows no basemap until deploy/fetch-tiles.sh is run)
#   --backup-keep N      daily backups to keep (default 14, 0 = keep all)
#   --restore FILE       after installing, restore this backup (from mesh-backup) into the new install
#
# Radio port auto-detect: in a container, the passed-through /dev/serial/by-id/*RAK4631*
# device; otherwise a udev rule creates /dev/meshcore for USB ID 239a:8029.
#
# Builds from source: installs the Rust toolchain into /opt/rust (first run only, ~1 GB) and
# compiles the server and the browser app. The first build takes 5-20 minutes depending on the
# machine; later runs reuse the build cache in /var/cache/meshcore-mapper.
#
# Installs (apt): build-essential pkg-config libdbus-1-dev curl rsync, plus bluez
# for a Bluetooth radio. Downloads: Rust (rustup), crates from crates.io, wasm-bindgen-cli, and
# the basemap (about 1 GB for 250 miles) unless --tiles-from/--skip-tiles.
set -euo pipefail

HOME_LL=""
MAP_RADIUS=250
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
        --map-radius) MAP_RADIUS="$2"; shift 2 ;;
        --no-map) MAP=no; shift ;;
        --tiles-from) TILES_FROM="$2"; shift 2 ;;
        --skip-tiles) SKIP_TILES=yes; shift ;;
        --backup-keep) BACKUP_KEEP="$2"; shift 2 ;;
        --restore) RESTORE="$2"; shift 2 ;;
        -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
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
    awk -F, '{ exit !($1 >= -90 && $1 <= 90 && $2 >= -180 && $2 <= 180) }' <<<"$HOME_LL" \
        || die "--home out of range: latitude is -90..90, longitude -180..180 (e.g. 41.68,-72.94)"
fi
[[ "$MAP_RADIUS" =~ ^[0-9]+$ && $MAP_RADIUS -ge 10 ]] || die "--map-radius must be a number of miles, 10 or more"
[[ "$BACKUP_KEEP" =~ ^[0-9]+$ ]] || die "--backup-keep must be a number"
[[ -z "$TILES_FROM" || -f "$TILES_FROM/basemap.pmtiles" ]] || die "--tiles-from: no basemap.pmtiles in $TILES_FROM"
[[ -z "$RESTORE" || -f "$RESTORE" ]] || die "--restore: file not found: $RESTORE"

REPO="$(cd "$(dirname "$0")/.." && pwd)"
[[ -f "$REPO/server/Cargo.toml" && -f "$REPO/webui/build.sh" ]] || die "run from a meshcore-mapper checkout"
OPT=/opt/meshcore-mapper
VAR=/var/lib/meshcore-mapper
CACHE=/var/cache/meshcore-mapper
UNIT=/etc/systemd/system/meshcore-mapper.service
export DEBIAN_FRONTEND=noninteractive

IN_CONTAINER=no
systemd-detect-virt --container --quiet 2>/dev/null && IN_CONTAINER=yes

# No --port: keep the radio this machine already uses, so re-running to update never switches radios.
if [[ -z "$PORT" && -f "$UNIT" ]]; then
    PORT="$(sed -n 's/^Environment=MESHCORE_MAPPER_PORT=//p' "$UNIT")"
fi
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
    echo "   (radio not present at $PORT right now; the logger keeps retrying until it is)"
fi

# ---------------------------------------------------------------- packages
say "Installing packages"
PKGS=(build-essential pkg-config libdbus-1-dev curl ca-certificates rsync)
[[ $BLE == yes ]] && PKGS+=(bluez)
apt-get update -q >/dev/null
apt-get install -y -q "${PKGS[@]}" >/dev/null

# ---------------------------------------------------------------- build
export RUSTUP_HOME=/opt/rust/rustup CARGO_HOME=/opt/rust/cargo
export PATH="$CARGO_HOME/bin:$PATH"
if ! command -v cargo >/dev/null || [[ "$(command -v cargo)" != "$CARGO_HOME/bin/cargo" ]]; then
    say "Installing the Rust toolchain into /opt/rust (first time only)"
    curl -fsSL https://sh.rustup.rs | sh -s -- -y -q --profile minimal --no-modify-path >/dev/null
fi
rustup -q update stable >/dev/null 2>&1 || true
[[ $MAP == yes ]] && rustup -q target add wasm32-unknown-unknown >/dev/null

# Compiling needs more memory than running. On a small machine add swap for the build only.
SWAP=""
cleanup_swap() { [[ -n "$SWAP" ]] && { swapoff "$SWAP" 2>/dev/null || true; rm -f "$SWAP"; }; }
trap cleanup_swap EXIT
MEM_MB=$(( $(awk '/MemTotal/ {print $2}' /proc/meminfo) / 1024 ))
SWAP_MB=$(( $(awk '/SwapTotal/ {print $2}' /proc/meminfo) / 1024 ))
if (( MEM_MB + SWAP_MB < 3000 )) && [[ $IN_CONTAINER == no ]]; then
    SWAP=/var/tmp/meshcore-mapper-build.swap
    say "Only ${MEM_MB} MB of memory: adding 3 GB of swap while compiling"
    rm -f "$SWAP"
    fallocate -l 3G "$SWAP" 2>/dev/null || dd if=/dev/zero of="$SWAP" bs=1M count=3072 status=none
    chmod 600 "$SWAP"; mkswap -q "$SWAP" >/dev/null; swapon "$SWAP"
fi
# Few cores and little memory: one compile job at a time avoids running out of memory.
JOBS=$(nproc); (( MEM_MB < 2000 )) && JOBS=1

install -d "$CACHE"
say "Compiling the server (the first time takes a while)"
CARGO_TARGET_DIR="$CACHE/server" cargo build -q --release --locked -j "$JOBS" \
    --manifest-path "$REPO/server/Cargo.toml"
BIN="$CACHE/server/release/meshcore-mapper"
[[ -x "$BIN" ]] || die "build produced no binary"

STAGE="$CACHE/stage"
rm -rf "$STAGE" && install -d "$STAGE/bin" "$STAGE/deploy"
install -m 755 "$BIN" "$STAGE/bin/meshcore-mapper"
cp -a "$REPO/deploy/." "$STAGE/deploy/"
if [[ $MAP == yes ]]; then
    say "Compiling the web app"
    CARGO_TARGET_DIR="$CACHE/webui" CARGO_BUILD_JOBS="$JOBS" bash "$REPO/webui/build.sh"
    [[ -f "$REPO/webui/dist/index.html" ]] || die "web app build produced no dist/index.html"
    cp -a "$REPO/webui/dist" "$STAGE/web"
fi

# ---------------------------------------------------------------- user and files
say "Installing to $OPT"
id meshcore &>/dev/null || useradd --system --home "$VAR" --shell /usr/sbin/nologin -G dialout meshcore
id -nG meshcore | grep -qw dialout || usermod -aG dialout meshcore
if [[ $BLE == yes ]]; then
    # BlueZ's D-Bus policy lets the 'bluetooth' group use the adapter.
    id -nG meshcore | grep -qw bluetooth || usermod -aG bluetooth meshcore
fi
install -d -o meshcore -g meshcore "$VAR" "$VAR/backups"
chmod 755 "$VAR"
chmod 750 "$VAR/backups"
[[ -f "$VAR/mesh.db" ]] && chmod 640 "$VAR/mesh.db"
# --delete also clears out an older Python install (its .venv and source) in the same place.
install -d "$OPT"
rsync -a --delete "$STAGE"/ "$OPT"/

ln -sf "$OPT/bin/meshcore-mapper" /usr/local/bin/meshcore-mapper
install -m 755 "$REPO/deploy/mesh-backup" /usr/local/bin/mesh-backup
install -m 755 "$REPO/deploy/mesh-restore" /usr/local/bin/mesh-restore
cat > /usr/local/bin/mesh <<'EOF'
#!/bin/sh
# Shortcut: run meshcore-mapper as the service user against the service database.
exec runuser -u meshcore -- env MESHCORE_MAPPER_DB=/var/lib/meshcore-mapper/mesh.db \
    /opt/meshcore-mapper/bin/meshcore-mapper "$@"
EOF
chmod 755 /usr/local/bin/mesh

cat > /etc/default/meshcore-mapper <<EOF
# Read by meshcore-mapper-backup.service
BACKUP_KEEP=$BACKUP_KEEP
EOF

# ---------------------------------------------------------------- older Python install
# The Python version ran a separate web API service behind Caddy. One program does both now and
# serves port 80 itself, so retire those (Caddy itself stays installed, only stopped).
if systemctl list-unit-files meshcore-mapper-web.service &>/dev/null \
        && [[ -f /etc/systemd/system/meshcore-mapper-web.service ]]; then
    say "Retiring the old Python web service"
    systemctl disable -q --now meshcore-mapper-web 2>/dev/null || true
    rm -f /etc/systemd/system/meshcore-mapper-web.service
fi
if [[ $MAP == yes && -f /etc/caddy/Caddyfile ]] && grep -q 'meshcore-mapper' /etc/caddy/Caddyfile \
        && systemctl is-enabled -q caddy 2>/dev/null; then
    say "Stopping Caddy (meshcore-mapper now serves port 80 itself)"
    systemctl disable -q --now caddy || true
fi

# ---------------------------------------------------------------- systemd
say "Installing services"
if [[ $PORT == /dev/meshcore ]]; then
    install -m 644 "$REPO/deploy/99-meshcore.rules" /etc/udev/rules.d/99-meshcore.rules
    udevadm control --reload-rules && udevadm trigger --subsystem-match=tty || true
fi
{
    if [[ $PORT == /dev/meshcore ]]; then
        cat "$REPO/deploy/meshcore-mapper.service"
    else
        # No udev symlink: drop the device-unit ordering and point at the given port.
        sed -e '/dev-meshcore.device/d' \
            -e "s|^Environment=MESHCORE_MAPPER_PORT=.*|Environment=MESHCORE_MAPPER_PORT=$PORT|" \
            "$REPO/deploy/meshcore-mapper.service"
    fi
} > "$UNIT.new"
if [[ $BLE == yes ]]; then  # start after the Bluetooth stack
    sed -i -e 's|^After=network.target.*|After=network.target bluetooth.service|' \
           -e '/^After=/a Wants=bluetooth.service' "$UNIT.new"
fi
if [[ $MAP == no ]]; then   # logger only
    sed -i -e 's|^ExecStart=\(.*\) run$|ExecStart=\1 listen|' "$UNIT.new"
fi
chmod 644 "$UNIT.new" && mv "$UNIT.new" "$UNIT"
for f in meshcore-mapper-backup.service meshcore-mapper-backup.timer; do
    install -m 644 "$REPO/deploy/$f" "/etc/systemd/system/$f"
done
systemctl daemon-reload
START="$(date '+%Y-%m-%d %H:%M:%S')"
systemctl enable -q meshcore-mapper meshcore-mapper-backup.timer
systemctl restart meshcore-mapper
systemctl start meshcore-mapper-backup.timer

# ---------------------------------------------------------------- map tiles
if [[ $MAP == yes ]]; then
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
        if [[ -n "$HOME_LL" ]]; then
            # Box of MAP_RADIUS miles around home (69 miles per degree of latitude).
            BBOX="$(awk -F, -v r="$MAP_RADIUS" '{
                la = $1; lo = $2; dla = r / 69; c = cos(la * 3.14159265 / 180); if (c < 0.05) c = 0.05
                dlo = r / (69 * c); if (dlo > 180) dlo = 180
                s = la - dla; n = la + dla; w = lo - dlo; e = lo + dlo
                if (s < -85) s = -85; if (n > 85) n = 85; if (w < -180) w = -180; if (e > 180) e = 180
                printf "%.2f,%.2f,%.2f,%.2f", w, s, e, n }' <<<"$HOME_LL")"
            say "Downloading the basemap for $MAP_RADIUS miles around $HOME_LL"
            OUT="$TILES" BBOX="$BBOX" bash "$REPO/deploy/fetch-tiles.sh"
        else
            say "Downloading the default basemap (no --home given: New Jersey to southern Quebec)"
            OUT="$TILES" bash "$REPO/deploy/fetch-tiles.sh"
        fi
    fi
    [[ -d "$TILES" ]] && chmod -R a+rX "$TILES"
fi

# ---------------------------------------------------------------- data
if [[ -n "$RESTORE" ]]; then
    say "Restoring $RESTORE"
    /usr/local/bin/mesh-restore "$RESTORE" --yes
fi
if [[ -n "$HOME_LL" ]]; then
    /usr/local/bin/mesh set-home "${HOME_LL%,*}" "${HOME_LL#*,}" >/dev/null
fi

# ---------------------------------------------------------------- smoke test
say "Checking"
FAIL=0
check() { if eval "$2" >/dev/null 2>&1; then printf '   ok    %s\n' "$1"; else printf '   FAIL  %s\n' "$1"; FAIL=1; fi; }
sleep 2
RETRY="--retry 5 --retry-delay 1 --retry-all-errors"
check "service running"              "systemctl is-active --quiet meshcore-mapper"
check "backup timer scheduled"       "systemctl is-active --quiet meshcore-mapper-backup.timer"
check "database readable"            "$OPT/bin/meshcore-mapper verify $VAR/mesh.db"
if [[ $BLE == yes ]]; then
    check "radio paired over Bluetooth" "bluetoothctl info $BLE_MAC | grep 'Paired: yes' >/dev/null"
fi
# The logger logs "connected to <name>" once the radio answers. Bluetooth can take ~20 s.
radio_connected() {
    local i
    for i in $(seq 1 45); do
        journalctl -u meshcore-mapper --since "$START" -o cat 2>/dev/null | grep 'connected to' >/dev/null && return 0
        sleep 1
    done
    return 1
}
check "logger connected to radio"    "radio_connected"
if [[ $MAP == yes ]]; then
    check "API answers"              "curl -fsS $RETRY http://127.0.0.1/api/health"
    check "map page served"          "curl -fsS $RETRY http://127.0.0.1/ | grep 'Mesh reach' >/dev/null"
    check "map data"                 "curl -fsS $RETRY http://127.0.0.1/api/map"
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
