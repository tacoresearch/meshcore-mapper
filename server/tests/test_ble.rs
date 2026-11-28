//! Port of tests/test_ble.py: BleLink with a fake Bluetooth backend (no hardware needed).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use meshcore_mapper::link::{open_link_with, BleBackend, BleEvents, BleLink, Link};
use meshcore_mapper::protocol as P;

#[derive(Default)]
struct FakeState {
    address: Option<String>,
    connected: bool,
    writes: Vec<Vec<u8>>,
    events: Option<BleEvents>,
    fail_connect: bool,
    cleaned_up: bool,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

impl BleBackend for Fake {
    fn connect(&mut self, address: &str, _timeout: Duration, events: BleEvents) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        s.address = Some(address.to_string());
        if s.fail_connect {
            bail!("Device with address was not found");
        }
        s.connected = true;
        s.events = Some(events);
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        s.writes.push(data.to_vec());
        // the radio answers APP_START with a SELF_INFO frame (header-less, like the real one)
        if data.first() == Some(&P::CMD_APP_START) {
            let mut f = vec![0x05];
            f.extend([0u8; 57]);
            f.extend(b"ZP69");
            let ev = s.events.clone().unwrap();
            std::thread::spawn(move || ev.frame(f));
        }
        Ok(())
    }

    fn is_connected(&mut self) -> bool {
        self.0.lock().unwrap().connected
    }

    fn disconnect(&mut self) {
        let mut s = self.0.lock().unwrap();
        s.connected = false;
        s.cleaned_up = true;
    }
}

#[test]
fn test_open_link_chooses_transport() {
    let fake = Fake::default();
    let f2 = fake.clone();
    let mut link = open_link_with("ble:f5:5c:7d:d2:e6:9e", 115200, &mut || Box::new(f2.clone())).unwrap();
    assert_eq!(fake.0.lock().unwrap().address.as_deref(), Some("F5:5C:7D:D2:E6:9E"));
    link.close();
    // anything else is a serial device path
    assert!(open_link_with("/dev/does-not-exist", 115200, &mut || panic!("not BLE")).is_err());
}

#[test]
fn test_ble_strips_usb_header_and_returns_frames() {
    let fake = Fake::default();
    let mut link = BleLink::open("F5:5C:7D:D2:E6:9E", Box::new(fake.clone()), Duration::from_secs(30)).unwrap();
    link.send(&P::app_start()).unwrap();
    assert_eq!(&fake.0.lock().unwrap().writes[0][..2], &[P::CMD_APP_START, 0x03]); // no '<' + length
    let mut frames = Vec::new();
    for _ in 0..10 {
        frames.extend(link.poll().unwrap());
        if !frames.is_empty() {
            break;
        }
    }
    assert!(!frames.is_empty() && frames[0][0] == 0x05 && frames[0].ends_with(b"ZP69"));
    let mut f = frames[0].clone();
    f.extend([0u8; 8]);
    assert!(P::parse_self_info(&f).unwrap().name.starts_with("ZP69"));
    link.close();
    assert!(!fake.0.lock().unwrap().connected);
}

#[test]
fn test_ble_disconnect_raises_so_listener_reconnects() {
    let fake = Fake::default();
    let mut link = BleLink::open("F5:5C:7D:D2:E6:9E", Box::new(fake.clone()), Duration::from_secs(30)).unwrap();
    fake.0.lock().unwrap().events.as_ref().unwrap().lost();
    assert!(link.poll().unwrap_err().to_string().contains("lost"));
    assert!(link.send(&P::device_query()).is_err());
    link.close();
}

#[test]
fn test_ble_connect_failure_cleans_up() {
    let fake = Fake::default();
    fake.0.lock().unwrap().fail_connect = true;
    assert!(BleLink::open("F5:5C:7D:D2:E6:9E", Box::new(fake.clone()), Duration::from_secs(30)).is_err());
    assert!(fake.0.lock().unwrap().cleaned_up);
}
