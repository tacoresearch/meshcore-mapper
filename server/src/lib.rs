//! meshcore-mapper: log a MeshCore mesh from a companion radio (USB serial or Bluetooth LE),
//! store everything in SQLite, and serve the map, chat and telemetry web app.
//!
//! A Rust port of the Python reference implementation, keeping its database format, JSON API,
//! authentication and radio behaviour.

pub mod auth;
pub mod backup;
pub mod ble;
pub mod db;
pub mod geo;
pub mod link;
pub mod listener;
pub mod logging;
pub mod packets;
pub mod protocol;
pub mod pyfmt;
pub mod report;
pub mod store;
pub mod tools;
pub mod web;
