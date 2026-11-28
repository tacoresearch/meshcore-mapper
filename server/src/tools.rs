//! Ports of the Python helper scripts, so the Rust tree needs no Python:
//! `demo-db` (tools/demo_db.py) and `capture` (tools/capture_raw.py).

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::json;

use crate::link::Link;
use crate::listener::Handler;
use crate::protocol as P;
use crate::pyfmt;
use crate::store::Store;

// ------------------------------------------------------------------ Python's random module

/// Python's `random.Random` (MT19937, seeded like `random.seed(int)`), enough for
/// `randrange(256)`, so the demo keys are the same bytes as the Python script's.
pub struct PyRandom {
    mt: [u32; 624],
    idx: usize,
}

impl PyRandom {
    pub fn new(seed: u64) -> PyRandom {
        let mut key: Vec<u32> = Vec::new();
        let mut n = seed;
        while n > 0 {
            key.push(n as u32);
            n >>= 32;
        }
        if key.is_empty() {
            key.push(0);
        }
        let mut r = PyRandom { mt: [0; 624], idx: 624 };
        r.init_genrand(19650218);
        let (mut i, mut j) = (1usize, 0usize);
        let mut k = 624.max(key.len());
        while k > 0 {
            let prev = r.mt[i - 1];
            r.mt[i] = (r.mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1664525)).wrapping_add(key[j]).wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                r.mt[0] = r.mt[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
            k -= 1;
        }
        k = 623;
        while k > 0 {
            let prev = r.mt[i - 1];
            r.mt[i] = (r.mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1566083941)).wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                r.mt[0] = r.mt[623];
                i = 1;
            }
            k -= 1;
        }
        r.mt[0] = 0x8000_0000;
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..624 {
            let prev = self.mt[i - 1];
            self.mt[i] = 1812433253u32.wrapping_mul(prev ^ (prev >> 30)).wrapping_add(i as u32);
        }
        self.idx = 624;
    }

    pub fn next_u32(&mut self) -> u32 {
        if self.idx >= 624 {
            for i in 0..624 {
                let y = (self.mt[i] & 0x8000_0000) | (self.mt[(i + 1) % 624] & 0x7fff_ffff);
                let mut v = self.mt[(i + 397) % 624] ^ (y >> 1);
                if y & 1 != 0 {
                    v ^= 0x9908_b0df;
                }
                self.mt[i] = v;
            }
            self.idx = 0;
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// `random.randrange(n)` for 0 < n <= 2^32 (rejection sampling on getrandbits).
    pub fn randrange(&mut self, n: u32) -> u32 {
        let k = 32 - (n as u64).leading_zeros().saturating_sub(32);
        loop {
            let r = self.next_u32() >> (32 - k);
            if r < n {
                return r;
            }
        }
    }
}

// ------------------------------------------------------------------ demo-db

pub const DEMO_HOME: (f64, f64) = (41.679614, -72.940745);

/// (name, type, lat, lon): fictional, roughly placed on hills around the region.
type Loc = Option<(f64, f64)>;

const REPEATERS: [(&str, u8, Loc); 12] = [
    ("DEMO Talcott Rptr", 2, Some((41.79, -72.80))),
    ("DEMO Tolland Rptr", 2, Some((41.87, -72.37))),
    ("DEMO Worcester Hill", 2, Some((42.27, -71.80))),
    ("DEMO Wachusett", 2, Some((42.49, -71.89))),
    ("DEMO Monadnock", 2, Some((42.86, -72.11))),
    ("DEMO Seacoast Rptr", 2, Some((43.07, -70.76))),
    ("DEMO Providence", 2, Some((41.82, -71.41))),
    ("DEMO Litchfield", 2, Some((41.75, -73.19))),
    ("DEMO Hudson Valley", 2, Some((41.70, -73.92))),
    ("DEMO Mt Greylock", 2, Some((42.64, -73.17))),
    ("DEMO Sharon Room", 3, Some((41.88, -73.48))),
    ("DEMO Hidden Ridge", 2, None), // a repeater that shares no location
];

/// In a route, -1 is a repeater ID that never advertised (unknown).
const CHATS: [(&str, u8, Loc, &[i32]); 8] = [
    ("DEMO Portsmouth mobile", 1, Some((43.07, -70.76)), &[5, 4, 3, 2, 0]),
    ("DEMO Keene base", 1, Some((42.93, -72.28)), &[4, -1, 2, 0]),
    ("DEMO Newport", 1, Some((41.49, -71.31)), &[6, 1, 0]),
    ("DEMO Poughkeepsie", 1, Some((41.70, -73.92)), &[8, 7, 0]),
    ("DEMO Pittsfield", 1, Some((42.45, -73.25)), &[9, 11, 7, 0]),
    ("DEMO Boston", 1, Some((42.36, -71.06)), &[3, 2, 1, 0]),
    ("DEMO no-gps node", 1, None, &[4, 3, 2, 0]),
    ("DEMO hiker", 1, None, &[-1, 11, 7, 0]),
];

/// `key(seed)` from demo_db.py: 32 bytes from `random.seed(seed)`.
pub fn demo_key(seed: u64) -> Vec<u8> {
    let mut r = PyRandom::new(seed);
    (0..32).map(|_| r.randrange(256) as u8).collect()
}

fn py_round(x: f64) -> i32 {
    x.round_ties_even() as i32
}

fn advert(pubkey: &[u8], ts: i64, typ: u8, loc: Option<(f64, f64)>, name: &str, path: &[Vec<u8>]) -> Vec<u8> {
    let flags = typ | 0x80 | if loc.is_some() { 0x10 } else { 0 };
    let mut app = vec![flags];
    if let Some((lat, lon)) = loc {
        app.extend(py_round(lat * 1e6).to_le_bytes());
        app.extend(py_round(lon * 1e6).to_le_bytes());
    }
    app.extend(name.as_bytes());
    let mut out = vec![0x01 | (0x04 << 2), path.len() as u8];
    for h in path {
        out.extend(h);
    }
    out.extend(pubkey);
    out.extend((ts as u32).to_le_bytes());
    out.extend([0u8; 64]);
    out.extend(app);
    out
}

fn rx(raw: &[u8], snr: f64, rssi: i32) -> Vec<u8> {
    let mut f = vec![P::PUSH_RX_LOG, ((snr * 4.0) as i64 & 0xFF) as u8, (rssi & 0xFF) as u8];
    f.extend(raw);
    f
}

/// Build a database of made-up nodes for developing the map without a radio (every node is
/// fictional, "DEMO ..."). Times are relative to `now` (the current time in the CLI).
/// Returns the line the Python script prints.
pub fn demo_db(out: &Path, now: i64) -> Result<String> {
    if out.exists() {
        std::fs::remove_file(out)?;
    }
    let store = Store::open(out)?;
    store.set_meta("home", &format!("{},{}", pyfmt::float_repr(DEMO_HOME.0), pyfmt::float_repr(DEMO_HOME.1)))?;
    store.set_meta("self_name", "DEMO listener")?;
    store.set_meta("radio", "910.525 MHz BW62.5 SF7 CR5 22 dBm")?;
    {
        let mut h = Handler::passive(&store);
        let at = |t: i64| Some(t as f64);
        let rkeys: Vec<Vec<u8>> = (0..REPEATERS.len()).map(|i| demo_key(i as u64 + 1)).collect();
        // repeaters: each heard via the chain back toward Talcott (index 0), which is heard direct
        let chains: [&[usize]; 12] = [&[], &[0], &[1, 0], &[2, 1, 0], &[3, 2, 1, 0], &[4, 3, 2, 1, 0], &[1, 0], &[0],
                                      &[7, 0], &[7, 0], &[7, 0], &[7, 0]];
        for (i, (name, typ, loc)) in REPEATERS.iter().enumerate() {
            let path: Vec<Vec<u8>> = chains[i].iter().map(|j| rkeys[*j][..1].to_vec()).collect();
            let snr = (8 - path.len() as i64 * 2) as f64;
            h.handle(&rx(&advert(&rkeys[i], now - 3600, *typ, *loc, name, &path), snr, -90), at(now - 3600 + i as i64))?;
        }
        let used: Vec<u8> = rkeys.iter().map(|k| k[0]).collect();
        let unknown = vec![(0u8..=255).find(|b| !used.contains(b)).unwrap()];
        let hop = |j: i32| if j < 0 { unknown.clone() } else { rkeys[j as usize][..1].to_vec() };
        for (i, (name, typ, loc, via)) in CHATS.iter().enumerate() {
            let pubk = demo_key(100 + i as u64);
            let path: Vec<Vec<u8>> = via.iter().map(|j| hop(*j)).collect();
            h.handle(&rx(&advert(&pubk, now - 600, *typ, *loc, name, &path), -5.5, -118), at(now - 600 + i as i64))?;
            if i % 2 == 0 {
                // also heard over a second, longer route
                let mut longer = path.clone();
                longer.push(rkeys[7][..1].to_vec());
                h.handle(&rx(&advert(&pubk, now - 600, *typ, *loc, name, &longer), -9.0, -121), at(now - 590 + i as i64))?;
            }
        }
        // Chat: channel list as the radio reports it (keys are made up; only names/IDs are kept).
        h.start_channel_scan(3)?;
        let channels: [(u8, &str, Vec<u8>); 3] = [
            (0, "Public", hex::decode("8b3387e9c5cdea6ac9e5edbaa115cd72").unwrap()),
            (1, "DEMO Hikers", vec![0x42; 16]),
            (2, "", vec![0; 16]),
        ];
        for (idx, name, k) in channels.iter() {
            let mut f = vec![P::RESP_CHANNEL_INFO, *idx];
            let mut n = name.as_bytes().to_vec();
            n.resize(32, 0);
            f.extend(n);
            f.extend(k);
            h.handle(&f, None)?;
        }
        let chan = |h: &mut Handler, idx: u8, text: &str, t: i64| -> Result<()> {
            let mut f = vec![P::RESP_CHANNEL_MSG_V3, 40, 0, 0, idx, 2, 0];
            f.extend((t as u32).to_le_bytes());
            f.extend(text.as_bytes());
            h.handle(&f, Some(t as f64))
        };
        let dm = |h: &mut Handler, i: u64, text: &str, t: i64| -> Result<()> {
            let mut f = vec![P::RESP_CONTACT_MSG_V3, 36, 0, 0];
            f.extend(&demo_key(100 + i)[..6]);
            f.extend([1, 0]);
            f.extend((t as u32).to_le_bytes());
            f.extend(text.as_bytes());
            h.handle(&f, Some(t as f64))
        };
        let t0 = now - 2 * 86400;
        let talk = [
            ("DEMO Keene base", "Morning mesh! Anyone hearing Monadnock today?"),
            ("DEMO Boston", "Loud and clear from Boston, 3 hops"),
            ("DEMO Newport", "Newport checking in 👋"),
            ("DEMO Keene base", "Nice. New antenna is up on the barn"),
            ("DEMO Pittsfield", "Greylock path is slow tonight, lots of retries"),
            ("DEMO Boston", "<b>not bold</b> & not a tag: should show as plain text"),
        ];
        for (k, (who, text)) in talk.iter().enumerate() {
            let k = k as i64;
            chan(&mut h, 0, &format!("{who}: {text}"), t0 + k * 5400 + if k >= 3 { 86400 } else { 0 })?;
        }
        chan(&mut h, 1, "DEMO hiker: summit at 2pm, signal great up here", now - 7200)?;
        chan(&mut h, 1, "DEMO Keene base: copy, enjoy the view", now - 7000)?;
        dm(&mut h, 5, "Hey, are you the new node near Bristol?", now - 5000)?;
        dm(&mut h, 5, "Welcome to the mesh!", now - 4900)?;
        dm(&mut h, 1, "Can you relay to Keene?", now - 900)?;
        // Group traffic on a channel this radio has no key for (ID 7a), and on Public (11).
        let grp = |id: u8| {
            let mut v = vec![0x01 | (0x05 << 2), 0x00, id];
            v.extend([0u8; 40]);
            v
        };
        for j in 0..4 {
            h.handle(&rx(&grp(0x7A), -7.0, -115), at(now - 3000 + j * 400))?;
        }
        h.handle(&rx(&grp(0x11), -3.0, -110), at(now - 60))?;
    }
    let n = crate::db::count(&store.db, "select count(*) from nodes", [])?;
    Ok(format!("wrote {}: {} demo nodes", out.display(), n))
}

// ------------------------------------------------------------------ capture

/// Record every frame the radio sends, as JSON lines `{"t": <time>, "hex": "<frame>"}`
/// appended to `out` (the format `replay` reads). Sends APP_START first, as
/// tools/capture_raw.py does. Returns the number of frames written.
pub fn capture(link: &mut dyn Link, out: &Path, duration: Duration, now: &dyn Fn() -> f64,
               stop: &dyn Fn() -> bool) -> Result<usize> {
    link.send(&P::app_start_named("mapper-capture"))?;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(out)?;
    let end = Instant::now() + duration;
    let mut count = 0;
    while Instant::now() < end && !stop() {
        for f in link.poll()? {
            let line = pyfmt::dumps(&json!({"t": pyfmt::jf(now()), "hex": hex::encode(&f)}), true);
            writeln!(file, "{line}")?;
            file.flush()?;
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_random_matches() {
        // random.seed(1); [random.randrange(256) for _ in range(5)] in CPython 3
        let mut r = PyRandom::new(1);
        let v: Vec<u32> = (0..5).map(|_| r.randrange(256)).collect();
        assert_eq!(v, vec![68, 32, 130, 60, 253]);
        // bytes(random.randrange(256) for _ in range(32)) after random.seed(100)
        assert_eq!(hex::encode(demo_key(100)), "4aebe859c9b3dd383e29e9861868ab759e685b4860b1bdd16bceec8dc0523f5c");
        // a seed wider than 32 bits (two key words)
        let mut r = PyRandom::new((1u64 << 40) + 5);
        assert_eq!((0..3).map(|_| r.randrange(256)).collect::<Vec<_>>(), vec![137, 14, 23]);
    }
}
