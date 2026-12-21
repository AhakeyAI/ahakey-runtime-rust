//! Explicit, serialized hardware observation. Reading never sends configuration writes.
use super::{Runtime, state::Job};
use crate::{
    ahakey::hardware::Hardware,
    configuration::{ReadSelection, ReadTarget},
    error::{Error, Result},
    wire::ConfigurationRead,
};
use serde_json::json;
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

pub(super) struct ActiveRead {
    id: String,
    signal: watch::Sender<bool>,
    receiver: watch::Receiver<bool>,
}
impl ActiveRead {
    pub(super) fn new(id: String) -> Self {
        let (signal, receiver) = watch::channel(false);
        Self {
            id,
            signal,
            receiver,
        }
    }
    pub(super) fn cancelled(&self) -> bool {
        *self.signal.borrow()
    }
    pub(super) fn cancel(&self) {
        self.signal.send_replace(true);
    }
}

pub(super) struct ReadGuard {
    signal: Option<watch::Receiver<bool>>,
    cooperative: bool,
}
impl ReadGuard {
    pub(super) fn cancelled(&self) -> bool {
        self.signal.as_ref().is_some_and(|s| *s.borrow())
    }
    pub(super) async fn run<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let Some(mut signal) = self.signal.clone() else {
            return work.await;
        };
        if *signal.borrow() {
            return Err(Error("READ_CANCELLED"));
        }
        if self.cooperative {
            return work.await;
        }
        tokio::select! {
            biased;
            _=signal.changed()=>Err(Error("READ_CANCELLED")),
            result=work=>result,
        }
    }
}

impl Runtime {
    pub async fn cancel_read(&self, id: &str, request_id: &str) -> Result<bool> {
        let done = {
            let state = self.state.lock().await;
            let entry = state.devices.get(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
            let Some(read) = entry
                .active_read
                .as_ref()
                .filter(|read| read.id == request_id)
            else {
                return Ok(false);
            };
            read.cancel();
            read.signal.clone()
        };
        // Last receiver is dropped only after the worker relinquishes the reservation.
        done.closed().await;
        Ok(true)
    }
    pub(super) async fn start_read(&self, id: &str, hw: &mut dyn Hardware) -> ReadGuard {
        let signal = self.state.lock().await.devices[id]
            .active_read
            .as_ref()
            .map(|read| read.receiver.clone());
        let cooperative = signal.is_some() && hw.set_read_cancellation(signal.clone());
        ReadGuard {
            signal,
            cooperative,
        }
    }
    pub(super) async fn finish_read(&self, id: &str, hw: &mut dyn Hardware) {
        hw.set_read_cancellation(None);
        let mut state = self.state.lock().await;
        let entry = state.devices.get_mut(id).unwrap();
        entry.busy = false;
        entry.active_read = None;
    }
}

impl Runtime {
    pub async fn read_configuration(&self, id: &str) -> Result<ConfigurationRead> {
        self.begin_configuration_read(id, None).await
    }
    pub async fn read_component(&self, id: &str, target: ReadTarget) -> Result<ConfigurationRead> {
        target.validate()?;
        self.begin_configuration_read(id, Some(target)).await
    }
    async fn begin_configuration_read(
        &self,
        id: &str,
        target: Option<ReadTarget>,
    ) -> Result<ConfigurationRead> {
        let mut state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let entry = state.devices.get_mut(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        if entry.device.connection_state != "ready" {
            return Err(Error("DEVICE_NOT_READY"));
        }
        if entry.busy {
            return Err(Error("BUSY"));
        }
        entry
            .sender
            .try_send(Job::ReadConfiguration(target.clone()))
            .map_err(|_| Error("BUSY"))?;
        entry.busy = true;
        let retained = target.as_ref().and_then(|target| {
            entry.document.readback.clone().map(|mut observed| {
                ReadSelection(vec![target.clone()]).clear(&mut observed);
                observed
            })
        });
        let read = ConfigurationRead {
            request_id: Uuid::new_v4().to_string(),
            target: target.clone(),
            status: "reading".into(),
            attempt: 0,
            max_attempts: if target.is_some() { 1 } else { 3 },
            error_code: None,
        };
        entry.active_read = Some(ActiveRead::new(read.request_id.clone()));
        entry.document.read = Some(read.clone());
        // Previously known fields must not masquerade as this request's observation.
        state.invalidate_configuration(id);
        if let Some(retained) = retained {
            state.devices.get_mut(id).unwrap().document.readback = Some(retained);
        }
        Ok(read)
    }

    pub(super) async fn execute_read_configuration(
        &self,
        id: &str,
        hardware: &mut dyn Hardware,
        target: Option<ReadTarget>,
    ) {
        let guard = self.start_read(id, hardware).await;
        let attempts = if target.is_some() { 1 } else { 3 };
        let selection = target
            .as_ref()
            .map(|target| ReadSelection(vec![target.clone()]))
            .unwrap_or_else(ReadSelection::all);
        let mut reconnect = false;
        let mut failure = Error("UNSUPPORTED_CONFIGURATION");
        for attempt in 1..=attempts {
            {
                let mut state = self.state.lock().await;
                state
                    .devices
                    .get_mut(id)
                    .unwrap()
                    .document
                    .read
                    .as_mut()
                    .unwrap()
                    .attempt = attempt;
                state.emit("configuration.changed", json!({"deviceId": id}));
            }
            let result = guard
                .run(async {
                    tokio::time::timeout(
                        Duration::from_secs(if target.is_some() { 14 } else { 65 }),
                        async {
                            if reconnect {
                                self.auto_connect(id, hardware).await?;
                            }
                            let readback = if target.is_some() {
                                hardware.read_selected_configuration(&selection).await?
                            } else {
                                hardware.read_configuration().await?
                            }
                            .ok_or(Error("UNSUPPORTED_CONFIGURATION"))?;
                            let status = hardware.refresh().await?;
                            if let Some(brightness) = readback.device.brightness_percent
                                && status.brightness
                                    != (1..=100).contains(&brightness).then_some(brightness)
                            {
                                return Err(Error("CONFIGURATION_CHANGED"));
                            }
                            Ok((status, readback))
                        },
                    )
                    .await
                    .unwrap_or(Err(Error("DEVICE_TIMEOUT")))
                })
                .await;
            if guard.cancelled() || matches!(result, Err(Error("READ_CANCELLED"))) {
                if matches!(result, Err(Error("DEVICE_DISCONNECTED" | "DEVICE_TIMEOUT")))
                    || reconnect
                {
                    let _ = hardware.disconnect().await;
                    self.disconnected(id).await;
                }
                break;
            }
            self.publish_information(id, hardware.information()).await;
            match result {
                Ok((status, readback)) => {
                    // Publish status before installing the new baseline; it may invalidate the old one.
                    self.publish_hardware(id, &status, hardware.information())
                        .await;
                    let mut state = self.state.lock().await;
                    let entry = state.devices.get_mut(id).unwrap();
                    if guard.cancelled() {
                        break;
                    }
                    entry.readback_supported = true;
                    let mut observed = entry.document.readback.take().unwrap_or_default();
                    selection.merge(&mut observed, readback);
                    entry.document.configuration = observed.complete_configuration();
                    entry.document.readback = Some(observed);
                    entry.document.base_token = Uuid::new_v4().to_string();
                    let read = entry.document.read.as_mut().unwrap();
                    read.status = "completed".into();
                    read.error_code = None;
                    hardware.set_read_cancellation(None);
                    entry.busy = false;
                    entry.active_read = None;
                    state.emit("configuration.changed", json!({"deviceId": id}));
                    return;
                }
                Err(error) => {
                    failure = error;
                    if matches!(
                        failure.0,
                        "UNSUPPORTED_CONFIGURATION"
                            | "UNSUPPORTED_CAPABILITY"
                            | "BLE_PAIRING_LOST"
                            | "BLE_MANUAL_REQUIRED"
                    ) {
                        break;
                    }
                    reconnect = failure.0 != "CONFIGURATION_CHANGED";
                    if reconnect {
                        let _ = hardware.disconnect().await;
                        self.disconnected(id).await;
                    }
                }
            }
            if self.state.lock().await.stopping {
                break;
            }
            if attempt < attempts
                && guard
                    .run(async {
                        tokio::time::sleep(Duration::from_millis(300 * attempt as u64)).await;
                        Ok(())
                    })
                    .await
                    .is_err()
            {
                break;
            }
        }
        let mut state = self.state.lock().await;
        let entry = state.devices.get_mut(id).unwrap();
        let read = entry.document.read.as_mut().unwrap();
        if guard.cancelled() {
            read.status = "cancelled".into();
            read.error_code = None;
        } else {
            read.status = "failed".into();
            read.error_code = Some(failure.0.into());
        }
        hardware.set_read_cancellation(None);
        entry.active_read = None;
        entry.busy = false;
        state.emit("configuration.changed", json!({"deviceId": id}));
    }
}
