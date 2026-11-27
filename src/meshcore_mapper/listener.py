"""Long-running listener: reads the companion radio, decodes, stores, and sends the outbox."""

from __future__ import annotations

import json
import logging
import random
import struct
import time
from typing import Callable, Iterable

from . import protocol as P
from .packets import DecodeError, decode_packet
from .store import Store

log = logging.getLogger("meshcore_mapper")

MAX_DM_ATTEMPTS = 3
COMMAND_TIMEOUT = 15.0  # s without a reply before a command is given up on
MIN_ACK_WAIT = 10.0
ROUTE_MIN_WAIT = 20.0
LATE_ANSWER_WINDOW = 120.0  # s after a time-out during which a late answer is still recorded  # s to wait for a trace/discovery result (radio's estimate x2, at least this)  # s; the radio's own estimate is often shorter than real round trips
OUTBOX_POLL = 1.0  # s
# Own sensors (battery, temperature, ...): read over the existing link, no radio airtime.
TELEMETRY_INTERVAL = 600.0  # s
TELEMETRY_FIRST_DELAY = 60.0  # s after the listener starts
# Jobs whose answer arrives later as a push. The firmware tracks one pending request of some
# kinds at a time, so only one of these is in flight at once.
AWAITED_KINDS = ("trace", "discover", "telemetry_remote")
WATCH_CHECK = 60.0  # s between checks for logged nodes that are due a request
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
        self.advert_job: int | None = None
        self.want_telemetry = False
        self.next_telemetry = self.now() + TELEMETRY_FIRST_DELAY  # first reading after start-up work
        self.telemetry_job: int | None = None  # "Read now" from the page
        self.telemetry_at: float | None = None  # when the current reading started
        self._last_watch_check = 0.0
        self.want_time: int | None = None
        self.want_scan = 0
        self.want_sync = False
        self.scan_next: int | None = None
        self.scan_max = 0
        self.sending: int | None = None  # outbox id awaiting RESP_SENT / OK / ERR
        self.awaiting_ack: dict[str, tuple[int, float]] = {}  # expected ack hex -> (outbox id, deadline)
        self._last_outbox_poll = 0.0
        self.job: dict | None = None  # radio job in progress (contact import)
        self.job_sending: int | None = None  # trace/discover job waiting for RESP_SENT
        # Sent traces/discoveries waiting for their result push:
        #   ("trace", tag) or ("discover", key-prefix hex) -> (job id, deadline, extra)
        self.awaiting_result: dict[tuple, tuple[int, float, dict]] = {}
        # Timed-out route jobs still accept a late answer for a while: key -> (job id, sent at, until)
        self.late_ok: dict[tuple, tuple[int, float, float]] = {}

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
        if self.want_telemetry:
            self.want_telemetry = False
            self.telemetry_at = self.now()
            return self._begin("telemetry", P.request_self_telemetry())
        if self.outbox_enabled:  # i.e. a real radio is attached (not replay/tests)
            job = self.store.next_job()
            if job and not (job["kind"] in AWAITED_KINDS and self.awaiting_result):
                return self._start_job(job)
            row = self.store.next_outbox()
            if row:
                self._send_outbox(row)

    # -------------------------------------------------------------- radio jobs
    def _start_job(self, job) -> None:
        if job["kind"] in AWAITED_KINDS:
            return self._start_route_job(job)
        if job["kind"] == "telemetry":
            self.telemetry_job = job["id"]
            self.store.job_update(job["id"], status="running", started_at=self.now())
            self.next_telemetry = self.now() + TELEMETRY_INTERVAL
            self.telemetry_at = self.now()
            return self._begin("telemetry", P.request_self_telemetry())
        if job["kind"] == "advert":
            flood = bool(json.loads(job["args"] or "{}").get("flood"))
            self.advert_job = job["id"]
            self.store.job_update(job["id"], status="running", started_at=self.now())
            log.info("sending %s advert (job %d)", "flood" if flood else "zero-hop", job["id"])
            return self._begin("advert", P.send_self_advert(flood))
        if job["kind"] != "import_contacts":
            self.store.job_update(job["id"], status="failed", done_at=self.now(), error=f"unknown job {job['kind']}")
            return self._next()
        self.job = {"id": job["id"], "expected": None, "contacts": 0, "new": 0, "updated": 0,
                    "unchanged": 0, "with_location": 0, "errors": 0}
        self.store.job_update(job["id"], status="running", started_at=self.now())
        log.info("importing contacts from the radio (job %d)", job["id"])
        self._begin("contacts", P.get_contacts())

    def _start_route_job(self, job) -> None:
        args = json.loads(job["args"] or "{}")
        try:
            if job["kind"] == "trace":
                tag = random.getrandbits(32) or 1
                path = [bytes.fromhex(h) for h in args["path"]]
                frame = P.send_trace(tag, path)
                args["tag"] = tag
            elif job["kind"] == "telemetry_remote":
                frame = P.request_telemetry(bytes.fromhex(job["target"]))
            else:
                frame = P.send_path_discovery(bytes.fromhex(job["target"]))
        except (ValueError, KeyError, TypeError) as e:
            self.store.job_update(job["id"], status="failed", done_at=self.now(), error=f"bad request: {e}")
            return self._next()
        self.store.job_update(job["id"], status="running", started_at=self.now(), args=json.dumps(args))
        self.job_sending = job["id"]
        self._job_args = args
        log.info("%s for %s (job %d)", job["kind"], job["target"][:12], job["id"])
        self._begin("route", frame)

    def _late_result(self, key: tuple, result: dict) -> bool:
        """An answer for a route job that already timed out: record it anyway, marked late."""
        entry = self.late_ok.pop(key, None)
        if not entry or self.now() > entry[2]:
            return False
        jid, sent_at, _ = entry
        result["late_s"] = round(self.now() - sent_at, 1)
        self.store.job_update(jid, status="done", done_at=self.now(), error=None, result=json.dumps(result))
        log.info("route job %d: late answer after %.1fs: %s", jid, result["late_s"], result)
        return True

    def _route_sent(self, f: bytes) -> None:
        """RESP_SENT for a trace/discovery: now wait for the result push."""
        jid, args = self.job_sending, self._job_args
        self.job_sending = None
        timeout_ms = struct.unpack_from("<I", f, 6)[0]
        job = self.store.db.execute("SELECT kind, target FROM radio_jobs WHERE id = ?", (jid,)).fetchone()
        wait = max(ROUTE_MIN_WAIT, 2 * timeout_ms / 1000)
        key = (("trace", args["tag"]) if job["kind"] == "trace"
               else ("telem", job["target"][:12]) if job["kind"] == "telemetry_remote"
               else ("discover", job["target"][:12]))
        self.awaiting_result[key] = (jid, self.now() + wait, args)
        args["sent_at"] = self.now()
        self.store.job_update(jid, result=json.dumps({"stage": "sent", "flood": bool(f[1]), "wait_s": round(wait)}))

    def _route_result(self, key: tuple, result: dict, error: str | None = None) -> None:
        jid, _, _ = self.awaiting_result.pop(key)
        if error:
            self.store.job_update(jid, status="failed", done_at=self.now(), error=error)
        else:
            self.store.job_update(jid, status="done", done_at=self.now(), result=json.dumps(result))
        log.info("route job %d: %s", jid, error or result)

    def _finish_job(self, error: str | None = None) -> None:
        j = self.job
        self.job = None
        if j is None:
            return
        result = {k: v for k, v in j.items() if k != "id"}
        if error:
            self.store.job_update(j["id"], status="failed", done_at=self.now(), error=error, result=json.dumps(result))
            log.warning("contact import failed: %s (%s)", error, result)
        else:
            self.store.job_update(j["id"], status="done", done_at=self.now(), result=json.dumps(result))
            log.info("contact import done: %s", result)

    def tick(self) -> None:
        """Call regularly: time-outs, DM retries, and picking up newly queued messages."""
        now = self.now()
        if self.busy and now - self.busy_since > COMMAND_TIMEOUT:
            log.warning("radio did not answer %s within %.0fs; moving on", self.busy, COMMAND_TIMEOUT)
            if self.busy == "send" and self.sending:
                self.store.outbox_update(self.sending, status="failed", done_at=now, error="radio did not answer")
            if self.busy == "contacts":
                self._finish_job("radio stopped answering during the contact list")
            if self.busy == "route" and self.job_sending:
                self.store.job_update(self.job_sending, status="failed", done_at=now, error="radio did not answer")
                self.job_sending = None
            if self.busy == "advert" and self.advert_job:
                self.store.job_update(self.advert_job, status="failed", done_at=now, error="radio did not answer")
                self.advert_job = None
            if self.busy in ("telemetry", "battery") and self.telemetry_job:
                self.store.job_update(self.telemetry_job, status="failed" if self.busy == "telemetry" else "done",
                                      done_at=now, error="radio did not answer" if self.busy == "telemetry" else None)
                self.telemetry_job = None
            self.scan_next = None
            self._done()
        for key, (jid, deadline, args) in list(self.awaiting_result.items()):
            if now > deadline:
                self.late_ok[key] = (jid, args.get("sent_at", now), now + LATE_ANSWER_WINDOW)
                why = ("no answer: a repeater on the route did not relay it, or is out of range"
                       if key[0] == "trace"
                       else "no answer. Companions answer only if their owner allows telemetry requests; repeaters "
                            "and room servers only after a login. It may also be out of range or offline."
                       if key[0] == "telem"
                       else "no answer from the node (it may be out of range or offline)")
                self._route_result(key, {}, error=why)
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
        if self.outbox_enabled and now - self._last_watch_check >= WATCH_CHECK:
            self._last_watch_check = now
            self._queue_watched(now)
        if self.outbox_enabled and now >= self.next_telemetry:
            self.next_telemetry = now + TELEMETRY_INTERVAL
            self.want_telemetry = True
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
        elif code == P.PUSH_TELEMETRY_RESPONSE:
            t = P.parse_telemetry(f)
            prefix = t.prefix.hex()
            rows = [(r.channel, r.metric, r.unit, r.value) for r in t.readings]
            log.info("telemetry from %s: %s", prefix,
                     ", ".join(f"ch{r.channel} {r.metric} {r.value:g}{r.unit}" for r in t.readings) or "nothing")
            self_key = (self.store.get_meta("self_pubkey") or "")[:12]
            if prefix != self_key or self.busy != "telemetry":
                return self._remote_telemetry(prefix, rows)
            n = self.store.record_telemetry(prefix, rows, self.telemetry_at or at or self.now())
            if self.busy == "telemetry":
                self.stats.setdefault("telemetry", 0)
                self.stats["telemetry"] += n
                self._begin("battery", P.get_battery())  # storage use, same moment
        elif code == P.RESP_BATTERY and self.busy == "battery":
            b = P.parse_battery(f)
            self_key = (self.store.get_meta("self_pubkey") or "")[:12]
            if b.storage_total_kb and self_key:
                self.store.record_telemetry(self_key, [
                    (0, "storage_used", "%", round(100 * b.storage_used_kb / b.storage_total_kb, 1))],
                    self.telemetry_at or self.now())
            self._telemetry_done()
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
        elif code == P.RESP_CONTACTS_START and self.busy == "contacts":
            self.job["expected"] = struct.unpack_from("<I", f, 1)[0]
            self.busy_since = self.now()
        elif code == P.RESP_CONTACT and self.busy == "contacts":
            self.busy_since = self.now()  # a long list is fine as long as frames keep coming
            try:
                c = P.parse_contact(f)
            except ValueError as e:
                self.job["errors"] += 1
                log.warning("bad contact frame: %s", e)
            else:
                outcome = self.store.import_contact(c, self.now())
                self.job["contacts"] += 1
                self.job[outcome] += 1
                if c.lat is not None:
                    self.job["with_location"] += 1
        elif code == P.RESP_END_OF_CONTACTS and self.busy == "contacts":
            self._finish_job()
            self._done()
        elif code == P.RESP_CHANNEL_INFO and self.busy == "scan":
            ch = P.parse_channel_info(f)
            self.store.set_channel(ch.idx, ch.name, ch.hash, ch.configured)
            if ch.idx + 1 < self.scan_max:
                self.scan_next = ch.idx + 1
                self.busy_since = self.now()
                self.send(P.get_channel(self.scan_next))
            else:
                self._scan_done()
        elif code == P.RESP_SENT and self.busy == "route":
            self._route_sent(f)
            self._done()
        elif code == P.PUSH_TRACE_DATA:
            t = P.parse_trace_data(f)
            res = {"path": [h.hex() for h in t.path], "snrs": t.snrs, "final_snr": t.final_snr}
            if ("trace", t.tag) in self.awaiting_result:
                self._route_result(("trace", t.tag), res)
            else:
                self._late_result(("trace", t.tag), res)
        elif code == P.PUSH_PATH_DISCOVERY_RESPONSE:
            d = P.parse_path_discovery(f)
            key = ("discover", d.prefix.hex())
            if key in self.awaiting_result or key in self.late_ok:
                out_hex = None if d.out_path is None else ",".join(h.hex() for h in d.out_path)
                in_hex = None if d.in_path is None else ",".join(h.hex() for h in d.in_path)
                if out_hex is not None:  # the radio now has (and uses) this route to the node
                    with self.store.db:
                        self.store.db.execute(
                            "UPDATE nodes SET contact_path = ?, contact_synced_at = ?, from_contacts = 1"
                            " WHERE pubkey LIKE ?", (out_hex, self.now(), d.prefix.hex() + "%"))
                res = {"out_path": out_hex, "in_path": in_hex}
                if key in self.awaiting_result:
                    self._route_result(key, res)
                else:
                    self._late_result(key, res)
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
            elif self.busy == "advert" and self.advert_job:
                self.store.job_update(self.advert_job, status="done", done_at=self.now())
                log.info("advert sent (job %d)", self.advert_job)
                self.advert_job = None
                self._done()
        elif code == P.RESP_ERR:
            err = ERR_TEXT.get(f[1] if len(f) > 1 else 0, f"radio error {f[1] if len(f) > 1 else '?'}")
            if self.busy == "send" and self.sending:
                self.store.outbox_update(self.sending, status="failed", done_at=self.now(), error=err)
                log.warning("message %d failed: %s", self.sending, err)
                self._done()
            elif self.busy == "scan":
                self._scan_done()  # e.g. firmware with fewer slots than reported
            elif self.busy == "contacts":
                self._finish_job(f"radio refused the contact list: {err}")
                self._done()
            elif self.busy == "route" and self.job_sending:
                self.store.job_update(self.job_sending, status="failed", done_at=self.now(), error=err)
                self.job_sending = None
                self._done()
            elif self.busy == "time":
                log.info("radio refused clock set: %s", err)
                self._done()
            elif self.busy == "advert" and self.advert_job:
                self.store.job_update(self.advert_job, status="failed", done_at=self.now(), error=err)
                self.advert_job = None
                self._done()
            elif self.busy == "telemetry":
                self._telemetry_done(error=f"radio refused the telemetry request: {err}")
            elif self.busy == "battery":
                self._telemetry_done()  # sensors were stored; storage use is optional
            elif self.busy == "sync":
                self._done()

    def _remote_telemetry(self, prefix: str, rows: list) -> None:
        """Another node's answer. Stored only if that node is being logged on purpose; the
        job keeps the values either way, so the map can show a one-off request."""
        key = ("telem", prefix)
        result = {"readings": [{"channel": c, "metric": m, "unit": u, "value": v} for c, m, u, v in rows]}
        if key in self.awaiting_result:
            self._route_result(key, result)
        elif not self._late_result(key, result):
            log.info("telemetry from %s not asked for; ignored", prefix)
            return
        node = self.store.db.execute("SELECT pubkey FROM nodes WHERE pubkey LIKE ?", (prefix + "%",)).fetchone()
        if node and self.store.watched(node["pubkey"]) and rows:
            self.store.record_telemetry(prefix, rows, self.now())

    def _queue_watched(self, now: float) -> None:
        """Logged nodes that are due another request (each at most once per its interval)."""
        due = self.store.db.execute(
            "SELECT node FROM telemetry_watch WHERE last_request_at IS NULL OR last_request_at + interval_s <= ?",
            (now,)).fetchall()
        for r in due:
            self.store.queue_job("telemetry_remote", "scheduled", target=r["node"])
            with self.store.db:
                self.store.db.execute("UPDATE telemetry_watch SET last_request_at = ? WHERE node = ?", (now, r["node"]))

    def _telemetry_done(self, error: str | None = None) -> None:
        if self.telemetry_job:
            self.store.job_update(self.telemetry_job, status="failed" if error else "done",
                                  done_at=self.now(), error=error)
            self.telemetry_job = None
        if error:
            log.warning("%s", error)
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
            link = P.open_link(port, baud)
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
