//! The input helper owns the OS mapping; Runtime only selects the currently
//! confirmed route. A reply is useful only for the latest request identity.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    pub command: &'static str,
    pub request_id: String,
    pub input_device_id: Option<String>,
}
impl Command {
    pub fn shutdown() -> Self {
        Self {
            command: "shutdown",
            ..Self::new(None)
        }
    }
    pub fn new(input_device_id: Option<String>) -> Self {
        Self {
            command: "fnMapping",
            request_id: Uuid::new_v4().to_string(),
            input_device_id,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Status {
    pub request_id: String,
    pub input_device_id: Option<String>,
    pub status: String,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            request_id: String::new(),
            input_device_id: None,
            status: "unavailable".into(),
        }
    }
}
