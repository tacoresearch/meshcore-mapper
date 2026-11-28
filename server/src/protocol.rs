//! MeshCore companion-radio protocol (the binary protocol used by the phone/web apps).
//!
//! Frames: host -> radio  '<' + uint16 LE length + payload
//!         radio -> host  '>' + uint16 LE length + payload
//! The first payload byte is a command code (host->radio) or a response/push code.
//! Over Bluetooth LE the same payloads travel without the '<'/'>' + length header.

use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};

use crate::packets::{cstr, node_type_name};

// Commands
pub const CMD_APP_START: u8 = 0x01;
pub const CMD_SEND_TXT_MSG: u8 = 0x02;
pub const CMD_SEND_CHANNEL_TXT_MSG: u8 = 0x03;
pub const CMD_GET_CONTACTS: u8 = 0x04;
pub const CMD_GET_DEVICE_TIME: u8 = 0x05;
pub const CMD_SET_DEVICE_TIME: u8 = 0x06;
pub const CMD_SEND_SELF_ADVERT: u8 = 0x07;
pub const CMD_SYNC_NEXT_MESSAGE: u8 = 0x0A;
pub const CMD_GET_BATTERY: u8 = 0x14;
pub const CMD_DEVICE_QUERY: u8 = 0x16;
pub const CMD_GET_CHANNEL: u8 = 0x1F;
pub const CMD_SEND_TRACE_PATH: u8 = 0x24;
pub const CMD_SEND_TELEMETRY_REQ: u8 = 0x27;
pub const CMD_SEND_PATH_DISCOVERY_REQ: u8 = 0x34;

// Responses
pub const RESP_OK: u8 = 0x00;
pub const RESP_ERR: u8 = 0x01;
pub const RESP_CONTACTS_START: u8 = 0x02;
pub const RESP_CONTACT: u8 = 0x03;
pub const RESP_END_OF_CONTACTS: u8 = 0x04;
pub const RESP_SELF_INFO: u8 = 0x05;
pub const RESP_SENT: u8 = 0x06;
pub const RESP_CONTACT_MSG: u8 = 0x07;
pub const RESP_CHANNEL_MSG: u8 = 0x08;
pub const RESP_CURR_TIME: u8 = 0x09;
pub const RESP_NO_MORE_MESSAGES: u8 = 0x0A;
pub const RESP_BATTERY: u8 = 0x0C;
pub const RESP_DEVICE_INFO: u8 = 0x0D;
pub const RESP_CONTACT_MSG_V3: u8 = 0x10;
pub const RESP_CHANNEL_MSG_V3: u8 = 0x11;
pub const RESP_CHANNEL_INFO: u8 = 0x12;

// Pushes (unsolicited)
pub const PUSH_ADVERT: u8 = 0x80;
pub const PUSH_PATH_UPDATED: u8 = 0x81;
pub const PUSH_SEND_CONFIRMED: u8 = 0x82;
pub const PUSH_MSG_WAITING: u8 = 0x83;
pub const PUSH_RX_LOG: u8 = 0x88;
pub const PUSH_TRACE_DATA: u8 = 0x89;
pub const PUSH_NEW_ADVERT: u8 = 0x8A;
pub const PUSH_TELEMETRY_RESPONSE: u8 = 0x8B;
pub const PUSH_PATH_DISCOVERY_RESPONSE: u8 = 0x8D;

pub const TXT_TYPE_SIGNED: u8 = 2;

// MeshCore companion over Bluetooth LE: Nordic UART Service.
pub const NUS_SERVICE: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
pub const NUS_RX: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e"; // host -> radio (write)
pub const NUS_TX: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e"; // radio -> host (notify)
pub const BLE_PREFIX: &str = "ble:";

pub fn s8(b: u8) -> i32 {
    b as i8 as i32
}

/// Hop count from a path-length byte: 0xFF = unknown/flood (-1); otherwise bits 0-5 are the
/// hops and bits 6-7 the repeater-ID size (so 0x45 is 5 hops with 2-byte IDs, not 69 hops).
pub fn path_hops(b: u8) -> i64 {
    if b == 0xFF {
        -1
    } else {
        (b & 0x3F) as i64
    }
}

// ---------------------------------------------------------------- byte access like Python
fn at(f: &[u8], i: usize) -> Result<u8> {
    f.get(i).copied().ok_or_else(|| anyhow!("index out of range"))
}
/// Python slice `f[a:b]` (clamped, never fails).
fn sl(f: &[u8], a: usize, b: usize) -> &[u8] {
    let a = a.min(f.len());
    let b = b.clamp(a, f.len());
    &f[a..b]
}
fn need(f: &[u8], off: usize, n: usize) -> Result<()> {
    if f.len() < off + n {
        bail!("unpack_from requires a buffer of at least {} bytes for unpacking {} bytes at offset {} (actual buffer size is {})",
              off + n, n, off, f.len());
    }
    Ok(())
}
pub fn u16le(f: &[u8], off: usize) -> Result<u16> {
    need(f, off, 2)?;
    Ok(u16::from_le_bytes([f[off], f[off + 1]]))
}
pub fn u32le(f: &[u8], off: usize) -> Result<u32> {
    need(f, off, 4)?;
    Ok(u32::from_le_bytes(f[off..off + 4].try_into().unwrap()))
}
fn i32le(f: &[u8], off: usize) -> Result<i32> {
    need(f, off, 4)?;
    Ok(i32::from_le_bytes(f[off..off + 4].try_into().unwrap()))
}

// ---------------------------------------------------------------- framing
pub fn encode_frame(payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 3);
    v.push(b'<');
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(payload);
    v
}

/// Accumulates serial bytes and yields complete '>' frames.
#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 3 {
                break;
            }
            if self.buf[0] != 0x3E {
                self.buf.remove(0);
                continue;
            }
            let n = u16::from_le_bytes([self.buf[1], self.buf[2]]) as usize;
            if self.buf.len() < 3 + n {
                break;
            }
            out.push(self.buf[3..3 + n].to_vec());
            self.buf.drain(..3 + n);
        }
        out
    }
}

// ---------------------------------------------------------------- commands
pub fn app_start() -> Vec<u8> {
    app_start_named("meshcore-mapper")
}

pub fn app_start_named(app_name: &str) -> Vec<u8> {
    let mut p = vec![CMD_APP_START, 0x03];
    p.extend_from_slice(&[0u8; 6]);
    p.extend_from_slice(app_name.as_bytes());
    encode_frame(&p)
}

/// Announce this node. Zero hop: only radios in direct range hear it. Flood: every repeater
/// passes it on. Reply: RESP_OK.
pub fn send_self_advert(flood: bool) -> Vec<u8> {
    encode_frame(&[CMD_SEND_SELF_ADVERT, flood as u8])
}

/// Battery voltage and storage use. Reply: RESP_BATTERY.
pub fn get_battery() -> Vec<u8> {
    encode_frame(&[CMD_GET_BATTERY])
}

/// This radio's own sensors (CMD_SEND_TELEMETRY_REQ with 3 reserved bytes and no key).
pub fn request_self_telemetry() -> Vec<u8> {
    encode_frame(&[CMD_SEND_TELEMETRY_REQ, 0, 0, 0])
}

/// Ask another node for its telemetry (0x27, 3 reserved bytes, full 32-byte key).
pub fn request_telemetry(pubkey: &[u8]) -> Result<Vec<u8>> {
    if pubkey.len() != 32 {
        bail!("telemetry request needs the full 32-byte public key");
    }
    let mut p = vec![CMD_SEND_TELEMETRY_REQ, 0, 0, 0];
    p.extend_from_slice(pubkey);
    Ok(encode_frame(&p))
}

pub fn device_query() -> Vec<u8> {
    encode_frame(&[CMD_DEVICE_QUERY, 0x03])
}

pub fn sync_next_message() -> Vec<u8> {
    encode_frame(&[CMD_SYNC_NEXT_MESSAGE])
}

pub fn get_channel(idx: u8) -> Vec<u8> {
    encode_frame(&[CMD_GET_CHANNEL, idx])
}

pub fn get_contacts() -> Vec<u8> {
    encode_frame(&[CMD_GET_CONTACTS])
}

pub fn get_device_time() -> Vec<u8> {
    encode_frame(&[CMD_GET_DEVICE_TIME])
}

pub fn set_device_time(epoch: u32) -> Vec<u8> {
    let mut p = vec![CMD_SET_DEVICE_TIME];
    p.extend_from_slice(&epoch.to_le_bytes());
    encode_frame(&p)
}

/// CMD_SEND_TRACE_PATH (0x24): [0x24][tag u32][auth u32][flags][path...].
/// flags bits 0-1: hash size = 1 << flags.
pub fn send_trace(tag: u32, path: &[Vec<u8>]) -> Result<Vec<u8>> {
    if path.is_empty() {
        bail!("a trace needs at least one hop");
    }
    let size = path[0].len();
    if ![1, 2, 4, 8].contains(&size) || path.iter().any(|h| h.len() != size) {
        bail!("all hops must use the same hash size (1, 2, 4 or 8 bytes)");
    }
    let flags = match size {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    let mut p = vec![CMD_SEND_TRACE_PATH];
    p.extend_from_slice(&tag.to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    p.push(flags);
    for h in path {
        p.extend_from_slice(h);
    }
    Ok(encode_frame(&p))
}

/// CMD_SEND_PATH_DISCOVERY_REQ (0x34): [0x34][0x00][pubkey 32].
pub fn send_path_discovery(pubkey: &[u8]) -> Result<Vec<u8>> {
    if pubkey.len() != 32 {
        bail!("path discovery needs the full 32-byte public key");
    }
    let mut p = vec![CMD_SEND_PATH_DISCOVERY_REQ, 0];
    p.extend_from_slice(pubkey);
    Ok(encode_frame(&p))
}

/// [0x02][txt_type 0][attempt][timestamp u32][recipient pubkey prefix 6][text].
pub fn send_dm(dest_prefix: &[u8], text: &str, timestamp: u32, attempt: i64) -> Result<Vec<u8>> {
    if dest_prefix.len() != 6 {
        bail!("recipient prefix must be 6 bytes");
    }
    let mut p = vec![CMD_SEND_TXT_MSG, 0, (attempt & 0xFF) as u8];
    p.extend_from_slice(&timestamp.to_le_bytes());
    p.extend_from_slice(dest_prefix);
    p.extend_from_slice(text.as_bytes());
    Ok(encode_frame(&p))
}

/// [0x03][txt_type 0][channel idx][timestamp u32][text].
pub fn send_channel(channel_idx: u8, text: &str, timestamp: u32) -> Vec<u8> {
    let mut p = vec![CMD_SEND_CHANNEL_TXT_MSG, 0, channel_idx];
    p.extend_from_slice(&timestamp.to_le_bytes());
    p.extend_from_slice(text.as_bytes());
    encode_frame(&p)
}

// ---------------------------------------------------------------- replies
#[derive(Debug, Clone, PartialEq)]
pub struct Battery {
    pub millivolts: u16,
    pub storage_used_kb: Option<u32>,
    pub storage_total_kb: Option<u32>,
}

pub fn parse_battery(f: &[u8]) -> Result<Battery> {
    let mv = u16le(f, 1)?;
    if f.len() >= 11 {
        return Ok(Battery { millivolts: mv, storage_used_kb: Some(u32le(f, 3)?), storage_total_kb: Some(u32le(f, 7)?) });
    }
    Ok(Battery { millivolts: mv, storage_used_kb: None, storage_total_kb: None })
}

/// CayenneLPP types (ElectronicCats CayenneLPP 1.6.1, the version MeshCore v1.18 builds with):
/// type -> (metric name, unit, data bytes, divisor, signed)
pub fn lpp_type(t: u8) -> Option<(&'static str, &'static str, usize, f64, bool)> {
    Some(match t {
        0 => ("digital_input", "", 1, 1.0, false),
        1 => ("digital_output", "", 1, 1.0, false),
        2 => ("analog_input", "", 2, 100.0, true),
        3 => ("analog_output", "", 2, 100.0, true),
        100 => ("generic", "", 4, 1.0, false),
        101 => ("luminosity", "lux", 2, 1.0, false),
        102 => ("presence", "", 1, 1.0, false),
        103 => ("temperature", "°C", 2, 10.0, true),
        104 => ("humidity", "%", 1, 2.0, false),
        113 => ("accelerometer", "G", 6, 1000.0, true),
        115 => ("pressure", "hPa", 2, 10.0, false),
        116 => ("voltage", "V", 2, 100.0, true), // signed in the library code, despite its header comment
        117 => ("current", "A", 2, 1000.0, true),
        118 => ("frequency", "Hz", 4, 1.0, false),
        120 => ("percentage", "%", 1, 1.0, false),
        121 => ("altitude", "m", 2, 1.0, true),
        125 => ("concentration", "ppm", 2, 1.0, false),
        128 => ("power", "W", 2, 1.0, false),
        130 => ("distance", "m", 4, 1000.0, false),
        131 => ("energy", "kWh", 4, 1000.0, false),
        132 => ("direction", "°", 2, 1.0, false),
        133 => ("unixtime", "", 4, 1.0, false),
        134 => ("gyrometer", "°/s", 6, 100.0, true),
        135 => ("colour", "", 3, 1.0, false),
        136 => ("gps", "", 9, 1.0, true),
        142 => ("switch", "", 1, 1.0, false),
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub channel: u8,
    pub metric: String,
    pub unit: String,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Telemetry {
    pub prefix: Vec<u8>,
    pub readings: Vec<Reading>,
}

fn be_int(raw: &[u8], signed: bool) -> f64 {
    let mut u: u64 = 0;
    for b in raw {
        u = (u << 8) | *b as u64;
    }
    let bits = raw.len() * 8;
    if signed && bits > 0 && bits < 64 && (u >> (bits - 1)) & 1 == 1 {
        (u as i64 - (1i64 << bits)) as f64
    } else {
        u as f64
    }
}

/// PUSH_TELEMETRY_RESPONSE. Multi-axis values are split into _x/_y/_z. GPS and colour entries
/// are skipped. Stops at an unknown type, since its size is unknown.
pub fn parse_telemetry(f: &[u8]) -> Telemetry {
    let prefix = sl(f, 2, 8).to_vec();
    let data = sl(f, 8, f.len());
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= data.len() {
        let (ch, typ) = (data[i], data[i + 1]);
        let Some((name, unit, size, div, signed)) = lpp_type(typ) else { break };
        let raw = sl(data, i + 2, i + 2 + size);
        if raw.len() < size {
            break;
        }
        i += 2 + size;
        if name == "gps" || name == "colour" {
            continue;
        }
        if size == 6 {
            for (axis, k) in [("x", 0), ("y", 2), ("z", 4)] {
                let v = be_int(&raw[k..k + 2], signed) / div;
                out.push(Reading { channel: ch, metric: format!("{name}_{axis}"), unit: unit.into(), value: v });
            }
            continue;
        }
        out.push(Reading { channel: ch, metric: name.into(), unit: unit.into(), value: be_int(raw, signed) / div });
    }
    Telemetry { prefix, readings: out }
}

/// Encoded path-length byte (bits 0-5 hops, 6-7 hash size - 1; 0xFF unknown) + path bytes.
fn read_path(f: &[u8], i: usize) -> Result<(Option<Vec<Vec<u8>>>, usize)> {
    let b = at(f, i)?;
    let i = i + 1;
    if b == 0xFF {
        return Ok((None, i));
    }
    let (hops, size) = ((b & 0x3F) as usize, ((b >> 6) + 1) as usize);
    let path = (0..hops).map(|k| sl(f, i + k * size, i + (k + 1) * size).to_vec()).collect();
    Ok((Some(path), i + hops * size))
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceResult {
    pub tag: u32,
    pub hash_size: usize,
    pub path: Vec<Vec<u8>>,
    pub snrs: Vec<f64>,
    pub final_snr: f64,
}

/// PUSH_TRACE_DATA (0x89): [0x89][0][path_len][flags][tag u32][auth u32][path]
/// [one int8 SNR*4 per hop][final int8 SNR*4].
pub fn parse_trace_data(f: &[u8]) -> Result<TraceResult> {
    let path_len = at(f, 2)? as usize;
    let flags = at(f, 3)?;
    let size = 1usize << (flags & 3);
    let tag = u32le(f, 4)?;
    let path_bytes = sl(f, 12, 12 + path_len);
    let n = path_len / size;
    let snr_start = 12 + path_len;
    if f.len() < snr_start + n + 1 {
        bail!("trace frame too short");
    }
    Ok(TraceResult {
        tag,
        hash_size: size,
        path: (0..n).map(|k| sl(path_bytes, k * size, (k + 1) * size).to_vec()).collect(),
        snrs: (0..n).map(|k| s8(f[snr_start + k]) as f64 / 4.0).collect(),
        final_snr: s8(f[snr_start + n]) as f64 / 4.0,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathDiscovery {
    pub prefix: Vec<u8>,
    pub out_path: Option<Vec<Vec<u8>>>,
    pub in_path: Option<Vec<Vec<u8>>>,
}

/// PUSH_PATH_DISCOVERY_RESPONSE (0x8D): [0x8D][0][pubkey prefix 6][out path][in path].
pub fn parse_path_discovery(f: &[u8]) -> Result<PathDiscovery> {
    let (out_path, i) = read_path(f, 8)?;
    let (in_path, _) = read_path(f, i)?;
    Ok(PathDiscovery { prefix: sl(f, 2, 8).to_vec(), out_path, in_path })
}

pub fn hex_path(p: &[Vec<u8>]) -> String {
    p.iter().map(hex::encode).collect::<Vec<_>>().join(",")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contact {
    pub pubkey: Vec<u8>,
    pub node_type: String,
    pub flags: u8,
    pub out_path: Option<Vec<Vec<u8>>>,
    pub name: String,
    pub last_advert: u32,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub lastmod: u32,
}

impl Contact {
    pub fn out_path_hex(&self) -> Option<String> {
        self.out_path.as_ref().map(|p| hex_path(p))
    }
}

/// RESP_CONTACT / PUSH_NEW_ADVERT, 148 bytes:
/// [code][pubkey 32][type][flags][out_path_len][out_path 64][name 32][last_advert u32]
/// [lat i32][lon i32][lastmod u32].
pub fn parse_contact(f: &[u8]) -> Result<Contact> {
    if f.len() < 148 {
        bail!("contact frame too short ({} bytes)", f.len());
    }
    let opl = f[35];
    let path = if opl == 0xFF {
        None
    } else {
        let (hops, size) = ((opl & 0x3F) as usize, ((opl >> 6) + 1) as usize);
        let raw = &f[36..100];
        let end = (hops * size).min(64);
        Some((0..end).step_by(size).map(|i| sl(raw, i, i + size).to_vec()).collect())
    };
    let lat = i32le(f, 136)?;
    let lon = i32le(f, 140)?;
    let has = lat != 0 || lon != 0;
    Ok(Contact {
        pubkey: f[1..33].to_vec(),
        node_type: node_type_name(f[33]),
        flags: f[34],
        out_path: path,
        name: cstr(&f[100..132]),
        last_advert: u32le(f, 132)?,
        lat: has.then(|| lat as f64 / 1e6),
        lon: has.then(|| lon as f64 / 1e6),
        lastmod: u32le(f, 144)?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelInfo {
    pub idx: u8,
    pub name: String,
    pub hash: Option<String>,
    pub configured: bool,
}

/// RESP_CHANNEL_INFO: [0x12][idx][name 32][key 16]. The key is used only to derive the 1-byte
/// channel ID and is not kept.
pub fn parse_channel_info(f: &[u8]) -> Result<ChannelInfo> {
    let name = cstr(sl(f, 2, 34));
    let key = sl(f, 34, 50);
    let configured = !name.is_empty() || key.iter().any(|b| *b != 0);
    let hash = configured.then(|| hex::encode(&Sha256::digest(key)[..1]));
    Ok(ChannelInfo { idx: at(f, 1)?, name, hash, configured })
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    pub firmware: u8,
    pub max_contacts: u32,
    pub max_channels: u8,
}

pub fn parse_device_info(f: &[u8]) -> Result<DeviceInfo> {
    Ok(DeviceInfo { firmware: at(f, 1)?, max_contacts: at(f, 2)? as u32 * 2, max_channels: at(f, 3)? })
}

#[derive(Debug, Clone, PartialEq)]
pub struct RxLog {
    pub snr: f64,
    pub rssi: i64,
    pub raw: Vec<u8>,
}

pub fn parse_rx_log(f: &[u8]) -> Result<RxLog> {
    Ok(RxLog { snr: s8(at(f, 1)?) as f64 / 4.0, rssi: s8(at(f, 2)?) as i64, raw: sl(f, 3, f.len()).to_vec() })
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelfInfo {
    pub pubkey: Vec<u8>,
    pub name: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub freq_mhz: f64,
    pub bw_khz: f64,
    pub sf: u8,
    pub cr: u8,
    pub tx_power: u8,
}

pub fn parse_self_info(f: &[u8]) -> Result<SelfInfo> {
    let pubkey = sl(f, 4, 36).to_vec();
    let lat = i32le(f, 36)?;
    let lon = i32le(f, 40)?;
    let freq = u32le(f, 48)?;
    let bw = u32le(f, 52)?;
    let (sf, cr) = (at(f, 56)?, at(f, 57)?);
    let has = lat != 0 || lon != 0;
    Ok(SelfInfo {
        pubkey,
        name: cstr(sl(f, 58, f.len())),
        lat: has.then(|| lat as f64 / 1e6),
        lon: has.then(|| lon as f64 / 1e6),
        freq_mhz: freq as f64 / 1000.0,
        bw_khz: bw as f64 / 1000.0,
        sf,
        cr,
        tx_power: at(f, 2)?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextMessage {
    pub kind: &'static str, // "dm" or "channel"
    pub text: String,
    pub sender_ts: u32,
    pub hops: i64, // -1 when unknown / flood
    pub snr: Option<f64>,
    pub sender_prefix: Option<Vec<u8>>, // dm only
    pub channel_idx: Option<u8>,        // channel only
}

fn text_from(f: &[u8], start: usize) -> String {
    String::from_utf8_lossy(sl(f, start, f.len())).into_owned()
}

pub fn parse_message(f: &[u8]) -> Result<Option<TextMessage>> {
    let code = at(f, 0)?;
    Ok(Some(match code {
        RESP_CONTACT_MSG_V3 => {
            let txt_type = at(f, 11)?;
            let start = 16 + if txt_type == TXT_TYPE_SIGNED { 4 } else { 0 };
            TextMessage {
                kind: "dm",
                snr: Some(s8(at(f, 1)?) as f64 / 4.0),
                sender_prefix: Some(sl(f, 4, 10).to_vec()),
                hops: path_hops(at(f, 10)?),
                sender_ts: u32le(f, 12)?,
                text: text_from(f, start),
                channel_idx: None,
            }
        }
        RESP_CONTACT_MSG => {
            let txt_type = at(f, 8)?;
            let start = 13 + if txt_type == TXT_TYPE_SIGNED { 4 } else { 0 };
            TextMessage {
                kind: "dm",
                snr: None,
                sender_prefix: Some(sl(f, 1, 7).to_vec()),
                hops: path_hops(at(f, 7)?),
                sender_ts: u32le(f, 9)?,
                text: text_from(f, start),
                channel_idx: None,
            }
        }
        RESP_CHANNEL_MSG_V3 => TextMessage {
            kind: "channel",
            snr: Some(s8(at(f, 1)?) as f64 / 4.0),
            channel_idx: Some(at(f, 4)?),
            hops: path_hops(at(f, 5)?),
            sender_ts: u32le(f, 7)?,
            text: text_from(f, 11),
            sender_prefix: None,
        },
        RESP_CHANNEL_MSG => TextMessage {
            kind: "channel",
            snr: None,
            channel_idx: Some(at(f, 1)?),
            hops: path_hops(at(f, 2)?),
            sender_ts: u32le(f, 4)?,
            text: text_from(f, 8),
            sender_prefix: None,
        },
        _ => return Ok(None),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn be_signed() {
        assert_eq!(be_int(&[0xFF, 0xC9], true), -55.0);
        assert_eq!(be_int(&[0xFF, 0xC9], false), 65481.0);
        assert_eq!(be_int(&[0, 0, 0, 100], false), 100.0);
    }
}
