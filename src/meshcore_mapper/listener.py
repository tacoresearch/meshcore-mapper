"""Long-running listener: reads the companion radio, decodes, stores."""

from __future__ import annotations

import json
import logging
import time
from typing import Iterable

from . import protocol as P
from .packets import DecodeError, decode_packet
from .store import Store

log = logging.getLogger("meshcore_mapper")


class Handler:
    """Turns companion frames into database rows. Transport-agnostic so it can replay captures."""

    def __init__(self, store: Store, send=None) -> None:
        self.store = store
        self.send = send or (lambda frame: None)
        self.syncing = False
        self.stats = {"packets": 0, "adverts": 0, "messages": 0, "decode_errors": 0}

    def start_sync(self) -> None:
        if not self.syncing:
            self.syncing = True
            self.send(P.sync_next_message())

    def handle(self, f: bytes, at: float | None = None) -> None:
        if not f:
            return
        code = f[0]
        if code == P.PUSH_RX_LOG:
            self._rx_log(P.parse_rx_log(f), at)
        elif code == P.PUSH_MSG_WAITING:
            self.start_sync()
        elif code in (P.RESP_CONTACT_MSG, P.RESP_CONTACT_MSG_V3, P.RESP_CHANNEL_MSG, P.RESP_CHANNEL_MSG_V3):
            msg = P.parse_message(f)
            self.store.record_message(msg, at)
            self.stats["messages"] += 1
            where = f"ch{msg.channel_idx}" if msg.kind == "channel" else f"dm from {msg.sender_prefix.hex()}"
            log.info("message (%s): %s", where, msg.text)
            if self.syncing:
                self.send(P.sync_next_message())
        elif code == P.RESP_NO_MORE_MESSAGES:
            self.syncing = False
        elif code == P.RESP_SELF_INFO:
            info = P.parse_self_info(f)
            self.store.set_meta("self_pubkey", info.pubkey.hex())
            self.store.set_meta("self_name", info.name)
            self.store.set_meta(
                "radio", f"{info.freq_mhz:.3f} MHz BW{info.bw_khz:g} SF{info.sf} CR{info.cr} {info.tx_power} dBm"
            )
            log.info(
                "connected to %s (%s) radio %.3f MHz BW%g SF%d CR%d",
                info.name, info.pubkey.hex()[:12], info.freq_mhz, info.bw_khz, info.sf, info.cr,
            )
        elif code == P.RESP_ERR and self.syncing:
            self.syncing = False

    def _rx_log(self, rx: P.RxLog, at: float | None) -> None:
        self.stats["packets"] += 1
        try:
            pkt = decode_packet(rx.raw)
            err = None
        except DecodeError as e:
            pkt, err = None, str(e)
            self.stats["decode_errors"] += 1
        self.store.record_packet(rx, pkt, err, at)
        if pkt and pkt.advert:
            self.stats["adverts"] += 1
            a = pkt.advert
            log.info(
                "advert %-24s %-8s %d hops via [%s] snr=%.1f%s",
                a.name or a.pubkey_hex[:12],
                a.node_type,
                pkt.hops,
                pkt.path_hex or "direct",
                rx.snr,
                f" at {a.lat:.4f},{a.lon:.4f}" if a.lat is not None else "",
            )


def run(port: str, store: Store, baud: int = 115200, retry_seconds: float = 5.0) -> None:
    """Listen forever, reconnecting on errors."""
    while True:
        link = None
        try:
            log.info("opening %s", port)
            link = P.SerialLink(port, baud)
            handler = Handler(store, send=link.send)
            link.send(P.app_start())
            handler.start_sync()  # drain anything queued while we were away
            last_stats = time.time()
            while True:
                for f in link.poll():
                    handler.handle(f)
                if time.time() - last_stats > 600:
                    log.info("stats: %s", handler.stats)
                    last_stats = time.time()
        except KeyboardInterrupt:
            raise
        except Exception as e:  # serial unplugged, permission error, etc.
            log.warning("link error: %s; retrying in %.0fs", e, retry_seconds)
        finally:
            if link:
                try:
                    link.close()
                except Exception:
                    pass
        time.sleep(retry_seconds)


def replay(lines: Iterable[str], store: Store) -> dict:
    """Feed a capture file (JSON lines with 't' and 'hex') through the handler."""
    handler = Handler(store)
    for line in lines:
        line = line.strip()
        if not line:
            continue
        rec = json.loads(line)
        handler.handle(bytes.fromhex(rec["hex"]), rec.get("t"))
    return handler.stats
