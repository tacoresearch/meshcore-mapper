"""Record every frame tools/demo_db.py feeds the handler, as a replayable capture (JSON lines)."""
import json, sys, struct
sys.path.insert(0, "src"); sys.path.insert(0, "tools")
from meshcore_mapper import listener, protocol as P
import demo_db

frames = []
orig = listener.Handler.handle
def rec(self, f, at=None):
    frames.append({"t": at, "hex": f.hex()})
    return orig(self, f, at)
listener.Handler.handle = rec
orig_scan = listener.Handler.start_channel_scan
def scan(self, n):
    frames.append({"t": None, "hex": bytes([P.RESP_DEVICE_INFO, 9, 175, n]).hex()})
    return orig_scan(self, n)
listener.Handler.start_channel_scan = scan

demo_db.main(sys.argv[2])
# self info first (name, radio settings), like a real connect
si = bytes([P.RESP_SELF_INFO, 0, 22, 0]) + bytes.fromhex("ab" * 32) + struct.pack("<ii", 41679614, -72940745) \
    + bytes(4) + struct.pack("<II", 910525, 62500) + bytes([7, 5]) + b"DEMO listener\0"
out = [{"t": None, "hex": si.hex()}] + frames
# a few extra frame kinds: decode error, transport route, v1 messages, signed DM, telemetry push (ignored)
extra = ["8800b0" + "11", "88f0a0" + "00" + "34120000" + "00" + "aabb",
         "08" + "00" + "02" + "00" + "39300000" + "DEMO x: v1 channel msg".encode().hex(),
         "07" + "112233445566" + "01" + "02" + "39300000" + "00000000" + "signed dm".encode().hex(),
         "8b00" + "112233445566" + "0174019a"]
out += [{"t": 1764150000.5 + i, "hex": h} for i, h in enumerate(extra)]
with open(sys.argv[1], "w") as fh:
    for r in out:
        fh.write(json.dumps(r) + "\n")
print(len(out), "frames")
