//! Facts observed on one device connection. Never persist these as configuration authority.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Observation {
    #[default]
    Unknown,
    Supported,
    Unsupported,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCapabilities {
    pub configuration_readback: Observation,
    pub k1_routes: Observation,
    #[serde(default)]
    pub consumer_routes: Observation,
    pub oled_resources: Observation,
    #[serde(default)]
    pub lever_bindings: Observation,
    /// Per-component query support, established on this connection only.
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, Observation>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum IdentityStatus {
    #[default]
    Unread,
    Reported,
    Legacy,
    Invalid,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareIdentity {
    pub status: IdentityStatus,
    pub catalog_key: Option<String>,
    pub version: Option<String>,
    pub hardware_revision: Option<String>,
    pub protocol_profile: Option<String>,
}
impl FirmwareIdentity {
    /// Same display contract as native e25e23f FirmwareIdentityDisplay. A key
    /// identifies a protocol, not the hash or signature of the running image.
    pub fn reported(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self {
                status: IdentityStatus::Legacy,
                ..Self::default()
            };
        }
        if bytes.len() > 128 || !bytes.iter().all(|b| (0x21..=0x7e).contains(b)) {
            return Self {
                status: IdentityStatus::Invalid,
                ..Self::default()
            };
        }
        let key = std::str::from_utf8(bytes).unwrap();
        let parts: Vec<_> = key.split('-').collect();
        let numeric = |s: &str, prefix: &str| {
            s.strip_prefix(prefix).is_some_and(|n| {
                !n.is_empty() && n.len() <= 8 && n.bytes().all(|b| b.is_ascii_digit())
            })
        };
        let version = |s: &str| {
            let segments: Vec<_> = s.split('.').collect();
            segments.len() == 3
                && segments.iter().all(|n| {
                    !n.is_empty()
                        && n.bytes().all(|b| b.is_ascii_digit())
                        && n.parse::<i64>().is_ok()
                })
        };
        let structured = key.len() <= 64
            && parts.len() == 6
            && parts[0] == "x1"
            && parts[1] == "c582"
            && numeric(parts[2], "hw")
            && numeric(parts[3], "p")
            && version(parts[4])
            && numeric(parts[5], "r");
        Self {
            status: IdentityStatus::Reported,
            catalog_key: Some(key.into()),
            version: if parts.len() >= 2
                && version(parts[parts.len() - 2])
                && numeric(parts[parts.len() - 1], "r")
            {
                Some(format!(
                    "{}-{}",
                    parts[parts.len() - 2],
                    parts[parts.len() - 1]
                ))
            } else {
                None
            },
            hardware_revision: structured.then(|| parts[2].to_uppercase()),
            protocol_profile: structured.then(|| parts[3].into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Signal {
    pub dbm: i16,
    pub observed_at_ms: u64,
}
impl Signal {
    pub fn observed(dbm: i16) -> Option<Self> {
        // 127 is the HCI unavailable sentinel; positive values are not RSSI.
        (-127..=0).contains(&dbm).then(|| Self {
            dbm,
            observed_at_ms: now_ms(),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInformation {
    pub connection_id: String,
    pub firmware: FirmwareIdentity,
    pub capabilities: DeviceCapabilities,
    pub signal: Option<Signal>,
    #[serde(default)]
    pub lever: Option<super::lever::Bindings>,
}
impl DeviceInformation {
    pub fn new(connection_id: String) -> Self {
        Self {
            connection_id,
            firmware: FirmwareIdentity::default(),
            capabilities: DeviceCapabilities::default(),
            signal: None,
            lever: None,
        }
    }
}
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_identity_vectors_distinguish_hw1_hw2_and_unknown_formats() {
        for hw in ["hw1", "hw2"] {
            let key = format!("x1-c582-{hw}-p1-1.0.1-r001");
            let info = FirmwareIdentity::reported(key.as_bytes());
            assert_eq!(info.catalog_key.as_deref(), Some(key.as_str()));
            assert_eq!(info.version.as_deref(), Some("1.0.1-r001"));
            assert_eq!(info.hardware_revision, Some(hw.to_uppercase()));
            assert_eq!(info.protocol_profile.as_deref(), Some("p1"));
        }
        for key in [
            "future-device-contract",
            "something-hw2",
            "x1-c582-hw2-p1-1.0.1",
            "1.0.1-r001",
        ] {
            let info = FirmwareIdentity::reported(key.as_bytes());
            assert_eq!(info.catalog_key.as_deref(), Some(key));
            assert!(info.hardware_revision.is_none());
        }
        for key in [
            "a b".to_owned(),
            "a\nb".into(),
            "中文".into(),
            "x".repeat(129),
        ] {
            let info = FirmwareIdentity::reported(key.as_bytes());
            assert_eq!(info.status, IdentityStatus::Invalid);
            assert!(info.catalog_key.is_none());
        }
        assert_eq!(
            FirmwareIdentity::reported(b"").status,
            IdentityStatus::Legacy
        );
    }
    #[test]
    fn a_reported_catalog_never_implies_query_support_and_new_connections_start_unknown() {
        let mut first = DeviceInformation::new("connection-a".into());
        first.firmware = FirmwareIdentity::reported(b"x1-c582-hw2-p1-1.0.1-r001");
        assert_eq!(first.capabilities, DeviceCapabilities::default());
        first.capabilities.k1_routes = Observation::Supported;
        first.signal = Signal::observed(-48);
        let second = DeviceInformation::new("connection-b".into());
        assert_eq!(second.firmware.status, IdentityStatus::Unread);
        assert_eq!(second.capabilities.k1_routes, Observation::Unknown);
        assert!(second.signal.is_none());
        for invalid in [127, 1, -128] {
            assert!(Signal::observed(invalid).is_none());
        }
    }
}
