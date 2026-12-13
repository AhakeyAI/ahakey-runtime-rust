//! Explicit key replacements; no complete configuration or lighting support required.
use crate::{
    configuration::Action,
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyBinding {
    /// Firmware key position, 0..3. Independent of the current binding's HID usage.
    pub index: u8,
    pub action: Action,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The user's editing baseline, never replaced by a newer Runtime cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<KeyBaseline>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyValue {
    pub action: Action,
    pub description: String,
}
impl KeyValue {
    pub fn read(read: &super::ConfigurationReadback, mode: u8, index: u8) -> Option<Self> {
        let key = read
            .modes
            .iter()
            .find(|m| m.mode == mode)?
            .keys
            .iter()
            .find(|key| key.role == super::ROLES[index as usize])?;
        let mut value = Self {
            action: key.action.clone()?,
            description: key.description.clone()?,
        };
        canonical_action(&mut value.action);
        Some(value)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum KeyBaseline {
    Observed {
        action: Action,
        description: String,
    },
    /// Explicit confirmation for legacy devices that cannot read the target.
    Unverified,
}
impl KeyBaseline {
    pub fn value(&self) -> Option<KeyValue> {
        match self {
            Self::Observed {
                action,
                description,
            } => Some(KeyValue {
                action: action.clone(),
                description: description.clone(),
            }),
            Self::Unverified => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyConflict {
    pub mode: u8,
    pub index: u8,
    pub current: KeyValue,
}

fn canonical_action(action: &mut Action) {
    if let Action::Shortcut { modifiers, .. } = action {
        modifiers.sort();
    }
}
fn valid_description(value: &str) -> bool {
    value.len() <= 20 && value.bytes().all(|b| (0x20..=0x7e).contains(&b)) && !value.ends_with(' ')
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeymapApply {
    pub operation_id: String,
    pub device_id: String,
    /// Obtained from configuration.get even when configuration is null.
    pub base_token: String,
    /// Firmware mode 0..3 (Studio labels these 1..4).
    pub mode: u8,
    pub keys: Vec<KeyBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<crate::voice::routes::Edit>,
}
impl KeymapApply {
    pub fn validate(&self) -> Result<()> {
        if self.operation_id.is_empty()
            || self.operation_id.len() > 128
            || self.device_id.is_empty()
            || self.device_id.len() > 256
            || self.base_token.is_empty()
            || self.base_token.len() > 128
            || self.mode > 3
            || self.keys.is_empty()
            || self.keys.len() > 4
        {
            return Err(Error("INVALID_PARAMS"));
        }
        if let Some(edit) = &self.voice {
            if self.keys.len() != 1
                || self.keys[0].index != 0
                || !matches!(self.keys[0].baseline, Some(KeyBaseline::Observed { .. }))
                || self.keys[0].description.is_none()
            {
                return Err(Error("INVALID_PARAMS"));
            }
            edit.validate(&self.keys[0].action)?;
        }
        let mut seen = BTreeSet::new();
        for key in &self.keys {
            if key.index > 3 || !seen.insert(key.index) {
                return Err(Error("INVALID_PARAMS"));
            }
            key.action.validate_key(key.index)?;
            if key
                .description
                .as_ref()
                .is_some_and(|d| !valid_description(d))
            {
                return Err(Error("INVALID_PARAMS"));
            }
            if let Some(baseline) = &key.baseline {
                if self.keys.len() != 1 || key.description.is_none() {
                    return Err(Error("INVALID_PARAMS"));
                }
                if let Some(value) = baseline.value() {
                    value.action.validate_key(key.index)?;
                    if !valid_description(&value.description) {
                        return Err(Error("INVALID_PARAMS"));
                    }
                }
            }
        }
        Ok(())
    }
    pub fn canonicalize(&mut self) {
        self.keys.sort_by_key(|k| k.index);
        for key in &mut self.keys {
            canonical_action(&mut key.action);
            if let Some(KeyBaseline::Observed { action, .. }) = &mut key.baseline {
                canonical_action(action);
            }
        }
    }
    pub fn validate_editor(&self) -> Result<()> {
        self.validate()?;
        if self.keys.len() != 1
            || self.keys[0].baseline.is_none()
            || self.keys[0].description.is_none()
        {
            return Err(Error("INVALID_PARAMS"));
        }
        Ok(())
    }
}
