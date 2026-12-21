//! Continuous discovery is independent of each device's serialized connection worker.
use crate::{
    ahakey::{device::AhaKey, x1::ModelX1},
    configuration::Configuration,
    error::{Error, Result},
    runtime::Runtime,
};
use btleplug::{
    api::{
        Central, Manager as _, Peripheral as _, RetrievePeripheralsOptions, ScanFilter,
        bleuuid::uuid_from_u16,
    },
    platform::{Adapter, Manager},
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
            scanning |= adapter
                .start_scan(ScanFilter {
                    services: vec![uuid_from_u16(0x7340)],
                })
                .await
                .is_ok();
        }
        if scanning {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        // Align the connected service snapshot with the OS pairing snapshot after the scan window.
        let mut complete = true;
        for adapter in adapters {
            if let Ok(devices) = adapter
                .retrieve_peripherals(RetrievePeripheralsOptions {
                    identifiers: None,
                    services: Some(vec![uuid_from_u16(0x7340)]),
                })
                .await
            {
                candidates.extend(devices.into_iter().map(|p| (p, adapter.clone())));
            } else {
                complete = false;
            }
        }
        let system_count = candidates.len();
        for adapter in adapters {
            if let Ok(devices) = adapter.peripherals().await {
                candidates.extend(devices.into_iter().map(|p| (p, adapter.clone())));
            }
        }
        if !scanning && candidates.is_empty() {
            return Err(Error("BLUETOOTH_UNAVAILABLE"));
        }
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut connected = Vec::new();
        for (index, (peripheral, adapter)) in candidates.into_iter().enumerate() {
            let id = format!("x1-{}", peripheral.id());
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(Some(properties)) = peripheral.properties().await else {
                if index < system_count {
                    complete = false;
                }
                continue;
            };
            let name = properties.local_name.unwrap_or_default();
            if index < system_count && name.is_empty() {
                complete = false;
            }
            let lower = name.to_lowercase();
            if !lower.starts_with("ahakey") && !lower.starts_with("vibe code") {
                continue;
            }
            if index < system_count {
                connected.push((id.clone(), name.clone()));
            }
            found.push(AhaKey {
                device_id: id,
                name,
                hardware: Box::new(ModelX1::new(peripheral, adapter)),
            });
        }
        runtime
            .pairing
            .scan(complete.then_some(connected.as_slice()), &found);
        Ok(found)
    }
    async fn stop_scan(&mut self) {
        for adapter in self.adapters.as_deref().unwrap_or_default() {
            let _ = adapter.stop_scan().await;
        }
    }
}

#[cfg(test)]
mod tests;
