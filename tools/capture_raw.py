"""Record every frame a MeshCore companion node sends over serial, as JSON lines.

Debugging aid: the output can be replayed through the decoder
(`meshcore-mapper replay FILE`) without a radio attached.

    python tools/capture_raw.py COM3 data/capture.jsonl --minutes 10
"""

import argparse
import json
import sys
import time

import serial


def frame(payload: bytes) -> bytes:
    return b"<" + len(payload).to_bytes(2, "little") + payload


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("port")
    ap.add_argument("out")
    ap.add_argument("--baud", type=int, default=115200)
    ap.add_argument("--minutes", type=float, default=10)
    args = ap.parse_args()

    ser = serial.Serial(args.port, args.baud, timeout=0.2)
    ser.dtr = True
    ser.rts = True
    time.sleep(0.3)
    ser.reset_input_buffer()
    # APP_START: app version 3, 6 reserved bytes, app name
    ser.write(frame(bytes([0x01, 0x03]) + bytes(6) + b"mapper-capture"))

    buf = bytearray()
    end = time.time() + args.minutes * 60
    count = 0
    with open(args.out, "a", encoding="utf-8") as out:
        while time.time() < end:
            buf += ser.read(512)
            while len(buf) >= 3:
                if buf[0] != 0x3E:  # '>'
                    del buf[0]
                    continue
                n = int.from_bytes(buf[1:3], "little")
                if len(buf) < 3 + n:
                    break
                body = bytes(buf[3 : 3 + n])
                del buf[: 3 + n]
                out.write(json.dumps({"t": time.time(), "hex": body.hex()}) + "\n")
                out.flush()
                count += 1
    ser.close()
    print(f"captured {count} frames", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
