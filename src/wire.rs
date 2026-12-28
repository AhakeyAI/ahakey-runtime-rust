use crate::configuration::{Configuration, ConfigurationReadback};
use serde::{Deserialize, Serialize};

/// Methods advertised by the authenticated v1 handshake, in wire order.
pub use crate::ipc::METHODS;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub device_id: String,
    pub name: String,
    pub connection_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_connection_required: Option<bool>,
    pub battery_percent: Option<u8>,
    pub work_mode: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_mode: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation_slots: Option<[u8; 4]>,
    pub lever: Option<String>,
    #[serde(default)]
    pub lever_position: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub information: Option<crate::ahakey::information::DeviceInformation>,
}
impl Device {
    pub fn disconnected(device_id: String, name: String) -> Self {
        Self {
            device_id,
            name,
            connection_state: "disconnected".into(),
            manual_connection_required: None,
            battery_percent: None,
            work_mode: None,
            light_mode: None,
            presentation_slots: None,
            lever: None,
            lever_position: None,
            information: None,
        }
    }
    pub fn clear(&mut self, state: &str) {
        self.connection_state = state.into();
        self.manual_connection_required = None;
        self.battery_percent = None;
        self.work_mode = None;
        self.light_mode = None;
        self.presentation_slots = None;
        self.lever = None;
        self.lever_position = None;
        self.information = None;
    }
}

pub use crate::operation::Operation;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationDocument {
    pub device_id: String,
    pub base_token: String,
    pub configuration: Option<Configuration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readback: Option<ConfigurationReadback>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<ConfigurationRead>,
}

/// Volatile read task: survives Studio disconnects, but never resumes across Runtime restart.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationRead {
    #[serde(default)]
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::configuration::ReadTarget>,
    pub status: String,
    pub attempt: u8,
    pub max_attempts: u8,
    pub error_code: Option<String>,
}
