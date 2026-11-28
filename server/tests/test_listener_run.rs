//! The listener's connect / reconnect loop with a mock radio link (not in the Python tests,
//! which cover only the Handler; this checks `run` the way `listener.run` behaves).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use meshcore_mapper::link::Link;
use meshcore_mapper::listener;
use meshcore_mapper::protocol as P;
use meshcore_mapper::store::Store;

struct MockLink {
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    inbox: VecDeque<Vec<u8>>,
    closed: Arc<AtomicBool>,
}

impl Link for MockLink {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.sent.lock().unwrap().push(frame.to_vec());
        Ok(())
    }
    fn poll(&mut self) -> Result<Vec<Vec<u8>>> {
        match self.inbox.pop_front() {
            Some(f) => Ok(vec![f]),
            None => Err(anyhow!("Bluetooth link to XX lost")),
        }
    }
    fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

fn self_info() -> Vec<u8> {
    let mut f = vec![P::RESP_SELF_INFO, 0, 22, 0];
    f.extend([0xAB; 32]); // pubkey
    f.extend([0u8; 8]); // lat, lon
    f.extend([0u8; 4]);
    f.extend(910_525u32.to_le_bytes());
    f.extend(62_500u32.to_le_bytes());
    f.extend([7, 5]);
    f.extend(b"ZP69\0");
    f
}

#[test]
fn test_run_reconnects_after_lost_link() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("t.db");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let opens = Arc::new(Mutex::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (s2, c2, o2, st2, db2) = (sent.clone(), closed.clone(), opens.clone(), stop.clone(), db.clone());
    let t = std::thread::spawn(move || {
        let store = Store::open(&db2).unwrap();
        let mut opener = |port: &str| -> Result<Box<dyn Link>> {
            assert_eq!(port, "ble:AA:BB:CC:DD:EE:FF");
            let mut n = o2.lock().unwrap();
            *n += 1;
            if *n == 1 {
                return Err(anyhow!("could not open port"));
            }
            Ok(Box::new(MockLink { sent: s2.clone(), inbox: VecDeque::from(vec![self_info()]), closed: c2.clone() }))
        };
        listener::run("ble:AA:BB:CC:DD:EE:FF", &store, &mut opener, 0.05, st2).unwrap();
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while *opens.lock().unwrap() < 3 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::SeqCst);
    t.join().unwrap();
    assert!(*opens.lock().unwrap() >= 3, "kept reconnecting");
    assert!(closed.load(Ordering::SeqCst), "link closed after the error");
    let sent = sent.lock().unwrap();
    // start-up sequence on each connect: APP_START, clock read, device query, clock set, sync
    assert_eq!(sent[0], P::app_start());
    assert_eq!(sent[1], P::get_device_time());
    assert_eq!(sent[2], P::device_query());
    assert_eq!(sent[3][3], P::CMD_SET_DEVICE_TIME);
    let store = Store::open(&db).unwrap();
    assert_eq!(store.get_meta("self_name").unwrap().as_deref(), Some("ZP69"));
    assert_eq!(store.get_meta("radio").unwrap().as_deref(), Some("910.525 MHz BW62.5 SF7 CR5 22 dBm"));
}
