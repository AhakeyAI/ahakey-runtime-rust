use super::state::HardwareState;
use crate::configuration::{Configuration, ConfigurationReadback};
use crate::error::Result;
use async_trait::async_trait;

/// Called exclusively by one device worker: there is never more than one ACK in flight.
#[async_trait]
pub trait Hardware: Send {
    /// Stream transports with unnumbered replies must finish the current command
    /// before stopping a read. Other models may drop the pending read future.
    fn set_read_cancellation(
        &mut self,
        _signal: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> bool {
        false
    }
    async fn show_ide_state(
        &mut self,
        _index: Option<u8>,
        _tasks: [u8; 4],
        _focus: Option<usize>,
    ) -> Result<()> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    async fn control(&mut self, _control: &super::controls::Control) -> Result<serde_json::Value> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    async fn read_voice_handoff(&mut self) -> Result<crate::voice::handoff::Snapshot> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    fn voice_handoff_commands(
        &self,
        _baseline: &crate::voice::handoff::Snapshot,
    ) -> Result<Vec<Vec<u8>>> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }

    async fn prepare_voice_initialization(
        &mut self,
    ) -> Result<crate::voice::initialization::Preparation> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    fn voice_initialization_commands(
        &self,
        _baseline: &crate::voice::initialization::Preparation,
    ) -> Result<Vec<Vec<u8>>> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    async fn verify_voice_initialization(
        &mut self,
        _baseline: &crate::voice::initialization::Preparation,
    ) -> Result<()> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }

    /// Current-connection facts only; None for adapters without this contract.
    fn information(&self) -> Option<super::information::DeviceInformation> {
        None
    }
    /// Optional telemetry sampling, serialized with all other hardware access.
    async fn refresh_information(&mut self) {}

    /// Read physical position and assigned action from the current session.
    /// The default observes position only and never grants automatic approval.
    fn lever_command(&self, _positions: &[super::lever::Position; 2]) -> Result<Vec<u8>> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    async fn refresh_lever(&mut self) -> Result<super::lever::Reading> {
        Ok(super::lever::Reading {
            hardware: self.refresh().await?,
            connection_id: None,
            bindings: None,
        })
    }

    async fn oled_state(&mut self) -> Result<crate::oled::State> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    async fn upload_oled(
        &mut self,
        _target: &crate::oled::Target,
        _asset: &crate::oled::Prepared,
        _pause: tokio::sync::watch::Receiver<bool>,
        _progress: tokio::sync::mpsc::Sender<f64>,
    ) -> Result<()> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    /// Recheck the frozen target immediately before BEGIN, then verify the commit.
    /// OLED_CONFLICT and RESOURCE_RECOVERY_PENDING must be returned before writes.
    async fn upload_oled_checked(
        &mut self,
        _baseline: &crate::oled::Baseline,
        _asset: &crate::oled::Prepared,
        _pause: tokio::sync::watch::Receiver<bool>,
        _progress: tokio::sync::mpsc::Sender<f64>,
    ) -> Result<crate::oled::Entry> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    /// Encoding belongs to the concrete model, never to the IPC or runtime scheduler.
    fn configuration_commands(&self, configuration: &Configuration) -> Result<Vec<Vec<u8>>>;
    fn patch_commands(
        &self,
        _request: &crate::configuration::patch::ConfigurationPatch,
    ) -> Result<Vec<Vec<u8>>> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    fn keymap_commands(
        &self,
        _request: &crate::configuration::keymap::KeymapApply,
    ) -> Result<Vec<Vec<u8>>> {
        Err(crate::error::Error("UNSUPPORTED_CAPABILITY"))
    }
    /// Opt-in logical-field boundaries; unsupported models keep their existing atomic command path.
    fn configuration_plan(
        &self,
        _request: &crate::operation::Mutation,
    ) -> Result<Option<crate::configuration::transaction::Plan>> {
        Ok(None)
    }
    async fn connect(&mut self) -> Result<HardwareState>;
    async fn disconnect(&mut self) -> Result<()>;
    async fn refresh(&mut self) -> Result<HardwareState>;
    /// Read all observable configuration fields. None means unsupported.
    /// The worker serializes this with writes; missing fields remain unknown.
    async fn read_configuration(&mut self) -> Result<Option<ConfigurationReadback>> {
        Ok(None)
    }
    /// Models with targeted queries override this. Existing models preserve their
    /// full read path, but only requested fields become evidence for this read.
    async fn read_selected_configuration(
        &mut self,
        selection: &crate::configuration::ReadSelection,
    ) -> Result<Option<ConfigurationReadback>> {
        Ok(self
            .read_configuration()
            .await?
            .map(|read| selection.project(read)))
    }
    fn selected_readback_support(
        &self,
        selection: &crate::configuration::ReadSelection,
    ) -> super::information::Observation {
        use super::information::Observation;
        let Some(info) = self.information() else {
            return Observation::Unknown;
        };
        let states = selection
            .0
            .iter()
            .map(|target| info.capabilities.fields.get(&target.capability_key()));
        if states
            .clone()
            .all(|status| status == Some(&Observation::Unsupported))
        {
            Observation::Unsupported
        } else if states
            .clone()
            .all(|status| status == Some(&Observation::Supported))
        {
            Observation::Supported
        } else {
            Observation::Unknown
        }
    }
    /// Wait for a device notification; must be cancellation-safe when a control job arrives.
    /// Static simulators may remain pending. Connected devices must also report link loss.
    async fn next_event(&mut self) -> Result<HardwareState> {
        std::future::pending().await
    }
    async fn write_confirmed(&mut self, command: &[u8]) -> Result<()>;
}
