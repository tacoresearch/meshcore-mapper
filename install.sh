#!/usr/bin/env bash
# meshcore-mapper installer for a Debian/Ubuntu PC or VM.
#
#   curl -fsSL https://raw.githubusercontent.com/tacoresearch/meshcore-mapper/main/install.sh | sudo bash
#
# or, from a checkout:  sudo ./install.sh
#
# Asks which radio to use (USB, or scans for Bluetooth radios and pairs one), then runs
# deploy/deploy.sh. Re-run any time to update or to change the radio.
set -euo pipefail

REPO_URL="${MESHCORE_MAPPER_REPO:-https://github.com/tacoresearch/meshcore-mapper}"
BRANCH="${MESHCORE_MAPPER_BRANCH:-main}"
UNIT=/etc/systemd/system/meshcore-mapper.service

say() { printf '\033[1;33m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m!!\033[0m %s\n' "$*" >&2; exit 1; }
# Questions come from the terminal even when this script arrives through a pipe (curl | bash).
ask() { local a; read -e -r -p "$1" a </dev/tty || a=""; printf '%s' "$a"; }

[[ $EUID -eq 0 ]] || die "run as root: sudo bash install.sh"
command -v apt-get >/dev/null || die "needs Debian or Ubuntu"
[[ -r /dev/tty ]] || die "run this from a terminal (it asks a few questions)"
# Keep kernel messages (bluez loading, systemd generators) from printing over the questions on
# a VM's console. Only until the next reboot.
dmesg -n 1 2>/dev/null || true

# ---------------------------------------------------------------- get the code
HERE="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
if [[ -n "$HERE" && -f "$HERE/deploy/deploy.sh" ]]; then
    SRC="$HERE"
else
    say "Downloading meshcore-mapper"
    apt-get update -q >/dev/null
    apt-get install -y -q curl ca-certificates tar >/dev/null
    SRC=/root/meshcore-mapper
    rm -rf "$SRC.new" && mkdir -p "$SRC.new"
    curl -fsSL "$REPO_URL/archive/refs/heads/$BRANCH.tar.gz" | tar -xz --strip-components=1 -C "$SRC.new" \
        || die "download failed: $REPO_URL ($BRANCH)"
    rm -rf "$SRC" && mv "$SRC.new" "$SRC"
fi
# This installer and the code it downloads must come from the same branch (e.g. install.sh from
# Dev but the code from main, because MESHCORE_MAPPER_BRANCH wasn't set).
grep -q -- '--map-radius' "$SRC/deploy/deploy.sh" 2>/dev/null \
    || die "the downloaded code ($BRANCH) doesn't match this installer. If you ran install.sh from a
   branch other than main, pass it on: ... | sudo MESHCORE_MAPPER_BRANCH=<branch> bash"

# ---------------------------------------------------------------- pick the radio
bluetooth_radio() {
    systemd-detect-virt --container --quiet 2>/dev/null \
        && die "Bluetooth does not work inside a container (LXC). Use a VM or a real PC."
    # Check for an adapter first: without one, bluetoothd does not start and bluetoothctl waits forever.
    compgen -G '/sys/class/bluetooth/hci*' >/dev/null \
        || die "no Bluetooth adapter found. Plug in a USB Bluetooth dongle (in Proxmox: pass it through to the VM)."
    say "Installing Bluetooth"
    apt-get install -y -q bluez >/dev/null
    systemctl enable -q --now bluetooth
    sleep 2
    timeout 10 bluetoothctl list | grep -q Controller || die "the Bluetooth service did not start (systemctl status bluetooth)"
    # The logger may hold a radio; a connected radio does not advertise, so let it go while scanning.
    systemctl stop meshcore-mapper 2>/dev/null || true

    say "Scanning for radios for 20 seconds (close the MeshCore phone app so the radio is free)"
    bluetoothctl --timeout 20 scan on >/dev/null 2>&1 || true
    mapfile -t DEVS < <(bluetoothctl devices | grep -i 'meshcore' || true)
    if [[ ${#DEVS[@]} -eq 0 ]]; then
        echo "   No MeshCore radios found. All named devices:"
        mapfile -t DEVS < <(bluetoothctl devices | awk 'NF>=3 && $3 !~ /^([0-9A-F]{2}-){5}/' || true)
    fi
    [[ ${#DEVS[@]} -gt 0 ]] || die "nothing found. Is the radio on, nearby, and not connected to a phone?"
    local i
    for i in "${!DEVS[@]}"; do printf '   %d) %s\n' "$((i + 1))" "$(cut -d' ' -f3- <<<"${DEVS[$i]}")  [$(cut -d' ' -f2 <<<"${DEVS[$i]}")]"; done
    local n; n="$(ask "Which radio? [1] ")"; n="${n:-1}"
    [[ "$n" =~ ^[0-9]+$ && $n -ge 1 && $n -le ${#DEVS[@]} ]] || die "no such radio: $n"
    MAC="$(cut -d' ' -f2 <<<"${DEVS[$((n - 1))]}")"

    if ! bluetoothctl info "$MAC" | grep -q 'Paired: yes'; then
        local pin; pin="$(ask "PIN shown on the radio (MeshCore default 123456): ")"; pin="${pin:-123456}"
        say "Pairing"
        # BlueZ forgets an unpaired radio ~30 s after the scan stops, so scan again right before pairing.
        { echo "agent KeyboardOnly"; echo "default-agent"; echo "scan on"; sleep 8; echo "scan off"
          sleep 1; echo "pair $MAC"; sleep 6
          echo "$pin"; sleep 6; echo "quit"; } | timeout 40 bluetoothctl >/dev/null 2>&1 || true
        bluetoothctl info "$MAC" | grep -q 'Paired: yes' || die "pairing failed. Pair by hand: bluetoothctl, then
     agent KeyboardOnly / default-agent / pair $MAC / (type the PIN) / trust $MAC / disconnect $MAC
   and run this installer again."
    fi
    timeout 10 bluetoothctl trust "$MAC" >/dev/null || true
    timeout 10 bluetoothctl disconnect "$MAC" >/dev/null 2>&1 || true
    PORT="ble:$MAC"
}

CURRENT="$(sed -n 's/^Environment=MESHCORE_MAPPER_PORT=//p' "$UNIT" 2>/dev/null || true)"
echo
echo "How is the radio connected?"
echo "   1) Bluetooth"
echo "   2) USB cable"
[[ -n "$CURRENT" ]] && echo "   3) Keep the current one ($CURRENT)"
DEFAULT=1; [[ -n "$CURRENT" ]] && DEFAULT=3
CHOICE="$(ask "Choose [$DEFAULT]: ")"; CHOICE="${CHOICE:-$DEFAULT}"
case "$CHOICE" in
    1) bluetooth_radio ;;
    2) PORT="" ;;  # deploy.sh finds the USB radio itself
    3) [[ -n "$CURRENT" ]] || die "no current radio"; PORT="$CURRENT" ;;
    *) die "choose 1, 2 or 3" ;;
esac

# ---------------------------------------------------------------- install
ARGS=()
[[ -n "${PORT:-}" ]] && ARGS+=(--port "$PORT")
if [[ ! -f /var/lib/meshcore-mapper/mesh.db ]]; then
    echo
    echo "   Where is the radio? The map is downloaded for the area around this spot, the map"
    echo "   opens centered on it, and distances to other nodes are measured from it."
    echo "   Get it from Google Maps: right-click your spot, click the numbers to copy them."
    while :; do
        LL="$(ask "Location as LAT,LON, e.g. 41.6735,-72.9448 (Enter to skip): ")"; LL="${LL// /}"
        [[ -z "$LL" ]] && break
        if [[ "$LL" =~ ^-?[0-9]+(\.[0-9]+)?,-?[0-9]+(\.[0-9]+)?$ ]] \
            && awk -F, '{ exit !($1 >= -90 && $1 <= 90 && $2 >= -180 && $2 <= 180) }' <<<"$LL"; then
            echo "   Latitude ${LL%,*}, longitude ${LL#*,}."
            [[ "$(ask "   Is that right? [Y/n] ")" =~ ^[Nn] ]] && continue
            ARGS+=(--home "$LL"); break
        fi
        echo "   That doesn't look like a location: latitude is -90 to 90, longitude -180 to 180."
    done
    if [[ -n "$LL" ]]; then
        R="$(ask "Download the map for how many miles around it? [250, about 1 GB] ")"; R="${R:-250}"
        [[ "$R" =~ ^[0-9]+$ && $R -ge 10 ]] || { echo "   Using 250."; R=250; }
        ARGS+=(--map-radius "$R")
    fi
fi
say "Building and installing (the first time compiles the program and downloads the map: 10-30 minutes)"
bash "$SRC/deploy/deploy.sh" "${ARGS[@]}"
