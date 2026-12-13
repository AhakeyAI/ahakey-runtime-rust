use crate::error::Result;
use async_trait::async_trait;

#[async_trait]
pub(super) trait CommandTransport: Send {
    fn observe_identity(&mut self, _identity: crate::ahakey::information::FirmwareIdentity) {}
    fn observe_readback(
        &mut self,
        _target: &crate::configuration::ReadTarget,
        _support: crate::ahakey::information::Observation,
    ) {
    }

    /// Legacy transports have only the ordinary key projection. ModelX1
    /// negotiates K1 on this connection before returning a dedicated route.
    async fn read_voice_route(&mut self, _mode: u8) -> Result<Option<super::k1::Route>> {
        Ok(None)
    }

    async fn read_legacy_voice_state(&mut self) -> Result<Option<u8>> {
        Ok(None)
    }

    async fn query(&mut self, command: &[u8]) -> Result<Vec<u8>>;
}
