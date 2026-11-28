#!/usr/bin/env bash
# Create a meshcore-mapper VM on a Proxmox VE host. Run on the host, as root:
#
#   bash -c "$(curl -fsSL https://raw.githubusercontent.com/tacoresearch/meshcore-mapper/main/proxmox.sh)"
#
# Makes a Debian 13 VM (a VM, not an LXC container: containers cannot use Bluetooth), passes
# the USB Bluetooth dongle and/or USB radio you pick through to it, and starts it. Then log in
# on the VM's console and run install.sh, as printed at the end.
set -euo pipefail

IMG_URL="https://cloud.debian.org/images/cloud/trixie/latest/debian-13-generic-amd64.qcow2"
# MESHCORE_MAPPER_BRANCH=Dev bash -c "$(curl .../Dev/proxmox.sh)" prints the matching Dev install line.
BRANCH="${MESHCORE_MAPPER_BRANCH:-main}"
INSTALL="curl -fsSL https://raw.githubusercontent.com/tacoresearch/meshcore-mapper/$BRANCH/install.sh | sudo bash"
[[ "$BRANCH" == main ]] || INSTALL="curl -fsSL https://raw.githubusercontent.com/tacoresearch/meshcore-mapper/$BRANCH/install.sh | sudo MESHCORE_MAPPER_BRANCH=$BRANCH bash"

say() { printf '\033[1;33m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m!!\033[0m %s\n' "$*" >&2; exit 1; }
ask() { local a; read -e -r -p "$1" a </dev/tty || a=""; printf '%s' "$a"; }

[[ $EUID -eq 0 ]] || die "run as root on the Proxmox host"
command -v qm >/dev/null || die "qm not found: run this on a Proxmox VE host"

# ---------------------------------------------------------------- questions
DEF_ID="$(pvesh get /cluster/nextid)"
ID="$(ask "VM ID [$DEF_ID]: ")"; ID="${ID:-$DEF_ID}"
[[ "$ID" =~ ^[0-9]+$ && $ID -ge 100 ]] || die "VM ID must be a number, 100 or more"
qm status "$ID" &>/dev/null && die "VM ID $ID is already in use"
pct status "$ID" &>/dev/null && die "ID $ID is already used by a container"
STORAGES="$(pvesm status -content images | awk 'NR>1 && $3=="active" {print $1}')"
[[ -n "$STORAGES" ]] || die "no active storage for VM disks"
DEF_ST="$(head -1 <<<"$STORAGES")"
STORAGE="$(ask "Storage for the VM disk ($(tr '\n' ' ' <<<"$STORAGES")) [$DEF_ST]: ")"; STORAGE="${STORAGE:-$DEF_ST}"
grep -qx "$STORAGE" <<<"$STORAGES" || die "no such storage: $STORAGE"
BRIDGE="$(ask "Network bridge [vmbr0]: ")"; BRIDGE="${BRIDGE:-vmbr0}"
[[ -d "/sys/class/net/$BRIDGE" ]] || die "no such bridge: $BRIDGE"

echo
echo "USB devices on this host (pick your Bluetooth dongle, or a radio on a USB cable):"
mapfile -t USB < <(lsusb | grep -v 'root hub' | grep -vi ' hub$')
for i in "${!USB[@]}"; do
    line="${USB[$i]#*ID }"
    tag=""; grep -qi bluetooth <<<"$line" && tag="   <- Bluetooth"
    printf '   %d) %s%s\n' "$((i + 1))" "$line" "$tag"
done
PICK="$(ask "Numbers to pass through, separated by spaces (Enter for none): ")"
USB_ARGS=()
n=0
for p in $PICK; do
    [[ "$p" =~ ^[0-9]+$ && $p -ge 1 && $p -le ${#USB[@]} ]] || die "no such device: $p"
    USB_ARGS+=("--usb$n" "host=$(awk '{print $6}' <<<"${USB[$((p - 1))]}")")
    n=$((n + 1))
done

while :; do
    read -r -s -p "Password for the VM's login user 'debian': " PW </dev/tty; echo
    read -r -s -p "Again: " PW2 </dev/tty; echo
    [[ -n "$PW" && "$PW" == "$PW2" ]] && break
    echo "   empty or not the same, try again"
done

# ---------------------------------------------------------------- create
say "Downloading Debian 13"
IMG="/var/lib/vz/template/cache/debian-13-generic-amd64.qcow2"
mkdir -p "$(dirname "$IMG")"
curl -fsSL -o "$IMG.part" "$IMG_URL" && mv "$IMG.part" "$IMG"

say "Creating VM $ID (meshcore-mapper)"
qm create "$ID" --name meshcore-mapper --memory 2048 --cores 2 --cpu host --ostype l26 \
    --net0 "virtio,bridge=$BRIDGE" --scsihw virtio-scsi-pci --serial0 socket --vga serial0 --onboot 1
qm set "$ID" --scsi0 "$STORAGE:0,import-from=$IMG,discard=on" >/dev/null
qm resize "$ID" scsi0 24G >/dev/null
qm set "$ID" --ide2 "$STORAGE:cloudinit" --boot order=scsi0 \
    --ciuser debian --cipassword "$PW" --ipconfig0 ip=dhcp >/dev/null
[[ ${#USB_ARGS[@]} -gt 0 ]] && qm set "$ID" "${USB_ARGS[@]}" >/dev/null
qm start "$ID"

echo
say "VM $ID is starting. Next:"
echo "   1. In Proxmox, open VM $ID > Console and log in as 'debian' (give it a minute to boot)."
echo "   2. Paste:  $INSTALL"
