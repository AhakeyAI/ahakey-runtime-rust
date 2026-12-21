use super::{ModelX1, commands::frame};
use crate::{
    ahakey::{
        hardware::Hardware,
        state::{HardwareState, X1State},
    },
    error::{Error, Result},
};
use async_trait::async_trait;
use btleplug::api::Peripheral as _;
use std::time::Duration;
#[async_trait]
impl Hardware for ModelX1 {
    fn set_read_cancellation(
        &mut self,
        signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> bool {
        self.read_cancel = signal;
        true
    }
    async fn show_ide_state(
        &mut self,
        index: Option<u8>,
        tasks: [u8; 4],
        focus: Option<usize>,
    ) -> Result<()> {
        let command = if self.multi_presentation {
            super::controls::multi_frame(tasks, focus)?
        } else if index.is_none() {
            return Ok(());
        } else if let Some(index @ 0..=8) = index {
            frame(0x90, &[index])
        } else {
            return Err(Error("INVALID_PARAMS"));
        };
        // A receipt alone does not prove the user can see the result.
        self.write_confirmed(&command).await
    }
    async fn control(
        &mut self,
        control: &crate::ahakey::controls::Control,
    ) -> Result<serde_json::Value> {
        super::controls::run(self, control).await
    }
    async fn read_voice_handoff(&mut self) -> Result<crate::voice::handoff::Snapshot> {
        super::handoff::read(self).await
    }
    fn voice_handoff_commands(
        &self,
        baseline: &crate::voice::handoff::Snapshot,
    ) -> Result<Vec<Vec<u8>>> {
        super::handoff::commands(baseline)
    }

    async fn prepare_voice_initialization(
        &mut self,
    ) -> Result<crate::voice::initialization::Preparation> {
        super::k1::initialization::prepare(self).await
    }
    fn voice_initialization_commands(
        &self,
        baseline: &crate::voice::initialization::Preparation,
    ) -> Result<Vec<Vec<u8>>> {
        super::k1::initialization::commands(baseline, 62)
    }
    async fn verify_voice_initialization(
        &mut self,
        baseline: &crate::voice::initialization::Preparation,
    ) -> Result<()> {
        super::k1::initialization::verify(self, baseline).await
    }

    fn information(&self) -> Option<crate::ahakey::information::DeviceInformation> {
        self.information.clone()
    }
    async fn refresh_information(&mut self) {
        if self.information.is_none() {
            return;
        }
        // CoreBluetooth reads the connected peripheral; never reuse scan RSSI.
        #[cfg(target_os = "macos")]
        let signal = tokio::time::timeout(Duration::from_millis(500), self.peripheral.read_rssi())
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .and_then(crate::ahakey::information::Signal::observed);
        #[cfg(not(target_os = "macos"))]
        let signal = None;
        if let Some(info) = &mut self.information {
            info.signal = signal;
        }
    }

    fn lever_command(&self, positions: &[crate::ahakey::lever::Position; 2]) -> Result<Vec<u8>> {
        if !self.information.as_ref().is_some_and(|i| {
            i.capabilities.lever_bindings == crate::ahakey::information::Observation::Supported
        }) {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        super::lever::command(positions)
    }
    async fn refresh_lever(&mut self) -> Result<crate::ahakey::lever::Reading> {
        if let Some(info) = &mut self.information {
            info.lever = None;
        }
        let (hardware, identity, bindings) = super::lever::read(self).await?;
        let info = self.information.as_mut().ok_or(Error("DEVICE_NOT_READY"))?;
        info.firmware = identity;
        info.capabilities.lever_bindings = match bindings.as_ref().map(|b| &b.source) {
            Some(crate::ahakey::lever::BindingSource::Readback) => {
                crate::ahakey::information::Observation::Supported
            }
            Some(crate::ahakey::lever::BindingSource::Legacy) => {
                crate::ahakey::information::Observation::Unsupported
            }
            None => crate::ahakey::information::Observation::Unknown,
        };
        info.lever = bindings.clone();
        Ok(crate::ahakey::lever::Reading {
            hardware,
            connection_id: Some(info.connection_id.clone()),
            bindings,
        })
    }

    async fn oled_state(&mut self) -> Result<crate::oled::State> {
        let result = super::oled::state(self).await;
        if let Some(info) = &mut self.information {
            info.capabilities.oled_resources = match &result {
                Ok(_) => crate::ahakey::information::Observation::Supported,
                Err(Error("UNSUPPORTED_CAPABILITY")) => {
                    crate::ahakey::information::Observation::Unsupported
                }
                Err(_) => crate::ahakey::information::Observation::Unknown,
            };
        }
        result
    }
    async fn upload_oled(
        &mut self,
        target: &crate::oled::Target,
        asset: &crate::oled::Prepared,
        pause: tokio::sync::watch::Receiver<bool>,
        progress: tokio::sync::mpsc::Sender<f64>,
    ) -> Result<()> {
        super::oled::upload(self, target, asset, pause, progress).await
    }
    async fn upload_oled_checked(
        &mut self,
        baseline: &crate::oled::Baseline,
        asset: &crate::oled::Prepared,
        pause: tokio::sync::watch::Receiver<bool>,
        progress: tokio::sync::mpsc::Sender<f64>,
    ) -> Result<crate::oled::Entry> {
        super::oled::upload_with_baseline(
            self,
            &baseline.entry.target,
            asset,
            pause,
            progress,
            Some(baseline),
        )
        .await
    }
    fn configuration_commands(
        &self,
        configuration: &crate::configuration::Configuration,
    ) -> Result<Vec<Vec<u8>>> {
        crate::ahakey::x1::commands::configuration_commands(configuration)
    }
    fn patch_commands(
        &self,
        request: &crate::configuration::patch::ConfigurationPatch,
    ) -> Result<Vec<Vec<u8>>> {
        crate::ahakey::x1::commands::patch_commands(request)
    }
    fn keymap_commands(
        &self,
        request: &crate::configuration::keymap::KeymapApply,
    ) -> Result<Vec<Vec<u8>>> {
        crate::ahakey::x1::commands::keymap_commands(request)
    }
    fn configuration_plan(
        &self,
        request: &crate::operation::Mutation,
    ) -> Result<Option<crate::configuration::transaction::Plan>> {
        let plan = super::commands::transaction_plan(request)?;
        // Exact legacy identity plus an explicit editor confirmation is the
        // existing no-readback compatibility path, not a cached capability grant.
        let legacy_confirmed = self.information.as_ref().is_some_and(|info| {
            info.firmware.status == crate::ahakey::information::IdentityStatus::Legacy
        }) && matches!(request, crate::operation::Mutation::Keymap(keys)
                if keys.keys.iter().all(|key| matches!(key.baseline,
                    Some(crate::configuration::keymap::KeyBaseline::Unverified))));
        let plan =
            super::k1::connection_plan(plan, self.k1_routes.or(legacy_confirmed.then_some(false)))?;
        Ok(Some(plan))
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        crate::debug::event(
            "ble.connect",
            || serde_json::json!({"deviceId":format!("x1-{}", self.peripheral.id())}),
        );
        let result = match tokio::time::timeout(Duration::from_secs(15), self.open()).await {
            Ok(result) => result,
            Err(_) => {
                eprintln!("X1 connection setup exceeded 15 seconds");
                Err(Error("DEVICE_TIMEOUT"))
            }
        };
        if result.is_err() {
            let _ = self.disconnect().await;
        }
        crate::debug::event("ble.connectResult", || {
            serde_json::json!({
                "deviceId":format!("x1-{}", self.peripheral.id()),
                "error":result.as_ref().err().map(|error| error.0),
            })
        });
        result
    }
    async fn disconnect(&mut self) -> Result<()> {
        crate::debug::event(
            "ble.disconnect",
            || serde_json::json!({"deviceId":format!("x1-{}", self.peripheral.id())}),
        );
        self.command_char = None;
        self.notifications = None;
        self.multi_presentation = false;
        self.k1_pending = None;
        self.defer_k1_read = false;
        self.k1_routes = None;
        self.information = None;
        tokio::time::timeout(Duration::from_secs(3), self.peripheral.disconnect())
            .await
            .map_err(|_| Error("DEVICE_TIMEOUT"))?
            .map_err(|_| Error("DEVICE_DISCONNECTED"))
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        let bytes = self.exchange(&frame(0, &[])).await?;
        X1State::from_bytes(&bytes)
            .map(|s| s.0)
            .ok_or(Error("DEVICE_INVALID_RESPONSE"))
    }
    async fn next_event(&mut self) -> Result<HardwareState> {
        self.notifications
            .as_mut()
            .ok_or(Error("DEVICE_NOT_READY"))?
            .next_state()
            .await
    }
    async fn read_configuration(
        &mut self,
    ) -> Result<Option<crate::configuration::ConfigurationReadback>> {
        if std::mem::take(&mut self.skip_readback_once) {
            return Ok(None);
        }
        // A recovery read defers the whole K1 batch, not just mode 0.
        self.defer_k1_read = std::mem::take(&mut self.skip_k1_probe_once);
        let result = super::readback::read_bounded(self, Duration::from_secs(45)).await;
        self.defer_k1_read = false;
        if let Some(info) = &mut self.information {
            use crate::ahakey::information::Observation;
            info.capabilities.configuration_readback = match &result {
                Ok(Some(_)) => Observation::Supported,
                Ok(None) | Err(Error("UNSUPPORTED_CONFIGURATION")) => Observation::Unsupported,
                Err(_) => Observation::Unknown,
            };
            info.capabilities.k1_routes = match self.k1_routes {
                Some(true) => Observation::Supported,
                Some(false) => Observation::Unsupported,
                None => Observation::Unknown,
            };
        }
        match &result {
            Err(error)
                if matches!(
                    error.0,
                    "UNSUPPORTED_CONFIGURATION" | "CONFIGURATION_CHANGED" | "READ_CANCELLED"
                ) => {}
            Err(_) => {
                let _ = self.disconnect().await;
            }
            _ => {}
        }
        result
    }
    async fn read_selected_configuration(
        &mut self,
        selection: &crate::configuration::ReadSelection,
    ) -> Result<Option<crate::configuration::ConfigurationReadback>> {
        self.defer_k1_read = selection.0.iter().any(|target| {
            matches!(
                target,
                crate::configuration::ReadTarget::Key { index: 0, .. }
            )
        }) && std::mem::take(&mut self.skip_k1_probe_once);
        let result =
            super::readback::read_selected_bounded(self, selection, Duration::from_secs(45)).await;
        self.defer_k1_read = false;
        if result.as_ref().is_err_and(|error| {
            !matches!(
                error.0,
                "UNSUPPORTED_CONFIGURATION" | "CONFIGURATION_CHANGED" | "READ_CANCELLED"
            )
        }) {
            let _ = self.disconnect().await;
        }
        result
    }
    async fn write_confirmed(&mut self, command: &[u8]) -> Result<()> {
        let reply = self.exchange(command).await?;
        if command[2] == 0x9e
            && let Err(error) = super::k1::confirm(command, &reply, &mut self.k1_pending)
        {
            let _ = self.disconnect().await;
            return Err(error);
        }
        if command[2] == 0x85 && self.refresh().await?.brightness != Some(command[3]) {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok(())
    }
}
