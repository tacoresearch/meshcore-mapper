//! Bluetooth LE backend on BlueZ (btleplug). Runs its own small tokio runtime so the listener
//! can stay a plain synchronous loop, like the Python version (bleak on a background loop).
//!
//! The radio must already be paired and trusted (bluetoothctl). A connected MeshCore radio stops
//! advertising, so a connection BlueZ still holds (left by a process that died) is dropped first.

use std::str::FromStr;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use btleplug::api::{Central, CentralEvent, Characteristic, Manager as _, Peripheral as _, ScanFilter, WriteType};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use log::info;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::link::{BleBackend, BleEvents};
use crate::protocol::{NUS_RX, NUS_TX};

#[derive(Default)]
pub struct BtleplugBackend {
    rt: Option<Runtime>,
    peripheral: Option<Peripheral>,
    rx_char: Option<Characteristic>,
    tasks: Vec<JoinHandle<()>>,
}

impl BtleplugBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

async fn find(adapter: &Adapter, address: &str) -> Result<Option<Peripheral>> {
    for p in adapter.peripherals().await? {
        if p.address().to_string().eq_ignore_ascii_case(address) {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

async fn connect_inner(address: &str, timeout: Duration, events: BleEvents)
    -> Result<(Peripheral, Characteristic, Vec<JoinHandle<()>>)> {
    let manager = Manager::new().await?;
    let adapter = manager.adapters().await?.into_iter().next().ok_or_else(|| anyhow!("no Bluetooth adapter found"))?;
    let mut central_events = adapter.events().await?;
    let p = match find(&adapter, address).await? {
        Some(p) => p,
        None => {
            adapter.start_scan(ScanFilter::default()).await?;
            let end = tokio::time::Instant::now() + timeout;
            let found = loop {
                if let Some(p) = find(&adapter, address).await? {
                    break Some(p);
                }
                if tokio::time::Instant::now() >= end {
                    break None;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            let _ = adapter.stop_scan().await;
            found.ok_or_else(|| anyhow!("Device with address {address} was not found"))?
        }
    };
    if p.is_connected().await.unwrap_or(false) {
        // Stale connection held by BlueZ: drop it and give the radio a moment to advertise again.
        info!("dropping a stale Bluetooth connection to {}", address);
        let _ = p.disconnect().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    tokio::time::timeout(timeout, p.connect()).await.map_err(|_| anyhow!("connecting to {address} timed out"))??;
    p.discover_services().await?;
    let (rx_uuid, tx_uuid) = (Uuid::from_str(NUS_RX)?, Uuid::from_str(NUS_TX)?);
    let chars = p.characteristics();
    let rx = chars.iter().find(|c| c.uuid == rx_uuid).cloned().ok_or_else(|| anyhow!("radio has no Nordic UART RX characteristic"))?;
    let tx = chars.iter().find(|c| c.uuid == tx_uuid).cloned().ok_or_else(|| anyhow!("radio has no Nordic UART TX characteristic"))?;
    let mut notes = p.notifications().await?;
    p.subscribe(&tx).await?;
    let ev1 = events.clone();
    let t1 = tokio::spawn(async move {
        while let Some(n) = notes.next().await {
            if n.uuid == tx_uuid {
                ev1.frame(n.value);
            }
        }
        ev1.lost();
    });
    let id = p.id();
    let ev2 = events;
    let t2 = tokio::spawn(async move {
        while let Some(e) = central_events.next().await {
            if let CentralEvent::DeviceDisconnected(d) = e {
                if d == id {
                    ev2.lost();
                    break;
                }
            }
        }
    });
    Ok((p, rx, vec![t1, t2]))
}

impl BleBackend for BtleplugBackend {
    fn connect(&mut self, address: &str, timeout: Duration, events: BleEvents) -> Result<()> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name("ble-loop").enable_all().build()?;
        let r = rt.block_on(async {
            tokio::time::timeout(timeout + Duration::from_secs(15), connect_inner(address, timeout, events))
                .await
                .map_err(|_| anyhow!("timed out connecting to {address}"))?
        });
        self.rt = Some(rt);
        let (p, rx, tasks) = r?;
        self.peripheral = Some(p);
        self.rx_char = Some(rx);
        self.tasks = tasks;
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        let (Some(rt), Some(p), Some(c)) = (&self.rt, &self.peripheral, &self.rx_char) else {
            bail!("Bluetooth link not connected");
        };
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), p.write(c, data, WriteType::WithResponse))
                .await
                .map_err(|_| anyhow!("Bluetooth write timed out"))?
                .map_err(|e| anyhow!(e))
        })
    }

    fn is_connected(&mut self) -> bool {
        match (&self.rt, &self.peripheral) {
            (Some(rt), Some(p)) => rt.block_on(p.is_connected()).unwrap_or(false),
            _ => false,
        }
    }

    fn disconnect(&mut self) {
        let Some(rt) = self.rt.take() else { return };
        for t in self.tasks.drain(..) {
            t.abort();
        }
        if let Some(p) = self.peripheral.take() {
            rt.block_on(async {
                if p.is_connected().await.unwrap_or(false) {
                    let _ = tokio::time::timeout(Duration::from_secs(10), p.disconnect()).await;
                }
            });
        }
        rt.shutdown_timeout(Duration::from_secs(5));
    }
}
