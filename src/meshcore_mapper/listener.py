"""Long-running listener: reads the companion radio, decodes, stores, and sends the outbox."""

from __future__ import annotations

import json
import logging
import struct
import time
from typing import Callable, Iterable

from . import protocol as P
from .packets import DecodeError, decode_packet
from .store import Store

log = logging.getLogger("meshcore_mapper")

MAX_DM_ATTEMPTS = 3
COMMAND_TIMEOUT = 15.0  # s without a reply before a command is given up on
MIN_ACK_WAIT = 10.0  # s; the radio's own estimate is often shorter than real round trips
OUTBOX_POLL = 1.0  # s
ERR_TEXT = {
    1: "radio does not support this command",
    2: "recipient is not in the radio's contact list",
    3: "radio's send queue is full",
    4: "radio file error",
    5: "illegal argument",
}


class Handler:
    """Turns companion frames into database rows and drives the radio's request/reply commands.

    The radio answers commands in order, and several replies (OK, ERR) look the same whatever
    the command was. So exactly one command is "busy" at a time; everything else waits its turn:
    set clock -> channel scan -> message download -> outbox sends.
    Transport-agnostic (send is a callable) so it can be unit-tested and replay captures.
    """

    def __init__(self, store: Store, send: Callable[[bytes], None] | None = None,
                 now: Callable[[], float] = time.time, outbox: bool | None = None) -> None:
        self.store = store
        self.send = send or (lambda frame: None)
        self.now = now
        self.outbox_enabled = (send is not None) if outbox is None else outbox
        self.stats = {"packets": 0, "adverts": 0, "messages": 0, "decode_errors": 0, "sent": 0}

        self.busy: str | None = None  # 'time' | 'scan' | 'sync' | 'send'
        self.busy_since = 0.0
        self.want_time: int | None = None
        self.want_scan = 0
        self.want_sync = False
        self.scan_next: int | None = None
        self.scan_max = 0
        self.sending: int | None = None  # outbox id awaiting RESP_SENT / OK / ERR
        self.awaiting_ack: dict[str, tuple[int, float]] = {}  # expected ack hex -> (outbox id, deadline)
        self._last_outbox_poll = 0.0

    # -------------------------------------------------------------- scheduling
    def request_time(self, epoch: int) -> None:
        self.want_time = epoch
        self._next()

    def start_channel_scan(self, max_channels: int) -> None:
        self.want_scan = max_channels
        self._next()

    def start_sync(self) -> None:
        self.want_sync = True
        self._next()

    @property
    def syncing(self) -> bool:  # kept for readability in tests
        return self.busy == "sync"

    def _begin(self, what: str, frame: bytes) -> None:
        self.busy = what
        self.busy_since = self.now()
        self.send(frame)

    def _done(self) -> None:
        self.busy = None
        self.sending = None
        self._next()

    def _next(self) -> None:
        if self.busy:
            return
        if self.want_time is not None:
            t, self.want_time = self.want_time, None
            return self._begin("time", P.set_device_time(t))
        if self.want_scan:
            self.scan_max, self.want_scan = self.want_scan, 0
            self.scan_next = 0
            return self._begin("scan", P.get_channel(0))
        if self.want_sync:
            self.want_sync = False
            return self._begin("sync", P.sync_next_message())
        if self.outbox_enabled:
            row = self.store.next_outbox()
            if row:
                self._send_outbox(row)

    def tick(self) -> None:
        """Call regularly: time-outs, DM retries, and picking up newly queued messages."""
        now = self.now()
        if self.busy and now - self.busy_since > COMMAND_TIMEOUT:
            log.warning("radio did not answer %s within %.0fs; moving on", self.busy, COMMAND_TIMEOUT)
            if self.busy == "send" and self.sending:
                self.store.outbox_update(self.sending, status="failed", done_at=now, error="radio did not answer")
            self.scan_next = None
            self._done()
        for ack, (oid, deadline) in list(self.awaiting_ack.items()):
            if now > deadline:
                del self.awaiting_ack[ack]
                row = self.store.db.execute("SELECT attempts FROM outbox WHERE id = ?", (oid,)).fetchone()
                if row and row["attempts"] < MAX_DM_ATTEMPTS:
                    log.info("no delivery confirmation for message %d; retrying", oid)
                    self.store.outbox_update(oid, status="queued")
                else:
                    self.store.outbox_update(oid, status="failed", done_at=now,
                                             error=f"no delivery confirmation after {MAX_DM_ATTEMPTS} tries")
        if self.outbox_enabled and not self.busy and now - self._last_outbox_poll >= OUTBOX_POLL:
            self._last_outbox_poll = now
            self._next()

    # -------------------------------------------------------------- sending
    def _send_outbox(self, row) -> None:
        ts = int(self.now())
        try:
            if row["kind"] == "dm":
                frame = P.send_dm(bytes.fromhex(row["dest"][:12]), row["text"], ts, attempt=row["attempts"])
            else:
                frame = P.send_channel(row["channel_idx"], row["text"], ts)
        except (ValueError, TypeError) as e:
            self.store.outbox_update(row["id"], status="failed", done_at=ts, error=f"bad message: {e}")
            return self._next()
        self.sending = row["id"]
        self.store.outbox_update(row["id"], status="sending", attempts=row["attempts"] + 1)
        where = f"dm {row['dest']}" if row["kind"] == "dm" else f"ch{row['channel_idx']}"
        log.info("sending message %d (%s, try %d): %s", row["id"], where, row["attempts"] + 1, row["text"])
        self._begin("send", frame)

    # -------------------------------------------------------------- frames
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
            if self.busy == "sync":
                self.busy_since = self.now()
                self.send(P.sync_next_message())
        elif code == P.RESP_NO_MORE_MESSAGES:
            if self.busy == "sync":
                self._done()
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
        elif code == P.RESP_DEVICE_INFO:
            info = P.parse_device_info(f)
            self.store.set_meta("max_channels", str(info.max_channels))
            if info.max_channels:
                self.start_channel_scan(info.max_channels)
        elif code == P.RESP_CURR_TIME:
            radio = struct.unpack_from("<I", f, 1)[0]
            log.info("radio clock is %+.0f s from this machine", radio - self.now())
        elif code == P.RESP_CHANNEL_INFO and self.busy == "scan":
            ch = P.parse_channel_info(f)
            self.store.set_channel(ch.idx, ch.name, ch.hash, ch.configured)
            if ch.idx + 1 < self.scan_max:
                self.scan_next = ch.idx + 1
                self.busy_since = self.now()
                self.send(P.get_channel(self.scan_next))
            else:
                self._scan_done()
        elif code == P.RESP_SENT and self.busy == "send":
            ack = f[2:6].hex()
            timeout_ms = struct.unpack_from("<I", f, 6)[0]
            now = self.now()
            self.store.outbox_update(self.sending, status="sent", sent_at=now, expected_ack=ack,
                                     route="flood" if f[1] else "direct")
            self.awaiting_ack[ack] = (self.sending, now + max(MIN_ACK_WAIT, 2 * timeout_ms / 1000))
            self.stats["sent"] += 1
            self._done()
        elif code == P.PUSH_SEND_CONFIRMED:
            ack = f[1:5].hex()
            if ack in self.awaiting_ack:
                oid, _ = self.awaiting_ack.pop(ack)
                rtt = struct.unpack_from("<I", f, 5)[0]
                self.store.outbox_update(oid, status="delivered", done_at=self.now(), rtt_ms=rtt)
                log.info("message %d delivered (%d ms)", oid, rtt)
        elif code == P.RESP_OK:
            if self.busy == "send" and self.sending:  # channel message accepted
                self.store.outbox_update(self.sending, status="sent", sent_at=self.now(), done_at=self.now())
                self.stats["sent"] += 1
                self._done()
            elif self.busy == "time":
                log.info("radio clock set")
                self._done()
        elif code == P.RESP_ERR:
            err = ERR_TEXT.get(f[1] if len(f) > 1 else 0, f"radio error {f[1] if len(f) > 1 else '?'}")
            if self.busy == "send" and self.sending:
                self.store.outbox_update(self.sending, status="failed", done_at=self.now(), error=err)
                log.warning("message %d failed: %s", self.sending, err)
                self._done()
            elif self.busy == "scan":
                self._scan_done()  # e.g. firmware with fewer slots than reported
            elif self.busy == "time":
                log.info("radio refused clock set: %s", err)
                self._done()
            elif self.busy == "sync":
                self._done()

    def _scan_done(self) -> None:
        self.scan_next = None
        rows = self.store.db.execute("SELECT idx, name, hash FROM channels ORDER BY idx").fetchall()
        log.info("channels: %s", ", ".join(f"{r['idx']}:{r['name']} (id {r['hash']})" for r in rows) or "none")
        self._done()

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
    n = store.outbox_recover()
    if n:
        log.warning("%d message(s) were mid-send when the logger stopped; marked failed", n)
    while True:
        link = None
        try:
            log.info("opening %s", port)
            link = P.SerialLink(port, baud)
            handler = Handler(store, send=link.send)
            link.send(P.app_start())
            link.send(P.get_device_time())  # logs how far off the radio clock was
            link.send(P.device_query())  # reply starts the channel-list scan
            now = int(time.time())
            if now > 1_700_000_000:  # only if this machine's own clock looks sane
                handler.request_time(now)
            handler.start_sync()  # drain anything queued while we were away
            last_stats = time.time()
            while True:
                for f in link.poll():
                    handler.handle(f)
                handler.tick()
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
