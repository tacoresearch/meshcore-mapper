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

# Responses
RESP_OK = 0x00
RESP_ERR = 0x01
RESP_CONTACT = 0x03
RESP_SELF_INFO = 0x05
RESP_SENT = 0x06
RESP_CONTACT_MSG = 0x07
RESP_CHANNEL_MSG = 0x08
RESP_CURR_TIME = 0x09  # [0x09][epoch u32]
RESP_NO_MORE_MESSAGES = 0x0A
RESP_BATTERY = 0x0C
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
PUSH_NEW_ADVERT = 0x8A

TXT_TYPE_SIGNED = 2


def s8(b: int) -> int:
    return b - 256 if b > 127 else b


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


def device_query() -> bytes:
    return encode_frame(bytes([CMD_DEVICE_QUERY, 0x03]))


def sync_next_message() -> bytes:
    return encode_frame(bytes([CMD_SYNC_NEXT_MESSAGE]))


def get_battery() -> bytes:
    return encode_frame(bytes([CMD_GET_BATTERY]))


def get_channel(idx: int) -> bytes:
    return encode_frame(bytes([CMD_GET_CHANNEL, idx]))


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
            hops=s8(f[10]),
            sender_ts=struct.unpack_from("<I", f, 12)[0],
            text=f[start:].decode("utf-8", errors="replace"),
        )
    if code == RESP_CONTACT_MSG:
        txt_type = f[8]
        start = 13 + (4 if txt_type == TXT_TYPE_SIGNED else 0)
        return TextMessage(
            kind="dm",
            sender_prefix=f[1:7],
            hops=s8(f[7]),
            sender_ts=struct.unpack_from("<I", f, 9)[0],
            text=f[start:].decode("utf-8", errors="replace"),
        )
    if code == RESP_CHANNEL_MSG_V3:
        return TextMessage(
            kind="channel",
            snr=s8(f[1]) / 4,
            channel_idx=f[4],
            hops=s8(f[5]),
            sender_ts=struct.unpack_from("<I", f, 7)[0],
            text=f[11:].decode("utf-8", errors="replace"),
        )
    if code == RESP_CHANNEL_MSG:
        return TextMessage(
            kind="channel",
            channel_idx=f[1],
            hops=s8(f[2]),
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
