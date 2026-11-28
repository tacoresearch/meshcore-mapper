//! The JSON the server sends (see src/meshcore_mapper/web.py in the Python version).
//! Every field is optional or defaulted, so a missing field never breaks a whole view.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// SQLite gives 0/1 for booleans; the JS version only tested truthiness.
fn truthy<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(match v {
        Value::Bool(b) => b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Null => false,
        _ => true,
    })
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

// ------------------------------------------------------------------ /api/map

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct MapData {
    pub generated_at: f64,
    pub home: Option<LatLon>,
    #[serde(rename = "self")]
    pub self_: Option<SelfInfo>,
    pub nodes: Vec<MapNode>,
    pub unlocated: Vec<MapNode>,
    pub links: Vec<Link>,
    pub stats: Stats,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SelfInfo {
    pub name: Option<String>,
    pub radio: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct MapNode {
    pub pubkey: String,
    pub name: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub min_hops: Option<i64>,
    pub receptions: i64,
    pub last_heard: Option<f64>,
    pub first_heard: Option<f64>,
    pub route: Vec<String>,
    pub path: String,
    pub source: String,
    pub route_known: bool,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub miles: Option<f64>,
    pub dir: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Link {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub count: f64,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Stats {
    pub nodes: i64,
    pub located: i64,
    pub packets: i64,
}

// ------------------------------------------------------------------ /api/node

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NodeDetail {
    pub node: NodeInfo,
    pub home: Option<LatLon>,
    pub routes: Vec<Route>,
    pub route_job: Option<RouteJob>,
    pub telemetry: Option<NodeTelemetry>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NodeInfo {
    pub pubkey: String,
    pub name: Option<String>,
    pub node_type: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub miles: Option<f64>,
    pub dir: Option<String>,
    pub receptions: i64,
    #[serde(deserialize_with = "truthy")]
    pub from_contacts: bool,
    pub first_heard: Option<f64>,
    pub last_heard: Option<f64>,
    pub route_action: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Route {
    pub path: String,
    pub hops: Vec<Hop>,
    pub heard: i64,
    pub best_snr: Option<f64>,
    pub first_heard: Option<f64>,
    pub last_heard: Option<f64>,
    pub source: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Hop {
    pub hash: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub names: Vec<String>,
    pub status: String,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RouteJob {
    pub kind: Option<String>,
    pub status: String,
    pub done_at: Option<f64>,
    pub error: Option<String>,
    pub stage: Option<String>,
    pub late_s: Option<f64>,
    pub legs: Option<Vec<Leg>>,
    pub out_path: Option<Vec<String>>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Leg {
    pub from: String,
    pub to: String,
    pub snr: Option<f64>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NodeTelemetry {
    pub job: Option<RemoteJob>,
    #[serde(deserialize_with = "truthy")]
    pub watched: bool,
    pub interval_s: Option<f64>,
    #[serde(deserialize_with = "truthy")]
    pub in_contacts: bool,
    pub logged_readings: i64,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RemoteJob {
    pub status: String,
    pub done_at: Option<f64>,
    pub error: Option<String>,
    pub stage: Option<String>,
    pub late_s: Option<f64>,
    pub readings: Option<Vec<ReadingValue>>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ReadingValue {
    pub channel: i64,
    pub metric: String,
    pub unit: Option<String>,
    pub value: Option<f64>,
}

// ------------------------------------------------------------------ chat

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ChatList {
    pub channels: Vec<Channel>,
    pub encrypted: Vec<Encrypted>,
    pub dms: Vec<DmSummary>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Channel {
    pub idx: i64,
    pub name: String,
    pub messages: i64,
    pub last_at: Option<f64>,
    pub last_text: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Encrypted {
    pub hash: String,
    pub packets: i64,
    pub last_at: Option<f64>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct DmSummary {
    pub prefix: String,
    pub name: String,
    pub messages: i64,
    pub last_at: Option<f64>,
    pub last_text: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Thread {
    pub title: String,
    pub kind: String,
    pub messages: Vec<Msg>,
    pub prefix: Option<String>,
    pub node: Option<SenderNode>,
    pub pending: bool,
    pub max_bytes: i64,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Msg {
    pub received_at: f64,
    pub sender: Option<String>,
    pub text: String,
    pub snr: Option<f64>,
    pub hops: Option<i64>,
    pub mine: bool,
    pub node: Option<SenderNode>,
    pub status: Option<String>,
    pub error: Option<String>,
    pub rtt_ms: Option<f64>,
    pub route: Option<String>,
    pub attempts: Option<i64>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SenderNode {
    pub key: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub located: bool,
    pub last_heard: Option<f64>,
    pub heard_live: bool,
    pub matches: i64,
}

// ------------------------------------------------------------------ telemetry

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TelemData {
    pub node: TelemNode,
    pub profiles: Vec<Profile>,
    pub from: f64,
    pub to: f64,
    pub bucket_s: f64,
    pub interval_s: f64,
    pub last_at: Option<f64>,
    pub series: Vec<Series>,
    pub readings: Vec<TelemReading>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TelemNode {
    pub node: String,
    pub key: Option<String>,
    #[serde(rename = "self")]
    pub self_: bool,
    pub name: Option<String>,
    pub watched: bool,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Profile {
    pub node: String,
    pub name: String,
    #[serde(rename = "self")]
    pub self_: bool,
    pub watched: bool,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Series {
    pub channel: i64,
    pub metric: String,
    pub unit: Option<String>,
    pub points: Vec<[f64; 2]>,
    pub latest: Option<Latest>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Latest {
    pub value: Option<f64>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TelemReading {
    pub at: f64,
    pub values: Vec<ReadingValue>,
}

// ------------------------------------------------------------------ settings

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SettingsData {
    pub radio: RadioInfo,
    pub nodes: NodeCounts,
    pub last_import: Option<Import>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RadioInfo {
    pub name: Option<String>,
    pub pubkey: Option<String>,
    pub settings: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct NodeCounts {
    pub total: Value,
    pub heard_live: Value,
    pub from_contacts: Value,
    pub contacts_only: Value,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Import {
    pub status: String,
    pub done_at: Option<f64>,
    pub error: Option<String>,
    pub result: Option<serde_json::Map<String, Value>>,
}

/// A JSON value as JavaScript's template literal would print it (`${x}`).
pub fn js_str(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => crate::text::num(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().map(|x| if x.is_null() { String::new() } else { js_str(Some(x)) }).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_node_detail_with_sqlite_booleans() {
        let d: NodeDetail = serde_json::from_str(
            r#"{"node":{"pubkey":"ab","name":null,"node_type":"chat","from_contacts":1,"receptions":0,"route_action":"discover"},
                "home":{"lat":1,"lon":2},"routes":[{"path":"","hops":[],"heard":3,"best_snr":null,"source":"advert"}],
                "route_job":null,"telemetry":{"job":null,"watched":false,"interval_s":null,"in_contacts":0,"logged_readings":0}}"#,
        )
        .unwrap();
        assert!(d.node.from_contacts);
        assert!(!d.telemetry.unwrap().in_contacts);
        assert_eq!(d.routes[0].heard, 3);
    }

    #[test]
    fn js_strings() {
        assert_eq!(js_str(None), "undefined");
        assert_eq!(js_str(Some(&Value::Null)), "null");
        assert_eq!(js_str(Some(&serde_json::json!(12.0))), "12");
        assert_eq!(js_str(Some(&serde_json::json!(350))), "350");
    }
}
