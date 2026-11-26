"""Decoder for raw over-the-air MeshCore packets (as delivered in RX log frames).

Layout:
    header      1 byte   bits 0-1 route type, bits 2-5 payload type, bits 6-7 version
    transport   4 bytes  only for TRANSPORT_FLOOD / TRANSPORT_DIRECT routes
    path_len    1 byte   bits 0-5 hop count, bits 6-7 (hash size - 1)
    path        hops * hash_size bytes, one hash per repeater, origin side first
    payload     rest

For flood packets each repeater appends its own hash, so the path of a flood
advert is the route from the advertising node to us.
"""

from __future__ import annotations

import struct
from dataclasses import dataclass, field

ROUTE_TRANSPORT_FLOOD = 0
ROUTE_FLOOD = 1
ROUTE_DIRECT = 2
ROUTE_TRANSPORT_DIRECT = 3
ROUTE_NAMES = {0: "transport-flood", 1: "flood", 2: "direct", 3: "transport-direct"}

PAYLOAD_NAMES = {
    0x00: "req",
    0x01: "response",
    0x02: "txt_msg",
    0x03: "ack",
    0x04: "advert",
    0x05: "grp_txt",
    0x06: "grp_data",
    0x07: "anon_req",
    0x08: "path",
    0x09: "trace",
    0x0A: "multipart",
    0x0B: "control",
    0x0F: "raw_custom",
}
PAYLOAD_ADVERT = 0x04

NODE_TYPES = {1: "chat", 2: "repeater", 3: "room", 4: "sensor"}

ADV_FLAG_LATLON = 0x10
ADV_FLAG_FEAT1 = 0x20
ADV_FLAG_FEAT2 = 0x40
ADV_FLAG_NAME = 0x80


class DecodeError(ValueError):
    pass


@dataclass
class Advert:
    pubkey: bytes
    timestamp: int
    signature: bytes
    node_type: str
    lat: float | None = None
    lon: float | None = None
    name: str | None = None

    @property
    def pubkey_hex(self) -> str:
        return self.pubkey.hex()


@dataclass
class Packet:
    route_type: int
    payload_type: int
    version: int
    path: list[bytes]
    hash_size: int
    payload: bytes
    transport_codes: tuple[int, int] | None = None
    advert: Advert | None = None
    raw: bytes = field(default=b"", repr=False)

    @property
    def route_name(self) -> str:
        return ROUTE_NAMES[self.route_type]

    @property
    def payload_name(self) -> str:
        return PAYLOAD_NAMES.get(self.payload_type, f"0x{self.payload_type:02x}")

    @property
    def is_flood(self) -> bool:
        return self.route_type in (ROUTE_FLOOD, ROUTE_TRANSPORT_FLOOD)

    @property
    def hops(self) -> int:
        return len(self.path)

    @property
    def path_hex(self) -> str:
        """Path as comma-separated hex hashes, origin side first ('' for direct reception)."""
        return ",".join(h.hex() for h in self.path)


def decode_packet(raw: bytes) -> Packet:
    if len(raw) < 2:
        raise DecodeError("packet too short")
    header = raw[0]
    route_type = header & 0x03
    payload_type = (header >> 2) & 0x0F
    version = header >> 6
    i = 1

    transport = None
    if route_type in (ROUTE_TRANSPORT_FLOOD, ROUTE_TRANSPORT_DIRECT):
        if len(raw) < i + 4:
            raise DecodeError("truncated transport codes")
        transport = struct.unpack_from("<HH", raw, i)
        i += 4

    if len(raw) < i + 1:
        raise DecodeError("missing path length")
    path_len = raw[i]
    i += 1
    hops = path_len & 0x3F
    hash_size = (path_len >> 6) + 1
    end = i + hops * hash_size
    if len(raw) < end:
        raise DecodeError(f"truncated path ({hops} hops x {hash_size} bytes)")
    path = [raw[j : j + hash_size] for j in range(i, end, hash_size)]

    pkt = Packet(
        route_type=route_type,
        payload_type=payload_type,
        version=version,
        path=path,
        hash_size=hash_size,
        payload=raw[end:],
        transport_codes=transport,
        raw=raw,
    )
    if payload_type == PAYLOAD_ADVERT:
        pkt.advert = decode_advert(pkt.payload)
    return pkt


def decode_advert(payload: bytes) -> Advert:
    if len(payload) < 101:
        raise DecodeError("advert too short")
    pubkey = payload[0:32]
    (timestamp,) = struct.unpack_from("<I", payload, 32)
    signature = payload[36:100]
    flags = payload[100]
    i = 101
    adv = Advert(
        pubkey=pubkey,
        timestamp=timestamp,
        signature=signature,
        node_type=NODE_TYPES.get(flags & 0x0F, f"type{flags & 0x0F}"),
    )
    if flags & ADV_FLAG_LATLON:
        if len(payload) < i + 8:
            raise DecodeError("advert truncated in lat/lon")
        lat, lon = struct.unpack_from("<ii", payload, i)
        i += 8
        # (0, 0) means "no location set" in practice
        if lat or lon:
            adv.lat, adv.lon = lat / 1e6, lon / 1e6
    if flags & ADV_FLAG_FEAT1:
        i += 2
    if flags & ADV_FLAG_FEAT2:
        i += 2
    if flags & ADV_FLAG_NAME and i < len(payload):
        adv.name = payload[i:].split(b"\x00", 1)[0].decode("utf-8", errors="replace")
    return adv
