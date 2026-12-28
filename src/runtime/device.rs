use super::{
    Runtime,
    state::{Job, State},
};
use crate::{
    ahakey::state::HardwareState,
    error::{Error, Result},
};
use serde_json::json;

impl Runtime {
    pub(super) async fn auto_connect(
        &self,
        id: &str,
        hw: &mut dyn crate::ahakey::hardware::Hardware,
    ) -> Result<HardwareState> {
        if !self.pairing.allows_auto(id) {
            return Err(Error("BLE_MANUAL_REQUIRED"));
        }
        let result = hw.connect().await;
        if matches!(result, Err(Error("BLE_PAIRING_LOST"))) {
            self.pairing.pause(id);
        }
        result
    }
    pub async fn read_lever(&self, id: &str) -> Result<crate::wire::Device> {
        self.read_lever_with_id(id, None).await
    }
    pub(crate) async fn read_lever_with_id(
        &self,
        id: &str,
        read_id: Option<String>,
    ) -> Result<crate::wire::Device> {
        let receiver = {
            let mut state = self.state.lock().await;
            if state.stopping {
                return Err(Error("RUNTIME_STOPPING"));
            }
            let entry = state.devices.get_mut(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
            if entry.device.connection_state != "ready" || !entry.desired_connected {
                return Err(Error("DEVICE_NOT_READY"));
            }
            if entry.busy {
                return Err(Error("BUSY"));
            }
            let (sender, receiver) = tokio::sync::oneshot::channel();
            entry
                .sender
                .try_send(Job::ReadLever(sender))
                .map_err(|_| Error("BUSY"))?;
            entry.active_read = read_id.map(super::readback::ActiveRead::new);
            entry.busy = true;
            receiver
        };
        let reading = tokio::time::timeout(std::time::Duration::from_secs(4), receiver)
            .await
            .map_err(|_| Error("DEVICE_TIMEOUT"))?
            .map_err(|_| Error("DEVICE_DISCONNECTED"))??;
        let state = self.state.lock().await;
        let entry = state.devices.get(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        if entry.device.connection_state != "ready"
            || entry.device.information.as_ref().map(|i| &i.connection_id)
                != reading.connection_id.as_ref()
        {
            return Err(Error("DEVICE_DISCONNECTED"));
        }
        Ok(entry.device.clone())
    }

    pub async fn connect(&self, id: &str, connected: bool) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let entry = state.devices.get_mut(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        if entry.busy {
            return Err(Error("BUSY"));
        }
        entry
            .sender
            .try_send(if connected {
                Job::Connect
            } else {
                Job::Disconnect
            })
            .map_err(|_| Error("BUSY"))?;
        entry.busy = true;
        entry.desired_connected = connected;
        state.reconcile_voice_route();
        Ok(())
    }
    /// Mirror only acknowledged frames, in physical slot order. A single-task
    /// connection has no slots even when several tool sessions are active.
    pub(super) async fn publish_presentation(&self, id: &str, slots: Option<[u8; 4]>) {
        let mut state = self.state.lock().await;
        let device = &mut state.devices.get_mut(id).unwrap().device;
        if device.connection_state == "ready" && device.presentation_slots != slots {
            device.presentation_slots = slots;
            let updated = json!(device);
            state.emit("device.changed", updated);
        }
    }

    pub(super) async fn publish_hardware(
        &self,
        id: &str,
        hardware: &HardwareState,
        information: Option<crate::ahakey::information::DeviceInformation>,
    ) {
        self.state
            .lock()
            .await
            .publish_hardware(id, hardware, information);
    }
    pub(super) async fn publish_information(
        &self,
        id: &str,
        information: Option<crate::ahakey::information::DeviceInformation>,
    ) {
        let mut state = self.state.lock().await;
        let entry = state.devices.get_mut(id).unwrap();
        if entry.device.connection_state != "ready"
            || entry.device.information.as_ref().map(|i| &i.connection_id)
                != information.as_ref().map(|i| &i.connection_id)
            || entry.device.information == information
        {
            return;
        }
        entry.device.information = information;
        let device = entry.device.clone();
        state.reconcile_voice_route();
        state.emit("device.changed", json!(device));
    }

    pub(super) async fn disconnected(&self, id: &str) {
        let mut state = self.state.lock().await;
        let entry = state.devices.get_mut(id).unwrap();
        let changed = entry.device.connection_state != "disconnected"
            || entry.document.configuration.is_some()
            || entry.document.readback.is_some();
        entry.device.clear("disconnected");
        entry.pending_ide = None;
        entry.lighting_supported = false;
        entry.readback_supported = false;
        let device = entry.device.clone();
        state.reconcile_voice_route();
        if changed {
            if state.hooks.preferences.device_id.as_deref() == Some(id) {
                state.resume_hooks = state.hooks.preferences.enabled;
                state.hooks.deactivate();
                let view = json!(state.hooks);
                state.emit("hooks.changed", view);
            }
            state.invalidate(id);
            state.emit("device.changed", json!(device));
        }
    }
    pub(super) async fn set_connecting(&self, id: &str) {
        let mut state = self.state.lock().await;
        let entry = state.devices.get_mut(id).unwrap();
        entry.device.clear("connecting");
        entry.readback_supported = false;
        let device = entry.device.clone();
        state.reconcile_voice_route();
        state.emit("device.changed", json!(device));
    }
}

impl State {
    pub(super) fn publish_hardware(
        &mut self,
        id: &str,
        hardware: &HardwareState,
        information: Option<crate::ahakey::information::DeviceInformation>,
    ) {
        crate::debug::event("device.state", || {
            json!({
                "deviceId":id, "workMode":hardware.work_mode, "lightMode":hardware.light_mode,
                "battery":hardware.battery, "leverPosition":hardware.lever_position, "brightness":hardware.brightness,
            })
        });
        let entry = self.devices.get_mut(id).unwrap();
        let old = entry.device.clone();
        entry.device.connection_state = "ready".into();
        entry.device.manual_connection_required = None;
        entry.device.battery_percent = hardware.battery;
        entry.device.work_mode = Some(hardware.work_mode);
        entry.device.light_mode = (hardware.light_mode <= 16).then_some(hardware.light_mode);
        entry.device.lever_position = hardware.lever_position;
        entry.device.lever = information
            .as_ref()
            .and_then(|i| i.lever.as_ref())
            .and_then(|bindings| bindings.assigned_action(hardware.lever_position))
            .map(|action| action.as_str().to_owned());
        entry.device.information = information;
        entry.lighting_supported = hardware.brightness.is_some();
        let device = entry.device.clone();
        if old.connection_state == "ready"
            && old.work_mode != device.work_mode
            && self.hooks.preferences.device_id.as_deref() == Some(id)
        {
            self.hooks.deactivate();
            let view = json!(self.hooks);
            self.emit("hooks.changed", view);
        }
        let entry = self.devices.get_mut(id).unwrap();
        let known_brightness = entry
            .document
            .configuration
            .as_ref()
            .map(|config| config.device.brightness_percent)
            .or_else(|| {
                entry
                    .document
                    .readback
                    .as_ref()
                    .and_then(|readback| readback.device.brightness_percent)
            });
        let external_change = known_brightness.is_some_and(|brightness| {
            (1..=100).contains(&brightness).then_some(brightness) != hardware.brightness
        });
        if external_change {
            self.invalidate(id);
        }
        self.reconcile_voice_route();
        self.restore_features();
        if old != device {
            self.emit("device.changed", json!(device));
        }
    }
}
