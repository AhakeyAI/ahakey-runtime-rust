//! Physical position and the action read from that position are separate facts.
use super::state::HardwareState;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AssignedAction {
    Automatic,
    Manual,
    Disabled,
    Shortcut,
    Macro,
}
impl AssignedAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Manual => "manual",
            Self::Disabled => "disabled",
            Self::Shortcut => "shortcut",
            Self::Macro => "macro",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Position {
    pub bind_type: u8,
    pub action: Vec<u8>,
}
impl Position {
    pub fn assigned_action(&self) -> Option<AssignedAction> {
        match self.bind_type {
            0 if self.action.is_empty() => Some(AssignedAction::Automatic),
            1 if self.action.is_empty() => Some(AssignedAction::Manual),
            2 if self.action.is_empty() => Some(AssignedAction::Disabled),
            3 if valid_action(&self.action) => match self.action[0] {
                0x73 => Some(AssignedAction::Shortcut),
                0x74 => Some(AssignedAction::Macro),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Native SideSwitchBindingConfiguration's shared 52-byte action budget.
pub fn valid_action(bytes: &[u8]) -> bool {
    if !(3..=52).contains(&bytes.len()) || usize::from(bytes[1]) + 2 != bytes.len() {
        return false;
    }
    let valid_key = |key: u8| (4..=0xa4).contains(&key) || (0xe0..=0xe7).contains(&key);
    let mut held = std::collections::BTreeSet::new();
    match bytes[0] {
        0x73 => {
            bytes[1] <= 6
                && bytes[2..]
                    .iter()
                    .all(|&key| valid_key(key) && held.insert(key))
        }
        0x74 if bytes[1].is_multiple_of(2) => {
            for step in bytes[2..].as_chunks::<2>().0 {
                let valid = match step[0] {
                    0 => step[1] == 0,
                    1 => valid_key(step[1]) && held.insert(step[1]),
                    2 => held.remove(&step[1]),
                    3 => true,
                    4 if step[1] == 0 => {
                        held.clear();
                        true
                    }
                    _ => false,
                };
                if !valid {
                    return false;
                }
            }
            held.is_empty()
        }
        _ => false,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum BindingSource {
    Readback,
    Legacy,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Bindings {
    pub source: BindingSource,
    pub physical_position: Option<u8>,
    pub positions: [Position; 2],
}
impl Bindings {
    pub fn legacy(physical_position: Option<u8>) -> Self {
        Self {
            source: BindingSource::Legacy,
            physical_position,
            positions: [
                Position {
                    bind_type: 0,
                    action: vec![],
                },
                Position {
                    bind_type: 1,
                    action: vec![],
                },
            ],
        }
    }
    pub fn assigned_action(&self, physical_position: Option<u8>) -> Option<AssignedAction> {
        if self.physical_position != physical_position {
            return None;
        }
        self.positions
            .get(usize::from(physical_position?))?
            .assigned_action()
    }
}

/// A fresh worker result, never reconstructed from the last UI snapshot.
pub struct Reading {
    pub hardware: HardwareState,
    pub connection_id: Option<String>,
    pub bindings: Option<Bindings>,
}
impl Reading {
    pub fn assigned_action(&self) -> Option<AssignedAction> {
        self.connection_id.as_ref()?;
        self.bindings
            .as_ref()?
            .assigned_action(self.hardware.lever_position)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edit {
    pub operation_id: String,
    pub device_id: String,
    pub connection_id: String,
    pub baseline: [Position; 2],
    pub positions: [Position; 2],
}
impl Edit {
    pub fn validate(&self) -> crate::error::Result<()> {
        if self.operation_id.is_empty()
            || self.operation_id.len() > 128
            || self.device_id.is_empty()
            || self.device_id.len() > 256
            || self.connection_id.is_empty()
            || self.connection_id.len() > 128
            || self
                .baseline
                .iter()
                .any(|p| p.bind_type > 3 || (p.bind_type != 3 && !p.action.is_empty()))
            || self.baseline.iter().map(|p| p.action.len()).sum::<usize>() > 52
            || !valid_positions(&self.positions)
        {
            return Err(crate::error::Error("INVALID_PARAMS"));
        }
        Ok(())
    }
}
pub fn valid_positions(positions: &[Position; 2]) -> bool {
    positions.iter().map(|p| p.action.len()).sum::<usize>() <= 52
        && positions.iter().all(|p| p.assigned_action().is_some())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub connection_id: String,
    pub current: [Position; 2],
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub connection_id: String,
    pub positions: [Position; 2],
    pub wrote: bool,
}
