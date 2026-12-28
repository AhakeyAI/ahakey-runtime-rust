//! An explicit four-mode desktop takeover. The accepted request is the backup.
use super::routes::{TRANSCRIPTION_KEY, shortcut};
use crate::{
    configuration::Action,
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Key {
    pub mode: u8,
    pub action: Action,
    pub raw_binding: Vec<u8>,
    pub raw_description: Vec<u8>,
    pub route: Option<Vec<u8>>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub voice_state: u8,
    pub keys: Vec<Key>,
}
impl Snapshot {
    pub fn validate(&self) -> Result<()> {
        if self.voice_state > 4 || self.keys.len() != 4 {
            return Err(Error("VOICE_HANDOFF_INCOMPLETE"));
        }
        let k1 = self.keys[0].route.is_some();
        for (mode, key) in self.keys.iter().enumerate() {
            if key.mode as usize != mode
                || key.raw_binding.len() != 100
                || key.raw_description.len() > 20
                || key.route.is_some() != k1
                || key.route.as_ref().is_some_and(|r| r.len() != 102)
                || 11 + key.raw_binding[1] as usize + key.raw_description.len() > 64
            {
                return Err(Error("VOICE_HANDOFF_INCOMPLETE"));
            }
            key.action.validate_key(0)?;
        }
        Ok(())
    }
    pub fn desktop(&self) -> Self {
        let mut next = self.clone();
        next.voice_state = 3;
        for key in &mut next.keys {
            key.action = shortcut(TRANSCRIPTION_KEY);
            key.raw_binding = vec![0; 100];
            key.raw_binding[..3].copy_from_slice(&[0x73, 1, TRANSCRIPTION_KEY]);
            if key.route.is_some() {
                let mut route = vec![0; 102];
                route[..5].copy_from_slice(&[0, 3, 0x73, 1, TRANSCRIPTION_KEY]);
                key.route = Some(route);
            }
        }
        next
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Choice {
    Local,
    Cloud,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preview {
    pub device_id: String,
    pub connection_id: String,
    pub baseline: Snapshot,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edit {
    pub operation_id: String,
    pub device_id: String,
    pub connection_id: String,
    pub baseline: Snapshot,
    pub input_device_id: String,
    pub choice: Choice,
    pub confirmed: bool,
}
impl Edit {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error("CONFIRMATION_REQUIRED"));
        }
        if [
            &self.operation_id,
            &self.device_id,
            &self.connection_id,
            &self.input_device_id,
        ]
        .iter()
        .any(|id| id.is_empty() || id.len() > 256)
        {
            return Err(Error("INVALID_PARAMS"));
        }
        self.baseline.validate()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub before: Snapshot,
    pub choice: Choice,
    pub phase: String,
    pub host_prepared: bool,
    pub verified_connection_id: Option<String>,
    pub recovered: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Prepare {
        #[serde(rename = "deviceId")]
        device_id: String,
    },
    Apply {
        request: Edit,
    },
    Verify {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "connectionId")]
        connection_id: String,
    },
}
