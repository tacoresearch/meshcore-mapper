//! Links to the radio: USB serial, or Bluetooth LE (Nordic UART Service). Both speak the
//! companion protocol; BLE carries the same frames without the '<'/'>' + length header, one
//! frame per write and per notification.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::io::{Read, Write};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use crate::protocol::{FrameReader, BLE_PREFIX};

/// What the listener needs from a radio connection.
pub trait Link {
    fn send(&mut self, frame: &[u8]) -> Result<()>;
    /// Complete frames received so far (waits up to about 0.2 s for the first one).
    fn poll(&mut self) -> Result<Vec<Vec<u8>>>;
    fn close(&mut self);
}

// ------------------------------------------------------------------ serial
pub struct SerialLink {
    port: Box<dyn serialport::SerialPort>,
    reader: FrameReader,
}

impl SerialLink {
    pub fn open(path: &str, baud: u32) -> Result<SerialLink> {
        let mut port = serialport::new(path, baud)
            .timeout(Duration::from_millis(200))
            .open()
            .map_err(|e| anyhow!("could not open port {path}: {e}"))?;
        port.write_data_terminal_ready(true)?;
        port.write_request_to_send(true)?;
        std::thread::sleep(Duration::from_millis(300));
        port.clear(serialport::ClearBuffer::Input)?;
        Ok(SerialLink { port, reader: FrameReader::new() })
    }
}

impl Link for SerialLink {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.port.write_all(frame)?;
        Ok(())
    }

    fn poll(&mut self) -> Result<Vec<Vec<u8>>> {
        let waiting = self.port.bytes_to_read()? as usize;
        let mut buf = vec![0u8; waiting.max(1)];
        match self.port.read(&mut buf) {
            Ok(0) => Ok(Vec::new()),
            Ok(n) => Ok(self.reader.feed(&buf[..n])),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn close(&mut self) {}
}

// ------------------------------------------------------------------ Bluetooth LE
/// Callbacks a BLE backend reports into.
#[derive(Clone)]
pub struct BleEvents {
    frames: Sender<Vec<u8>>,
    lost: Arc<AtomicBool>,
}

impl BleEvents {
    pub fn frame(&self, data: Vec<u8>) {
        let _ = self.frames.send(data);
    }
    pub fn lost(&self) {
        self.lost.store(true, Ordering::SeqCst);
    }
}

/// The Bluetooth side, separated out so BleLink can be tested without hardware.
pub trait BleBackend: Send {
    /// Connect (dropping a stale connection BlueZ may still hold), subscribe to NUS TX, and
    /// report notifications and disconnects through `events`.
    fn connect(&mut self, address: &str, timeout: Duration, events: BleEvents) -> Result<()>;
    /// Write one frame to NUS RX (with response).
    fn write(&mut self, data: &[u8]) -> Result<()>;
    fn is_connected(&mut self) -> bool;
    fn disconnect(&mut self);
}

pub struct BleLink {
    pub address: String,
    backend: Box<dyn BleBackend>,
    rx: Receiver<Vec<u8>>,
    lost: Arc<AtomicBool>,
}

impl BleLink {
    pub fn open(address: &str, mut backend: Box<dyn BleBackend>, connect_timeout: Duration) -> Result<BleLink> {
        let (tx, rx) = channel();
        let lost = Arc::new(AtomicBool::new(false));
        let events = BleEvents { frames: tx, lost: lost.clone() };
        if let Err(e) = backend.connect(address, connect_timeout, events) {
            backend.disconnect();
            return Err(e);
        }
        Ok(BleLink { address: address.to_string(), backend, rx, lost })
    }

    fn check(&self) -> Result<()> {
        if self.lost.load(Ordering::SeqCst) {
            bail!("Bluetooth link to {} lost", self.address);
        }
        Ok(())
    }
}

impl Link for BleLink {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.check()?;
        let payload = if frame.first() == Some(&b'<') { &frame[3.min(frame.len())..] } else { frame }; // drop the USB framing header
        self.backend.write(payload)
    }

    fn poll(&mut self) -> Result<Vec<Vec<u8>>> {
        self.check()?;
        let first = match self.rx.recv_timeout(Duration::from_millis(200)) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => return Ok(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => {
                self.lost.store(true, Ordering::SeqCst);
                return self.check().map(|_| Vec::new());
            }
        };
        let mut out = vec![first];
        while let Ok(f) = self.rx.try_recv() {
            out.push(f);
        }
        Ok(out)
    }

    fn close(&mut self) {
        self.backend.disconnect();
    }
}

impl Drop for BleLink {
    fn drop(&mut self) {
        self.backend.disconnect();
    }
}

/// True for 'ble:AA:BB:...' ports.
pub fn is_ble(port: &str) -> bool {
    port.len() >= BLE_PREFIX.len() && port[..BLE_PREFIX.len()].eq_ignore_ascii_case(BLE_PREFIX)
}

/// 'ble:AA:BB:CC:DD:EE:FF' -> Bluetooth; anything else is a serial device path.
pub fn open_link_with(port: &str, baud: u32, ble: &mut dyn FnMut() -> Box<dyn BleBackend>) -> Result<Box<dyn Link>> {
    if is_ble(port) {
        let addr = port[BLE_PREFIX.len()..].to_uppercase();
        return Ok(Box::new(BleLink::open(&addr, ble(), Duration::from_secs(30))?));
    }
    Ok(Box::new(SerialLink::open(port, baud)?))
}

pub fn open_link(port: &str, baud: u32) -> Result<Box<dyn Link>> {
    open_link_with(port, baud, &mut || Box::new(crate::ble::BtleplugBackend::new()))
}
