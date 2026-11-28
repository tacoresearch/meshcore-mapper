# meshcore-mapper

An alternative to the MeshCore app. It runs as a small web server and you use it in your
browser, still through your own companion radio over Bluetooth or USB. Because it runs on a
computer, it isn't stuck at the radio's 350-node limit: it keeps every node it hears.

![meshcore-mapper in the browser](documentation/artifacts/Screenshot.png)

Install it one of two ways, then pair your radio.

## 1. Install (pick one)

**Proxmox:** in the host's Shell, paste:

```bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/tacoresearch/meshcore-mapper/main/proxmox.sh)"
```

It makes a VM and passes your Bluetooth dongle (or USB radio) through. Then open the VM's
Console, log in as `debian`, and do the next step.

**Debian PC or VM:** paste:

```bash
curl -fsSL https://raw.githubusercontent.com/tacoresearch/meshcore-mapper/main/install.sh | sudo bash
```

The first install builds the program on your machine and downloads the map: about 10 minutes.

## 2. Pair your radio

The installer asks **Bluetooth or USB**. For Bluetooth it scans, you pick your radio and type
its PIN (default `123456`). Close the MeshCore phone app first: the radio talks to one device
at a time.

## 3. Open it

Go to the address it prints, e.g. `http://192.168.1.50/`. Log in with `meshcore-mapper` and
pick a new password.

To update or change radios, run the install line again.

---

More: [how it works](documentation/how-it-works.md), [Bluetooth notes](documentation/bluetooth.md),
[deployment](documentation/deployment.md).
