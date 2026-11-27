"""MeshCore companion-radio serial protocol (the binary protocol used by the phone/web apps).

Frames: host -> radio  '<' + uint16 LE length + payload
        radio -> host  '>' + uint16 LE length + payload
The first payload byte is a command code (host->radio) or a response/push code.
"""

from __future__ import annotations

import struct
import time
from dataclasses import dataclass

# Commands
CMD_APP_START = 0x01
CMD_SEND_TXT_MSG = 0x02
CMD_SEND_CHANNEL_TXT_MSG = 0x03
CMD_GET_CONTACTS = 0x04
CMD_GET_DEVICE_TIME = 0x05
CMD_SET_DEVICE_TIME = 0x06
CMD_SEND_SELF_ADVERT = 0x07
CMD_SYNC_NEXT_MESSAGE = 0x0A
CMD_GET_BATTERY = 0x14
CMD_DEVICE_QUERY = 0x16
CMD_GET_CHANNEL = 0x1F
CMD_SEND_TRACE_PATH = 0x24
CMD_SEND_TELEMETRY_REQ = 0x27
CMD_SEND_PATH_DISCOVERY_REQ = 0x34

# Responses
RESP_OK = 0x00
RESP_ERR = 0x01
RESP_CONTACTS_START = 0x02  # [count u32]
RESP_CONTACT = 0x03
RESP_END_OF_CONTACTS = 0x04  # [most recent lastmod u32]
RESP_SELF_INFO = 0x05
RESP_SENT = 0x06
RESP_CONTACT_MSG = 0x07
RESP_CHANNEL_MSG = 0x08
RESP_CURR_TIME = 0x09  # [0x09][epoch u32]
RESP_NO_MORE_MESSAGES = 0x0A
RESP_BATTERY = 0x0C  # [0x0C][battery mV u16][storage used KB u32][storage total KB u32]
RESP_DEVICE_INFO = 0x0D  # [0x0D][firmware][max_contacts/2][max_channels]...
RESP_CONTACT_MSG_V3 = 0x10
RESP_CHANNEL_MSG_V3 = 0x11
RESP_CHANNEL_INFO = 0x12

# Pushes (unsolicited)
PUSH_ADVERT = 0x80
PUSH_PATH_UPDATED = 0x81
PUSH_SEND_CONFIRMED = 0x82
PUSH_MSG_WAITING = 0x83
PUSH_RX_LOG = 0x88
PUSH_TRACE_DATA = 0x89
PUSH_NEW_ADVERT = 0x8A
PUSH_TELEMETRY_RESPONSE = 0x8B  # [0x8B][0][key prefix 6][CayenneLPP]
PUSH_PATH_DISCOVERY_RESPONSE = 0x8D

TXT_TYPE_SIGNED = 2


def s8(b: int) -> int:
    return b - 256 if b > 127 else b


def path_hops(b: int) -> int:
    """Hop count from a path-length byte: 0xFF = unknown/flood (-1); otherwise bits 0-5 are the
    hops and bits 6-7 the repeater-ID size (so 0x45 is 5 hops with 2-byte IDs, not 69 hops)."""
    return -1 if b == 0xFF else b & 0x3F


def encode_frame(payload: bytes) -> bytes:
    return b"<" + struct.pack("<H", len(payload)) + payload


class FrameReader:
    """Accumulates serial bytes and yields complete '>' frames."""

    def __init__(self) -> None:
        self.buf = bytearray()

    def feed(self, data: bytes) -> list[bytes]:
        self.buf += data
        out = []
        while len(self.buf) >= 3:
            if self.buf[0] != 0x3E:
                del self.buf[0]
                continue
            n = struct.unpack_from("<H", self.buf, 1)[0]
            if len(self.buf) < 3 + n:
                break
            out.append(bytes(self.buf[3 : 3 + n]))
            del self.buf[: 3 + n]
        return out


def app_start(app_name: str = "meshcore-mapper") -> bytes:
    return encode_frame(bytes([CMD_APP_START, 0x03]) + bytes(6) + app_name.encode())


def send_self_advert(flood: bool) -> bytes:
    """Announce this node. Zero hop: only radios in direct range hear it. Flood: every repeater
    passes it on, so the whole mesh hears it (more airtime). Reply: RESP_OK."""
    return encode_frame(bytes([CMD_SEND_SELF_ADVERT, 1 if flood else 0]))


def get_battery() -> bytes:
    """Battery voltage and storage use. Reply: RESP_BATTERY."""
    return encode_frame(bytes([CMD_GET_BATTERY]))


def request_self_telemetry() -> bytes:
    """This radio's own sensors: battery voltage and chip temperature on channel 1, then any
    attached sensors (MeshCore v1.18 companion_radio: CMD_SEND_TELEMETRY_REQ with 3 reserved
    bytes and no key). Reply: PUSH_TELEMETRY_RESPONSE."""
    return encode_frame(bytes([CMD_SEND_TELEMETRY_REQ, 0, 0, 0]))


def request_telemetry(pubkey: bytes) -> bytes:
    """Ask another node for its telemetry (v1.18: 0x27, 3 reserved bytes, full 32-byte key).
    The node must be in this radio's contact list (else RESP_ERR 2). Reply: RESP_SENT
    [flood][tag 4][timeout ms u32], later PUSH_TELEMETRY_RESPONSE tagged with its key prefix,
    but only if that node allows it: companions answer when their owner allows telemetry
    requests; repeaters and room servers only to a logged-in client."""
    if len(pubkey) != 32:
        raise ValueError("telemetry request needs the full 32-byte public key")
    return encode_frame(bytes([CMD_SEND_TELEMETRY_REQ, 0, 0, 0]) + pubkey)


@dataclass
class Battery:
    millivolts: int
    storage_used_kb: int | None
    storage_total_kb: int | None


def parse_battery(f: bytes) -> Battery:
    mv = struct.unpack_from("<H", f, 1)[0]
    if len(f) >= 11:
        used, total = struct.unpack_from("<II", f, 3)
        return Battery(mv, used, total)
    return Battery(mv, None, None)  # older firmware: voltage only


# CayenneLPP types (ElectronicCats CayenneLPP 1.6.1, the version MeshCore v1.18 builds with):
# type -> (metric name, unit, data bytes, divisor, signed)
LPP_TYPES = {
    0: ("digital_input", "", 1, 1, False),
    1: ("digital_output", "", 1, 1, False),
    2: ("analog_input", "", 2, 100, True),
    3: ("analog_output", "", 2, 100, True),
    100: ("generic", "", 4, 1, False),
    101: ("luminosity", "lux", 2, 1, False),
    102: ("presence", "", 1, 1, False),
    103: ("temperature", "°C", 2, 10, True),
    104: ("humidity", "%", 1, 2, False),
    113: ("accelerometer", "G", 6, 1000, True),
    115: ("pressure", "hPa", 2, 10, False),
    116: ("voltage", "V", 2, 100, True),   # signed in the library code, despite its header comment
    117: ("current", "A", 2, 1000, True),
    118: ("frequency", "Hz", 4, 1, False),
    120: ("percentage", "%", 1, 1, False),
    121: ("altitude", "m", 2, 1, True),
    125: ("concentration", "ppm", 2, 1, False),
    128: ("power", "W", 2, 1, False),
    130: ("distance", "m", 4, 1000, False),
    131: ("energy", "kWh", 4, 1000, False),
    132: ("direction", "°", 2, 1, False),
    133: ("unixtime", "", 4, 1, False),
    134: ("gyrometer", "°/s", 6, 100, True),
    135: ("colour", "", 3, 1, False),
    136: ("gps", "", 9, 1, True),
    142: ("switch", "", 1, 1, False),
}


@dataclass
class Reading:
    channel: int
    metric: str
    unit: str
    value: float


@dataclass
class Telemetry:
    prefix: bytes  # first 6 bytes of the reporting node's key
    readings: list[Reading]


def parse_telemetry(f: bytes) -> Telemetry:
    """PUSH_TELEMETRY_RESPONSE. Multi-axis values (accelerometer, gyrometer) are split into
    _x/_y/_z. GPS entries are skipped on purpose: the logger never stores a position this way.
    Stops at an unknown type, since its size is unknown."""
    prefix, data = f[2:8], f[8:]
    out, i = [], 0
    while i + 2 <= len(data):
        ch, typ = data[i], data[i + 1]
        spec = LPP_TYPES.get(typ)
        if spec is None:
            break
        name, unit, size, div, signed = spec
        raw = data[i + 2:i + 2 + size]
        if len(raw) < size:
            break
        i += 2 + size
        if name in ("gps", "colour"):
            continue
        if size == 6:  # three 2-byte axes
            for axis, k in zip("xyz", range(0, 6, 2)):
                v = int.from_bytes(raw[k:k + 2], "big", signed=signed) / div
                out.append(Reading(ch, f"{name}_{axis}", unit, v))
            continue
        v = int.from_bytes(raw, "big", signed=signed) / div
        out.append(Reading(ch, name, unit, v))
    return Telemetry(prefix, out)


def device_query() -> bytes:
    return encode_frame(bytes([CMD_DEVICE_QUERY, 0x03]))


def sync_next_message() -> bytes:
    return encode_frame(bytes([CMD_SYNC_NEXT_MESSAGE]))


def get_battery() -> bytes:
    return encode_frame(bytes([CMD_GET_BATTERY]))


def get_channel(idx: int) -> bytes:
    return encode_frame(bytes([CMD_GET_CHANNEL, idx]))


def send_trace(tag: int, path: list[bytes]) -> bytes:
    """CMD_SEND_TRACE_PATH (0x24): [0x24][tag u32][auth u32][flags][path...].
    flags bits 0-1: hash size = 1 << flags. Sent direct, ONE WAY along `path`; the result comes
    back to us only if the path includes the return hops. Reply: RESP_SENT [0][tag][timeout]."""
    if not path:
        raise ValueError("a trace needs at least one hop")
    size = len(path[0])
    if size not in (1, 2, 4, 8) or any(len(h) != size for h in path):
        raise ValueError("all hops must use the same hash size (1, 2, 4 or 8 bytes)")
    flags = {1: 0, 2: 1, 4: 2, 8: 3}[size]
    return encode_frame(bytes([CMD_SEND_TRACE_PATH]) + struct.pack("<II", tag, 0) + bytes([flags]) + b"".join(path))


def send_path_discovery(pubkey: bytes) -> bytes:
    """CMD_SEND_PATH_DISCOVERY_REQ (0x34): [0x34][0x00][pubkey 32]. The contact must be in the
    radio's contact list. Reply: RESP_SENT; result later as PUSH_PATH_DISCOVERY_RESPONSE."""
    if len(pubkey) != 32:
        raise ValueError("path discovery needs the full 32-byte public key")
    return encode_frame(bytes([CMD_SEND_PATH_DISCOVERY_REQ, 0]) + pubkey)


def _read_path(f: bytes, i: int) -> tuple[list[bytes] | None, int]:
    """Encoded path-length byte (bits 0-5 hops, 6-7 hash size - 1; 0xFF unknown) + path bytes."""
    b = f[i]
    i += 1
    if b == 0xFF:
        return None, i
    hops, size = b & 0x3F, (b >> 6) + 1
    path = [f[i + k * size:i + (k + 1) * size] for k in range(hops)]
    return path, i + hops * size


@dataclass
class TraceResult:
    tag: int
    hash_size: int
    path: list[bytes]      # the hops as sent
    snrs: list[float]      # one per hop: SNR at which that hop heard the previous one
    final_snr: float       # SNR at which we heard the last hop


def parse_trace_data(f: bytes) -> TraceResult:
    """PUSH_TRACE_DATA (0x89): [0x89][0][path_len bytes][flags][tag u32][auth u32][path]
    [one int8 SNR*4 per hop][final int8 SNR*4]."""
    path_len, flags = f[2], f[3]
    size = 1 << (flags & 3)
    tag = struct.unpack_from("<I", f, 4)[0]
    path_bytes = f[12:12 + path_len]
    n = path_len // size
    snr_start = 12 + path_len
    if len(f) < snr_start + n + 1:
        raise ValueError("trace frame too short")
    return TraceResult(
        tag=tag,
        hash_size=size,
        path=[path_bytes[k * size:(k + 1) * size] for k in range(n)],
        snrs=[s8(f[snr_start + k]) / 4 for k in range(n)],
        final_snr=s8(f[snr_start + n]) / 4,
    )


@dataclass
class PathDiscovery:
    prefix: bytes                   # first 6 bytes of the node's public key
    out_path: list[bytes] | None    # route the radio now uses to reach the node (radio side first)
    in_path: list[bytes] | None     # route the reply took to reach us (node side first)


def parse_path_discovery(f: bytes) -> PathDiscovery:
    """PUSH_PATH_DISCOVERY_RESPONSE (0x8D): [0x8D][0][pubkey prefix 6][out path][in path]."""
    out_path, i = _read_path(f, 8)
    in_path, _ = _read_path(f, i)
    return PathDiscovery(prefix=f[2:8], out_path=out_path, in_path=in_path)


def get_contacts() -> bytes:
    """Reply: RESP_CONTACTS_START [count u32], one RESP_CONTACT per contact, RESP_END_OF_CONTACTS."""
    return encode_frame(bytes([CMD_GET_CONTACTS]))


@dataclass
class Contact:
    pubkey: bytes
    node_type: str
    flags: int
    out_path: list[bytes] | None  # route the radio uses to reach this contact; None = unknown (flood)
    name: str
    last_advert: int  # the contact's own advert timestamp (its clock)
    lat: float | None
    lon: float | None
    lastmod: int

    @property
    def out_path_hex(self) -> str | None:
        return None if self.out_path is None else ",".join(h.hex() for h in self.out_path)


def parse_contact(f: bytes) -> Contact:
    """RESP_CONTACT / PUSH_NEW_ADVERT, 148 bytes:
    [code][pubkey 32][type][flags][out_path_len][out_path 64][name 32][last_advert u32]
    [lat i32][lon i32][lastmod u32]. out_path_len 0xFF = no known route; otherwise the same
    encoding as packet paths (bits 0-5 hops, bits 6-7 hash size - 1)."""
    from .packets import NODE_TYPES

    if len(f) < 148:
        raise ValueError(f"contact frame too short ({len(f)} bytes)")
    opl = f[35]
    if opl == 0xFF:
        path = None
    else:
        hops, size = opl & 0x3F, (opl >> 6) + 1
        raw = f[36:100]
        path = [raw[i:i + size] for i in range(0, min(hops * size, 64), size)]
    lat, lon = struct.unpack_from("<ii", f, 136)
    return Contact(
        pubkey=f[1:33],
        node_type=NODE_TYPES.get(f[33], f"type{f[33]}"),
        flags=f[34],
        out_path=path,
        name=f[100:132].split(b"\x00", 1)[0].decode("utf-8", errors="replace"),
        last_advert=struct.unpack_from("<I", f, 132)[0],
        lat=lat / 1e6 if (lat or lon) else None,
        lon=lon / 1e6 if (lat or lon) else None,
        lastmod=struct.unpack_from("<I", f, 144)[0],
    )


def send_dm(dest_prefix: bytes, text: str, timestamp: int, attempt: int = 0) -> bytes:
    """[0x02][txt_type 0][attempt][timestamp u32][recipient pubkey prefix 6][text].
    Reply: RESP_SENT (then PUSH_SEND_CONFIRMED when delivered) or RESP_ERR."""
    if len(dest_prefix) != 6:
        raise ValueError("recipient prefix must be 6 bytes")
    return encode_frame(bytes([CMD_SEND_TXT_MSG, 0, attempt & 0xFF]) + struct.pack("<I", timestamp)
                        + dest_prefix + text.encode())


def send_channel(channel_idx: int, text: str, timestamp: int) -> bytes:
    """[0x03][txt_type 0][channel idx][timestamp u32][text]. Reply: RESP_OK or RESP_ERR.
    The radio prefixes the text with its own name ("Name: ") on the air."""
    return encode_frame(bytes([CMD_SEND_CHANNEL_TXT_MSG, 0, channel_idx]) + struct.pack("<I", timestamp)
                        + text.encode())


def get_device_time() -> bytes:
    return encode_frame(bytes([CMD_GET_DEVICE_TIME]))


def set_device_time(epoch: int) -> bytes:
    return encode_frame(bytes([CMD_SET_DEVICE_TIME]) + struct.pack("<I", epoch))


@dataclass
class ChannelInfo:
    idx: int
    name: str
    hash: str | None  # first byte of sha256(key), hex: the channel ID seen on the air
    configured: bool


def parse_channel_info(f: bytes) -> ChannelInfo:
    """RESP_CHANNEL_INFO: [0x12][idx][name 32][key 16]. The key is used only to derive the
    1-byte channel ID and is not kept."""
    import hashlib

    name = f[2:34].split(b"\x00", 1)[0].decode("utf-8", errors="replace")
    key = f[34:50]
    configured = bool(name) or any(key)
    return ChannelInfo(
        idx=f[1],
        name=name,
        hash=hashlib.sha256(key).digest()[:1].hex() if configured else None,
        configured=configured,
    )


@dataclass
class DeviceInfo:
    firmware: int
    max_contacts: int
    max_channels: int


def parse_device_info(f: bytes) -> DeviceInfo:
    return DeviceInfo(firmware=f[1], max_contacts=f[2] * 2, max_channels=f[3])


@dataclass
class RxLog:
    snr: float
    rssi: int
    raw: bytes


@dataclass
class SelfInfo:
    pubkey: bytes
    name: str
    lat: float | None
    lon: float | None
    freq_mhz: float
    bw_khz: float
    sf: int
    cr: int
    tx_power: int


@dataclass
class TextMessage:
    kind: str  # "dm" or "channel"
    text: str
    sender_ts: int
    hops: int  # -1 when unknown / flood
    snr: float | None = None
    sender_prefix: bytes | None = None  # dm only
    channel_idx: int | None = None  # channel only


def parse_rx_log(f: bytes) -> RxLog:
    return RxLog(snr=s8(f[1]) / 4, rssi=s8(f[2]), raw=f[3:])


def parse_self_info(f: bytes) -> SelfInfo:
    pubkey = f[4:36]
    lat, lon = struct.unpack_from("<ii", f, 36)
    freq, bw = struct.unpack_from("<II", f, 48)
    sf, cr = f[56], f[57]
    name = f[58:].split(b"\x00", 1)[0].decode("utf-8", errors="replace")
    return SelfInfo(
        pubkey=pubkey,
        name=name,
        lat=lat / 1e6 if lat or lon else None,
        lon=lon / 1e6 if lat or lon else None,
        freq_mhz=freq / 1000,
        bw_khz=bw / 1000,
        sf=sf,
        cr=cr,
        tx_power=f[2],
    )


def parse_message(f: bytes) -> TextMessage | None:
    code = f[0]
    if code == RESP_CONTACT_MSG_V3:
        txt_type = f[11]
        start = 16 + (4 if txt_type == TXT_TYPE_SIGNED else 0)
        return TextMessage(
            kind="dm",
            snr=s8(f[1]) / 4,
            sender_prefix=f[4:10],
            hops=path_hops(f[10]),
            sender_ts=struct.unpack_from("<I", f, 12)[0],
            text=f[start:].decode("utf-8", errors="replace"),
        )
    if code == RESP_CONTACT_MSG:
        txt_type = f[8]
        start = 13 + (4 if txt_type == TXT_TYPE_SIGNED else 0)
        return TextMessage(
            kind="dm",
            sender_prefix=f[1:7],
            hops=path_hops(f[7]),
            sender_ts=struct.unpack_from("<I", f, 9)[0],
            text=f[start:].decode("utf-8", errors="replace"),
        )
    if code == RESP_CHANNEL_MSG_V3:
        return TextMessage(
            kind="channel",
            snr=s8(f[1]) / 4,
            channel_idx=f[4],
            hops=path_hops(f[5]),
            sender_ts=struct.unpack_from("<I", f, 7)[0],
            text=f[11:].decode("utf-8", errors="replace"),
        )
    if code == RESP_CHANNEL_MSG:
        return TextMessage(
            kind="channel",
            channel_idx=f[1],
            hops=path_hops(f[2]),
            sender_ts=struct.unpack_from("<I", f, 4)[0],
            text=f[8:].decode("utf-8", errors="replace"),
        )
    return None


class SerialLink:
    """Thin wrapper around a pyserial port speaking the companion protocol."""

    def __init__(self, port: str, baud: int = 115200) -> None:
        import serial  # imported lazily so decoding/tests work without pyserial

        self.ser = serial.Serial(port, baud, timeout=0.2)
        self.ser.dtr = True
        self.ser.rts = True
        time.sleep(0.3)
        self.ser.reset_input_buffer()
        self.reader = FrameReader()

    def send(self, frame: bytes) -> None:
        self.ser.write(frame)

    def poll(self) -> list[bytes]:
        data = self.ser.read(self.ser.in_waiting or 1)
        return self.reader.feed(data) if data else []

    def close(self) -> None:
        self.ser.close()


# MeshCore companion over Bluetooth LE: Nordic UART Service. Verified on a RAK4631 (2026-11-27):
# the same frames as USB but without the '<'/'>' + length header; one frame per write and per
# notification.
NUS_RX = "6e400002-b5a3-f393-e0a9-e50e24dcca9e"  # host -> radio (write)
NUS_TX = "6e400003-b5a3-f393-e0a9-e50e24dcca9e"  # radio -> host (notify)
BLE_PREFIX = "ble:"


class BleLink:
    """Same interface as SerialLink, over Bluetooth LE (BlueZ via bleak).

    bleak is asyncio-based; it runs on its own event loop in a background thread so the
    listener can stay a simple synchronous loop. The radio must already be paired and trusted
    (bluetoothctl), and must not be connected to anything else (it stops advertising).
    """

    def __init__(self, address: str, connect_timeout: float = 30.0) -> None:
        import asyncio
        import queue
        import threading

        from bleak import BleakClient  # optional dependency: pip install meshcore-mapper[ble]

        self.address = address
        self._asyncio = asyncio
        self._queue: "queue.Queue[bytes]" = queue.Queue()
        self._empty = queue.Empty
        self._lost = threading.Event()
        self._loop = asyncio.new_event_loop()
        self._thread = threading.Thread(target=self._loop.run_forever, name="ble-loop", daemon=True)
        self._thread.start()
        self.client = BleakClient(address, timeout=connect_timeout,
                                  disconnected_callback=lambda _c: self._lost.set())
        try:
            self._run(self._connect(), connect_timeout + 15)
        except BaseException:
            self._stop_loop()
            raise

    def _run(self, coro, timeout: float):
        return self._asyncio.run_coroutine_threadsafe(coro, self._loop).result(timeout=timeout)

    async def _connect(self) -> None:
        await release_stale_connection(self.address)
        await self.client.connect()
        await self.client.start_notify(NUS_TX, lambda _ch, data: self._queue.put(bytes(data)))

    def _check(self) -> None:
        if self._lost.is_set():
            raise ConnectionError(f"Bluetooth link to {self.address} lost")

    def send(self, frame: bytes) -> None:
        self._check()
        payload = frame[3:] if frame[:1] == b"<" else frame  # drop the USB framing header
        self._run(self.client.write_gatt_char(NUS_RX, payload, response=True), 10)

    def poll(self) -> list[bytes]:
        self._check()
        try:
            out = [self._queue.get(timeout=0.2)]
        except self._empty:
            return []
        while True:
            try:
                out.append(self._queue.get_nowait())
            except self._empty:
                return out

    def close(self) -> None:
        try:
            if self.client.is_connected:
                self._run(self.client.disconnect(), 10)
        except Exception:
            pass
        finally:
            self._stop_loop()

    def _stop_loop(self) -> None:
        self._loop.call_soon_threadsafe(self._loop.stop)
        self._thread.join(timeout=5)


async def release_stale_connection(address: str) -> bool:
    """If BlueZ still holds a connection to this radio (left by a process that died without
    disconnecting), drop it. A connected MeshCore radio stops advertising, so a new connection
    could otherwise never find it. Returns True if a stale connection was dropped.

    Talks to BlueZ over D-Bus with dbus-fast (installed with bleak). Does nothing elsewhere.
    """
    try:
        from dbus_fast import BusType, Message, MessageType
        from dbus_fast.aio import MessageBus
    except ImportError:
        return False
    import asyncio

    try:
        bus = await MessageBus(bus_type=BusType.SYSTEM).connect()
    except Exception:
        return False
    try:
        reply = await bus.call(Message(destination="org.bluez", path="/", member="GetManagedObjects",
                                       interface="org.freedesktop.DBus.ObjectManager"))
        if reply.message_type == MessageType.ERROR:
            return False
        for path, ifaces in reply.body[0].items():
            dev = ifaces.get("org.bluez.Device1")
            if not dev or str(dev["Address"].value).upper() != address.upper():
                continue
            if dev.get("Connected") and dev["Connected"].value:
                await bus.call(Message(destination="org.bluez", path=path, interface="org.bluez.Device1",
                                       member="Disconnect"))
                await asyncio.sleep(2)  # give the radio a moment to start advertising again
                return True
        return False
    finally:
        bus.disconnect()


def open_link(port: str, baud: int = 115200):
    """'ble:AA:BB:CC:DD:EE:FF' -> Bluetooth; anything else is a serial device path."""
    if port.lower().startswith(BLE_PREFIX):
        return BleLink(port[len(BLE_PREFIX):].upper())
    return SerialLink(port, baud)
