# Bluetooth: connecting a radio without USB

Why: the phone-paired node (ZP69) hears the wider mesh, while the USB node indoors does not.
Connecting the logger to a radio over Bluetooth (BLE) lets it use the better-placed radio.

## What we found (2026-11-26/27, see the daily logs)

- **Containers cannot use Bluetooth.** A Proxmox LXC container shares the host's kernel. The
  kernel allows Bluetooth sockets only in the host's own network namespace, and the container has
  its own. Tested in the logger's container: opening any Bluetooth socket fails with
  `[Errno 97] Address family not supported by protocol`, before an adapter is even involved. This
  is the same for every adapter; passing a USB dongle into the container does not help.
- **A VM can.** A VM runs its own kernel, so a USB Bluetooth adapter passed through to it is fully
  usable there. Tested: VM 101 `meshcore-ble` with a USB dongle.
- **The host's built-in Bluetooth (Intel AX201) hears nothing**, on the host as well as in a VM: 0
  devices in a 20 s scan while accepting every command. `[SPECULATION]` no antennas on the card.
  A USB dongle (Broadcom BCM20702A0, `0a5c:21e8`, Bluetooth 4.0) works.
- **Debian cloud images need two changes for Bluetooth:** the standard kernel
  (`linux-image-amd64`; the `-cloud` kernel has no Bluetooth drivers) and, for Intel adapters, the
  `non-free-firmware` section (`firmware-iwlwifi`).
- **MeshCore over BLE:** Nordic UART Service (`6e400001-...`), write to `6e400002-...`,
  notifications from `6e400003-...`. Same companion-protocol frames as USB, but **without** the
  `<`/`>` + length header: one frame per write and per notification. Pairing uses a passkey; after
  bonding and trusting, reconnects need no passkey. A connected radio stops advertising, and it
  accepts one connection at a time.

## Option A: Bluetooth bridge VM + logger container

```
radio ~BLE~ VM 101 (bridge program) --TCP, USB-style framing--> CT 100 (logger, web, map)
```

- The container stays as it is; the VM only holds the Bluetooth link and relays frames.
- New parts: a bridge program (BLE <-> TCP, reconnects), a TCP transport in the logger, and a
  second machine to run and update.
- Two machines, two operating systems to patch, a network hop in the middle.

## Option B: everything in one VM (chosen)

```
radios (USB and/or BLE) --> VM 101 (logger, web, map, Caddy, backups)
```

- One machine. The logger talks to the Bluetooth radio directly (btleplug on BlueZ) and, if wanted, to a USB
  radio passed through to the same VM. No bridge program, no network hop.
- Uses the existing tools to move: `deploy.sh` on the VM, `mesh-backup` on the container,
  `deploy.sh --restore` on the VM. The container is retired afterwards.
- Costs: a VM instead of a container (about 0.5 GB RAM instead of 0.25 GB), and the map's address
  changes to the VM's.

Decision (2026-11-27): **Option B**, chosen by the user for simplicity, after documenting both.

## Built (2026-11-27)

- **VM 1500 `meshcore-mapper`**, cloned from the first test VM (101, then removed) so the kernel,
  firmware and pairing work carried over. Option **B1**: ZP69 over Bluetooth is the only radio;
  fresh database. CT 100 keeps running with ZingerC3 for testing.
- The logger connects with `--port ble:<address>` (`server/src/ble.rs`, btleplug on BlueZ; the
  Python version used bleak. Same interface as the USB link, so the rest of the logger is
  unchanged). A lost link raises an error and the logger reconnects after 5 s, as with an
  unplugged USB radio.
- `deploy.sh` with a `ble:` port: installs `bluez`, adds the service user to the
  `bluetooth` group, orders the service after `bluetooth.service`, refuses to run in a
  container, and checks "radio paired over Bluetooth" and "logger connected to radio".

### Setting up a new Bluetooth VM from scratch

1. Debian 13 generic cloud image -> VM with cloud-init (user + SSH key, DHCP), pass the USB
   Bluetooth adapter through (`qm set <id> --usb0 host=<vendor:product>`).
2. In the VM: install `linux-image-amd64` and boot it (set `GRUB_DEFAULT` to its menu entry; the
   cloud kernel has no Bluetooth). Intel adapters also need `firmware-iwlwifi` from
   `non-free-firmware`; the Broadcom dongle works without extra firmware.
3. Pair once: `bluetoothctl` -> `agent KeyboardOnly`, `default-agent`, `pair <address>`, enter the
   radio's PIN, `trust <address>`. Then `disconnect <address>` (a connected radio stops
   advertising, and the logger must be able to find it).
4. `deploy/deploy.sh --port ble:<address> ...`

## Which radios in Option B

- **B1: the Bluetooth radio only.** One radio, no changes to how the logger stores data. The USB
  radio stops being logged (it becomes free for other use).
- **B2: both radios.** More coverage when both hear different things, but the database, the
  Chat view and sending must learn which radio heard or sends what (channel slots and direct
  messages differ per radio). A larger change, best done after B1 works.

## Pairing the easy way

`install.sh` does the pairing: it scans for `MeshCore-*` radios, you pick one and type its PIN,
and it pairs, trusts and disconnects it (a connected radio stops advertising), then installs
with `--port ble:<address>`. If its automatic pairing fails it prints the manual
`bluetoothctl` steps above.
