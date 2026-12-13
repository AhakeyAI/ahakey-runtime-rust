//! Explicit firmware bootstrap, separate from adoption of existing host routes.
use crate::{
    configuration::Action,
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreStatus {
    pub handled: bool,
    pub state: RestoreState,
    pub attempt: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RestoreState {
    Never,
    InProgress,
    Incomplete,
    Complete,
    StorageUnavailable,
    Unsupported,
}
impl RestoreStatus {
    pub fn require_initialization(&self) -> Result<()> {
        match self.state {
            RestoreState::Never | RestoreState::Complete => {
                Err(Error("VOICE_INITIALIZATION_NOT_NEEDED"))
            }
            RestoreState::InProgress | RestoreState::Incomplete => {
                Err(Error("VOICE_RESTORE_UNFINISHED"))
            }
            RestoreState::Unsupported => Err(Error("UNSUPPORTED_CAPABILITY")),
            RestoreState::StorageUnavailable if !self.handled && self.attempt == 0 => Ok(()),
            _ => Err(Error("VOICE_RECORD_STATE_UNSAFE")),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mode {
    pub mode: u8,
    pub action: Action,
    pub record: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preparation {
    pub restore: RestoreStatus,
    pub voice_state: u8,
    pub modes: Vec<Mode>,
}
impl Preparation {
    pub fn validate(&self) -> Result<()> {
        self.restore.require_initialization()?;
        if self.voice_state > 4 || self.modes.len() != 4 {
            return Err(Error("INVALID_PARAMS"));
        }
        for (index, mode) in self.modes.iter().enumerate() {
            if mode.mode as usize != index || mode.record.len() != 102 {
                return Err(Error("INVALID_PARAMS"));
            }
            mode.action.validate_key(0)?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preview {
    pub device_id: String,
    pub connection_id: String,
    pub baseline: Preparation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edit {
    pub operation_id: String,
    pub device_id: String,
    pub connection_id: String,
    pub baseline: Preparation,
    pub confirmed: bool,
}
impl Edit {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error("CONFIRMATION_REQUIRED"));
        }
        if self.operation_id.is_empty()
            || self.operation_id.len() > 128
            || self.device_id.is_empty()
            || self.connection_id.is_empty()
        {
            return Err(Error("INVALID_PARAMS"));
        }
        self.baseline.validate()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub modes: Vec<Mode>,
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
    Initialize {
        request: Edit,
    },
    Verify {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "connectionId")]
        connection_id: String,
    },
}
