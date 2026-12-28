//! Establish one hardware session and publish its baseline atomically.
use super::Runtime;
use crate::{
    ahakey::{hardware::Hardware, state::HardwareState},
    configuration::{Configuration, ConfigurationReadback},
    error::{Error, Result},
};
use serde_json::json;
use uuid::Uuid;

/// Readback may span several packets. Compare it to the most recent notification.
pub(super) async fn refresh_after_read(
    hardware: &mut dyn Hardware,
    readback: &ConfigurationReadback,
) -> Result<HardwareState> {
    let status = hardware.refresh().await?;
    if let Some(brightness) = readback.device.brightness_percent
        && status.brightness != (1..=100).contains(&brightness).then_some(brightness)
    {
        return Err(Error("CONFIGURATION_CHANGED"));
    }
    Ok(status)
}

impl Runtime {
    pub(super) async fn open_connection(
        &self,
        id: &str,
        hardware: &mut dyn Hardware,
        recover_oled: bool,
        seed_mock: bool,
    ) -> Result<bool> {
        self.set_connecting(id).await;
        let mut status = hardware.connect().await?;
        if recover_oled
            && hardware
                .oled_state()
                .await?
                .entries
                .iter()
                .any(|entry| entry.write_state == "writing")
        {
            return Err(Error("RESOURCE_RECOVERY_PENDING"));
        }
        let readback = match hardware.read_configuration().await {
            Ok(readback) => readback,
            Err(error)
                if matches!(
                    error.0,
                    "UNSUPPORTED_CONFIGURATION" | "CONFIGURATION_CHANGED"
                ) =>
            {
                eprintln!("Device {id} configuration readback: {error}");
                None
            }
            Err(error) => return Err(error),
        };
        if let Some(observed) = &readback {
            status = refresh_after_read(hardware, observed).await?;
        }

        // Automatic connection does not hold a job reservation. A queued disconnect
        // or shutdown owns teardown and must not be preceded by a transient ready event.
        let information = hardware.information();
        let mut state = self.state.lock().await;
        if state.stopping || !state.devices[id].desired_connected {
            return Ok(false);
        }
        let entry = state.devices.get_mut(id).unwrap();
        // Retire the old request, including failed/cancelled reads. An automatic
        // baseline belongs to this connection, never to an earlier explicit read.
        let had_read = entry.document.read.take().is_some();
        entry.readback_supported = readback.is_some();
        if readback.is_some() || had_read {
            entry.document.configuration = readback
                .as_ref()
                .and_then(ConfigurationReadback::complete_configuration);
            entry.document.readback = readback;
            entry.document.base_token = Uuid::new_v4().to_string();
            state.emit("configuration.changed", json!({"deviceId":id}));
        }
        state.publish_hardware(id, &status, information);
        if seed_mock {
            state.devices.get_mut(id).unwrap().document.configuration =
                Some(Configuration::mock_defaults());
            state.emit("configuration.changed", json!({"deviceId":id}));
        }
        Ok(true)
    }

    pub(super) async fn connection_failed(
        &self,
        id: &str,
        hardware: &mut dyn Hardware,
        error: Error,
    ) {
        if error.0 == "BLE_PAIRING_LOST" {
            self.pairing.pause(id);
        }
        eprintln!("Device {id}: {error}");
        let _ = hardware.disconnect().await;
        self.disconnected(id).await;
    }
}
