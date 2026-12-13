//! Firmware identity is diagnostic data; typed queries establish protocol support.
use super::{
    commands::{frame, valid_frame},
    transport::CommandTransport,
};
use crate::error::{Error, Result};

pub(super) async fn observe(
    io: &mut impl CommandTransport,
) -> Result<crate::ahakey::information::FirmwareIdentity> {
    let response = io.query(&frame(0x9f, &[])).await?;
    if !valid_frame(&response) || response.len() < 6 || response[2..4] != [0x9f, 0] {
        return Err(Error("DEVICE_INVALID_RESPONSE"));
    }
    let identity =
        crate::ahakey::information::FirmwareIdentity::reported(&response[4..response.len() - 2]);
    io.observe_identity(identity.clone());
    crate::debug::event("ble.catalog", || serde_json::json!({"catalog": identity}));
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ahakey::information::{FirmwareIdentity, IdentityStatus};
    struct Probe {
        reply: Vec<u8>,
        observed: Option<FirmwareIdentity>,
    }
    #[async_trait::async_trait]
    impl CommandTransport for Probe {
        async fn query(&mut self, request: &[u8]) -> Result<Vec<u8>> {
            assert_eq!(request, frame(0x9f, &[]));
            Ok(self.reply.clone())
        }
        fn observe_identity(&mut self, identity: FirmwareIdentity) {
            self.observed = Some(identity);
        }
    }
    #[tokio::test]
    async fn only_framed_identity_reads_update_connection_facts() {
        for (payload, expected) in [
            (
                b"\0x1-c582-hw2-p1-1.0.1-r001".as_slice(),
                IdentityStatus::Reported,
            ),
            (b"\0", IdentityStatus::Legacy),
            (b"\0bad identity", IdentityStatus::Invalid),
        ] {
            let mut io = Probe {
                reply: frame(0x9f, payload),
                observed: None,
            };
            observe(&mut io).await.unwrap();
            assert_eq!(io.observed.unwrap().status, expected);
        }
        for reply in [
            frame(0x9f, b"\x01x1-c582-hw2-p1-1.0.1-r001"),
            frame(0x88, b"\0identity"),
            vec![0xaa, 0xbb, 0x9f, 0],
        ] {
            let mut io = Probe {
                reply,
                observed: None,
            };
            assert_eq!(
                observe(&mut io).await.unwrap_err().0,
                "DEVICE_INVALID_RESPONSE"
            );
            assert!(io.observed.is_none());
        }
    }
}
