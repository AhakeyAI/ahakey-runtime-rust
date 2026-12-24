//! Continuous discovery is independent of each device's serialized connection worker.
#[cfg(windows)]
use crate::platform::ble_discovery::{connected, scan_filter};
use crate::{
    ahakey::{device::AhaKey, x1::ModelX1},
    configuration::Configuration,
    error::{Error, Result},
    runtime::Runtime,
};
use btleplug::{
    api::{Central, Manager as _, Peripheral as _},
    platform::{Adapter, Manager},
};
#[cfg(not(windows))]
use btleplug::{
    api::{RetrievePeripheralsOptions, ScanFilter, bleuuid::uuid_from_u16},
    platform::Peripheral,
};
use std::{collections::HashSet, sync::Arc, time::Duration};

#[async_trait::async_trait]
trait Scanner: Send {
    async fn scan(&mut self, runtime: &Runtime) -> Result<Vec<AhaKey>>;
    async fn stop_scan(&mut self);
}
#[derive(Default)]
struct BluetoothScanner {
    adapters: Option<Vec<Adapter>>,
}

pub async fn discover(
    runtime: Arc<Runtime>,
    selected: Option<String>,
    initialize: Option<Configuration>,
) {
    run(
        runtime,
        BluetoothScanner::default(),
        selected,
        initialize,
        Duration::from_secs(10),
        Duration::from_secs(12),
    )
    .await;
}
async fn run<S: Scanner>(
    runtime: Arc<Runtime>,
    mut scanner: S,
    selected: Option<String>,
    mut initialize: Option<Configuration>,
    interval: Duration,
    deadline: Duration,
) {
    let mut registered = HashSet::new();
    loop {
        if runtime.discovery_stopping().await {
            break;
        }
        runtime
            .publish_scan("scanning", None, selected.as_deref())
            .await;
        crate::debug::event("ble.discovery", || serde_json::json!({}));
        let mut scan_again = false;
        let result = {
            let attempt = tokio::time::timeout(deadline, scanner.scan(&runtime));
            tokio::pin!(attempt);
            loop {
                tokio::select! {
                    result = &mut attempt => break result.unwrap_or(Err(Error("BLUETOOTH_SCAN_TIMEOUT"))),
                    _ = runtime.wait_for_scan() => {
                        if runtime.discovery_stopping().await { break Err(Error("RUNTIME_STOPPING")); }
                        scan_again = true;
                    }
                }
            }
        };
        // Finish even after cancellation of an unanswered platform request.
        let _ = tokio::time::timeout(Duration::from_secs(3), scanner.stop_scan()).await;
        if runtime.discovery_stopping().await {
            break;
        }
        match result {
            Ok(mut devices) => {
                if let Some(wanted) = &selected {
                    devices.retain(|device| &device.device_id == wanted);
                }
                if devices.is_empty() {
                    crate::debug::event("ble.notFound", || serde_json::json!({}));
                }
                devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
                for device in devices {
                    let id = device.device_id.clone();
                    if registered.contains(&id) {
                        continue;
                    }
                    match runtime.register(device, initialize.clone(), false).await {
                        Ok(()) => {
                            registered.insert(id);
                            initialize = None;
                        }
                        Err(error) if error.0 == "DEVICE_ALREADY_REGISTERED" => {
                            registered.insert(id);
                        }
                        Err(error) if error.0 == "RUNTIME_STOPPING" => return,
                        Err(error) => eprintln!("Device registration: {error}"),
                    }
                }
                runtime
                    .publish_scan("waiting", None, selected.as_deref())
                    .await;
            }
            Err(error) => {
                crate::debug::event(
                    "ble.discoveryFailed",
                    || serde_json::json!({"code":error.0}),
                );
                runtime
                    .publish_scan("error", Some(error.0), selected.as_deref())
                    .await;
            }
        }
        if !scan_again {
            tokio::select! { _ = tokio::time::sleep(interval) => {}, _ = runtime.wait_for_scan() => {} }
        }
    }
}

#[cfg(not(windows))]
fn scan_filter() -> ScanFilter {
    ScanFilter {
        services: vec![uuid_from_u16(0x7340)],
    }
}

#[cfg(not(windows))]
async fn connected(adapter: &Adapter) -> btleplug::Result<Vec<(Peripheral, Option<String>)>> {
    let devices = adapter
        .retrieve_peripherals(RetrievePeripheralsOptions {
            identifiers: None,
            services: Some(vec![uuid_from_u16(0x7340)]),
        })
        .await?;
    Ok(devices.into_iter().map(|p| (p, None)).collect())
}

fn keyboard_name(advertised: Option<String>, system: Option<String>) -> Option<String> {
    system
        .into_iter()
        .chain(advertised)
        .find(|name| crate::ahakey::x1::is_keyboard_name(name))
}

#[async_trait::async_trait]
impl Scanner for BluetoothScanner {
    async fn scan(&mut self, runtime: &Runtime) -> Result<Vec<AhaKey>> {
        // CoreBluetooth owns a native event thread per adapter. Keep its handles
        // across cycles instead of creating a new manager for every scan.
        if self.adapters.is_none() {
            let manager = Manager::new()
                .await
                .map_err(|_| Error("BLUETOOTH_UNAVAILABLE"))?;
            let adapters = manager
                .adapters()
                .await
                .map_err(|_| Error("BLUETOOTH_UNAVAILABLE"))?;
            if adapters.is_empty() {
                return Err(Error("BLUETOOTH_UNAVAILABLE"));
            }
            self.adapters = Some(adapters);
        }
        let adapters = self.adapters.as_ref().unwrap();
        let mut candidates = Vec::new();
        let mut scanning = false;
        for adapter in adapters {
            scanning |= adapter.start_scan(scan_filter()).await.is_ok();
        }
        if scanning {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        // Align the connected service snapshot with the OS pairing snapshot after the scan window.
        let mut complete = true;
        for adapter in adapters {
            match connected(adapter).await {
                Ok(devices) => candidates.extend(
                    devices
                        .into_iter()
                        .map(|(p, name)| (p, adapter.clone(), name)),
                ),
                Err(error) => {
                    complete = false;
                    crate::debug::event(
                        "ble.connectedQueryFailed",
                        || serde_json::json!({"error": error.to_string()}),
                    );
                }
            }
        }
        let system_count = candidates.len();
        for adapter in adapters {
            if let Ok(devices) = adapter.peripherals().await {
                candidates.extend(devices.into_iter().map(|p| (p, adapter.clone(), None)));
            }
        }
        if !scanning && candidates.is_empty() {
            return Err(Error("BLUETOOTH_UNAVAILABLE"));
        }
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut connected = Vec::new();
        for (index, (peripheral, adapter, system_name)) in candidates.into_iter().enumerate() {
            let id = format!("x1-{}", peripheral.id());
            if !seen.insert(id.clone()) {
                continue;
            }
            let advertised = peripheral
                .properties()
                .await
                .ok()
                .flatten()
                .and_then(|p| p.local_name);
            if index < system_count
                && system_name.is_none()
                && advertised.as_deref().is_none_or(str::is_empty)
            {
                complete = false;
            }
            let Some(name) = keyboard_name(advertised, system_name) else {
                continue;
            };
            if index < system_count {
                connected.push((id.clone(), name.clone()));
            }
            found.push(AhaKey {
                device_id: id,
                name,
                hardware: Box::new(ModelX1::new(peripheral, adapter)),
            });
        }
        crate::debug::event("ble.scanResults", || {
            serde_json::json!({
                "scanStarted": scanning,
                "systemQueryComplete": complete,
                "systemKeyboards": connected.len(),
                "keyboards": found.len(),
            })
        });
        runtime
            .pairing
            .scan(complete.then_some(connected.as_slice()), &found);
        Ok(found)
    }
    async fn stop_scan(&mut self) {
        for adapter in self.adapters.as_deref().unwrap_or_default() {
            let _ = adapter.stop_scan().await;
            // WinRT's unfiltered watcher caches every nearby address. Workers
            // own their peripheral handles independently of this lookup table.
            #[cfg(windows)]
            let _ = adapter.clear_peripherals().await;
        }
    }
}

#[cfg(test)]
mod tests;
