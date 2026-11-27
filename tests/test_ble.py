"""BleLink with a fake bleak module (no Bluetooth hardware needed)."""

import asyncio
import sys
import types

import pytest

from meshcore_mapper import protocol as P


class FakeClient:
    instances = []
    fail_connect = False

    def __init__(self, address, timeout=None, disconnected_callback=None):
        self.address = address
        self.on_disconnect = disconnected_callback
        self.is_connected = False
        self.writes = []
        self.notify = None
        FakeClient.instances.append(self)

    async def connect(self):
        if FakeClient.fail_connect:
            raise RuntimeError("Device with address was not found")
        self.is_connected = True

    async def start_notify(self, uuid, cb):
        assert uuid == P.NUS_TX
        self.notify = cb

    async def write_gatt_char(self, uuid, data, response=True):
        assert uuid == P.NUS_RX
        self.writes.append(bytes(data))
        # the radio answers APP_START with a SELF_INFO frame (header-less, like the real one)
        if data[:1] == bytes([P.CMD_APP_START]):
            await asyncio.sleep(0)
            self.notify(None, bytearray(b"\x05" + bytes(57) + "ZP69".encode()))

    async def disconnect(self):
        self.is_connected = False


@pytest.fixture
def fake_bleak(monkeypatch):
    mod = types.ModuleType("bleak")
    mod.BleakClient = FakeClient
    monkeypatch.setitem(sys.modules, "bleak", mod)
    FakeClient.instances.clear()
    FakeClient.fail_connect = False
    yield FakeClient


def test_open_link_chooses_transport(fake_bleak):
    link = P.open_link("ble:f5:5c:7d:d2:e6:9e")
    assert isinstance(link, P.BleLink) and link.address == "F5:5C:7D:D2:E6:9E"
    link.close()


def test_ble_strips_usb_header_and_returns_frames(fake_bleak):
    link = P.BleLink("F5:5C:7D:D2:E6:9E")
    link.send(P.app_start())
    client = fake_bleak.instances[-1]
    assert client.writes[0][:2] == bytes([P.CMD_APP_START, 0x03])  # no '<' + length
    frames = []
    for _ in range(10):
        frames += link.poll()
        if frames:
            break
    assert frames and frames[0][:1] == b"\x05" and frames[0].endswith(b"ZP69")
    assert P.parse_self_info(frames[0] + bytes(8)).name.startswith("ZP69")
    link.close()
    assert not client.is_connected


def test_ble_disconnect_raises_so_listener_reconnects(fake_bleak):
    link = P.BleLink("F5:5C:7D:D2:E6:9E")
    fake_bleak.instances[-1].on_disconnect(None)
    with pytest.raises(ConnectionError):
        link.poll()
    with pytest.raises(ConnectionError):
        link.send(P.device_query())
    link.close()


def test_ble_connect_failure_cleans_up(fake_bleak):
    fake_bleak.fail_connect = True
    with pytest.raises(RuntimeError):
        P.BleLink("F5:5C:7D:D2:E6:9E")
