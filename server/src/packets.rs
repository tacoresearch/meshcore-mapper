//! Decoder for raw over-the-air MeshCore packets (as delivered in RX log frames).
//!
//! Layout:
//!   header      1 byte   bits 0-1 route type, bits 2-5 payload type, bits 6-7 version
//!   transport   4 bytes  only for TRANSPORT_FLOOD / TRANSPORT_DIRECT routes
//!   path_len    1 byte   bits 0-5 hop count, bits 6-7 (hash size - 1)
//!   path        hops * hash_size bytes, one hash per repeater, origin side first
//!   payload     rest
//!
//! For flood packets each repeater appends its own hash, so the path of a flood advert is the
//! route from the advertising node to us.

use std::fmt;

pub const ROUTE_TRANSPORT_FLOOD: u8 = 0;
pub const ROUTE_FLOOD: u8 = 1;
pub const ROUTE_DIRECT: u8 = 2;
pub const ROUTE_TRANSPORT_DIRECT: u8 = 3;
pub const PAYLOAD_ADVERT: u8 = 0x04;

pub const ADV_FLAG_LATLON: u8 = 0x10;
pub const ADV_FLAG_FEAT1: u8 = 0x20;
pub const ADV_FLAG_FEAT2: u8 = 0x40;
pub const ADV_FLAG_NAME: u8 = 0x80;

pub fn route_name(r: u8) -> &'static str {
    match r {
        0 => "transport-flood",
        1 => "flood",
        2 => "direct",
        _ => "transport-direct",
    }
}

pub fn payload_name(t: u8) -> String {
    match t {
        0x00 => "req",
        0x01 => "response",
        0x02 => "txt_msg",
        0x03 => "ack",
        0x04 => "advert",
        0x05 => "grp_txt",
        0x06 => "grp_data",
        0x07 => "anon_req",
        0x08 => "path",
        0x09 => "trace",
        0x0A => "multipart",
        0x0B => "control",
        0x0F => "raw_custom",
        other => return format!("0x{:02x}", other),
    }
    .to_string()
}

pub fn node_type_name(t: u8) -> String {
    match t {
        1 => "chat".into(),
        2 => "repeater".into(),
        3 => "room".into(),
        4 => "sensor".into(),
        other => format!("type{other}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DecodeError {}

#[derive(Debug, Clone)]
pub struct Advert {
    pub pubkey: Vec<u8>,
    pub timestamp: u32,
    pub signature: Vec<u8>,
    pub node_type: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub name: Option<String>,
}

impl Advert {
    pub fn pubkey_hex(&self) -> String {
        hex::encode(&self.pubkey)
    }
}

#[derive(Debug, Clone)]
pub struct Packet {
    pub route_type: u8,
    pub payload_type: u8,
    pub version: u8,
    pub path: Vec<Vec<u8>>,
    pub hash_size: usize,
    pub payload: Vec<u8>,
    pub transport_codes: Option<(u16, u16)>,
    pub advert: Option<Advert>,
    pub raw: Vec<u8>,
}

impl Packet {
    pub fn route_name(&self) -> &'static str {
        route_name(self.route_type)
    }
    pub fn payload_name(&self) -> String {
        payload_name(self.payload_type)
    }
    pub fn is_flood(&self) -> bool {
        self.route_type == ROUTE_FLOOD || self.route_type == ROUTE_TRANSPORT_FLOOD
    }
    pub fn hops(&self) -> usize {
        self.path.len()
    }
    /// Path as comma-separated hex hashes, origin side first ('' for direct reception).
    pub fn path_hex(&self) -> String {
        self.path.iter().map(hex::encode).collect::<Vec<_>>().join(",")
    }
}

pub fn decode_packet(raw: &[u8]) -> Result<Packet, DecodeError> {
    if raw.len() < 2 {
        return Err(DecodeError("packet too short".into()));
    }
    let header = raw[0];
    let route_type = header & 0x03;
    let payload_type = (header >> 2) & 0x0F;
    let version = header >> 6;
    let mut i = 1;
    let mut transport = None;
    if route_type == ROUTE_TRANSPORT_FLOOD || route_type == ROUTE_TRANSPORT_DIRECT {
        if raw.len() < i + 4 {
            return Err(DecodeError("truncated transport codes".into()));
        }
        transport = Some((
            u16::from_le_bytes([raw[i], raw[i + 1]]),
            u16::from_le_bytes([raw[i + 2], raw[i + 3]]),
        ));
        i += 4;
    }
    if raw.len() < i + 1 {
        return Err(DecodeError("missing path length".into()));
    }
    let path_len = raw[i];
    i += 1;
    let hops = (path_len & 0x3F) as usize;
    let hash_size = ((path_len >> 6) + 1) as usize;
    let end = i + hops * hash_size;
    if raw.len() < end {
        return Err(DecodeError(format!("truncated path ({hops} hops x {hash_size} bytes)")));
    }
    let path = (0..hops).map(|k| raw[i + k * hash_size..i + (k + 1) * hash_size].to_vec()).collect();
    let mut pkt = Packet {
        route_type,
        payload_type,
        version,
        path,
        hash_size,
        payload: raw[end..].to_vec(),
        transport_codes: transport,
        advert: None,
        raw: raw.to_vec(),
    };
    if payload_type == PAYLOAD_ADVERT {
        pkt.advert = Some(decode_advert(&pkt.payload)?);
    }
    Ok(pkt)
}

pub fn decode_advert(payload: &[u8]) -> Result<Advert, DecodeError> {
    if payload.len() < 101 {
        return Err(DecodeError("advert too short".into()));
    }
    let timestamp = u32::from_le_bytes(payload[32..36].try_into().unwrap());
    let flags = payload[100];
    let mut i = 101;
    let mut adv = Advert {
        pubkey: payload[0..32].to_vec(),
        timestamp,
        signature: payload[36..100].to_vec(),
        node_type: node_type_name(flags & 0x0F),
        lat: None,
        lon: None,
        name: None,
    };
    if flags & ADV_FLAG_LATLON != 0 {
        if payload.len() < i + 8 {
            return Err(DecodeError("advert truncated in lat/lon".into()));
        }
        let lat = i32::from_le_bytes(payload[i..i + 4].try_into().unwrap());
        let lon = i32::from_le_bytes(payload[i + 4..i + 8].try_into().unwrap());
        i += 8;
        // (0, 0) means "no location set" in practice
        if lat != 0 || lon != 0 {
            adv.lat = Some(lat as f64 / 1e6);
            adv.lon = Some(lon as f64 / 1e6);
        }
    }
    if flags & ADV_FLAG_FEAT1 != 0 {
        i += 2;
    }
    if flags & ADV_FLAG_FEAT2 != 0 {
        i += 2;
    }
    if flags & ADV_FLAG_NAME != 0 && i < payload.len() {
        adv.name = Some(cstr(&payload[i..]));
    }
    Ok(adv)
}

/// Bytes up to the first NUL, decoded as UTF-8 with replacement characters.
pub fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}
