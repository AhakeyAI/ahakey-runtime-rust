//! Common durable operation identity; legacy configuration records keep their JSON shape.
use crate::{configuration::Apply, configuration::keymap::KeymapApply, error::Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Mutation {
    Configuration(Apply),
    Keymap(KeymapApply),
    Patch(crate::configuration::patch::ConfigurationPatch),
    Oled(crate::oled::Upload),
    OledEdit(crate::oled::Edit),
    Lever(crate::ahakey::lever::Edit),
    VoiceInitialization(crate::voice::initialization::Edit),
    VoiceHandoff(crate::voice::handoff::Edit),
}
impl From<Apply> for Mutation {
    fn from(value: Apply) -> Self {
        Self::Configuration(value)
    }
}
impl From<KeymapApply> for Mutation {
    fn from(value: KeymapApply) -> Self {
        Self::Keymap(value)
    }
}
impl From<crate::configuration::patch::ConfigurationPatch> for Mutation {
    fn from(value: crate::configuration::patch::ConfigurationPatch) -> Self {
        Self::Patch(value)
    }
}
impl Mutation {
    /// An upload references one asset, a screen edit up to four.
    pub(crate) fn oled_assets(&self) -> Vec<(&str, &crate::oled::Target)> {
        match self {
            Self::Oled(upload) => vec![(&upload.resource_id, &upload.target)],
            Self::OledEdit(edit) => edit
                .items
                .iter()
                .map(|item| (item.resource_id.as_str(), &item.target))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn operation_id(&self) -> &str {
        match self {
            Self::Configuration(r) => &r.operation_id,
            Self::Keymap(r) => &r.operation_id,
            Self::Patch(r) => &r.operation_id,
            Self::Oled(r) => &r.operation_id,
            Self::OledEdit(r) => &r.operation_id,
            Self::Lever(r) => &r.operation_id,
            Self::VoiceInitialization(r) => &r.operation_id,
            Self::VoiceHandoff(r) => &r.operation_id,
        }
    }
    pub fn device_id(&self) -> &str {
        match self {
            Self::Configuration(r) => &r.device_id,
            Self::Keymap(r) => &r.device_id,
            Self::Patch(r) => &r.device_id,
            Self::Oled(r) => &r.device_id,
            Self::OledEdit(r) => &r.device_id,
            Self::Lever(r) => &r.device_id,
            Self::VoiceInitialization(r) => &r.device_id,
            Self::VoiceHandoff(r) => &r.device_id,
        }
    }
    pub fn base_token(&self) -> &str {
        match self {
            Self::Configuration(r) => &r.base_token,
            Self::Keymap(r) => &r.base_token,
            Self::Patch(r) => &r.base_token,
            Self::Oled(r) => &r.base_token,
            Self::OledEdit(r) => &r.base_token,
            Self::Lever(r) => &r.connection_id,
            Self::VoiceInitialization(r) => &r.connection_id,
            Self::VoiceHandoff(r) => &r.connection_id,
        }
    }
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Configuration(r) => r.validate(),
            Self::Keymap(r) => r.validate(),
            Self::Patch(r) => r.validate(),
            Self::Oled(r) => r.validate(),
            Self::OledEdit(r) => r.validate(),
            Self::Lever(r) => r.validate(),
            Self::VoiceInitialization(r) => r.validate(),
            Self::VoiceHandoff(r) => r.validate(),
        }
    }
    pub fn canonicalize(&mut self) {
        match self {
            Self::Configuration(r) => r.canonicalize(),
            Self::Keymap(r) => r.canonicalize(),
            Self::Patch(r) => r.canonicalize(),
            Self::OledEdit(r) => r.canonicalize(),
            Self::Oled(_)
            | Self::Lever(_)
            | Self::VoiceInitialization(_)
            | Self::VoiceHandoff(_) => {}
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_initialization: Option<crate::voice::initialization::Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_handoff: Option<crate::voice::handoff::Status>,
    pub operation_id: String,
    pub device_id: String,
    pub status: String,
    pub progress: f64,
    pub effect: String,
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_progress: Option<ConfigurationProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap_conflict: Option<crate::configuration::keymap::KeyConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_conflict: Option<crate::voice::routes::Conflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness_conflict: Option<crate::configuration::patch::BrightnessConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lever_conflict: Option<crate::ahakey::lever::Conflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lever_receipt: Option<crate::ahakey::lever::Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oled_conflict: Option<crate::oled::Conflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oled_receipts: Vec<crate::oled::Receipt>,
}
impl Operation {
    pub(crate) fn accepted(request: &Mutation) -> Self {
        Self {
            keymap_conflict: None,
            voice_conflict: None,
            brightness_conflict: None,
            lever_conflict: None,
            lever_receipt: None,
            oled_conflict: None,
            voice_handoff: match request {
                Mutation::VoiceHandoff(r) => Some(crate::voice::handoff::Status {
                    before: r.baseline.clone(),
                    choice: r.choice,
                    phase: "accepted".into(),
                    host_prepared: false,
                    verified_connection_id: None,
                    recovered: false,
                }),
                _ => None,
            },
            voice_initialization: match request {
                Mutation::VoiceInitialization(r) => Some(crate::voice::initialization::Status {
                    modes: r.baseline.modes.clone(),
                    verified_connection_id: None,
                    recovered: false,
                }),
                _ => None,
            },
            oled_receipts: vec![],
            operation_id: request.operation_id().to_owned(),
            device_id: request.device_id().to_owned(),
            status: "accepted".into(),
            progress: 0.0,
            effect: "none".into(),
            error_code: None,
            configuration_progress: None,
        }
    }

    pub fn terminal(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "failed" | "cancelled")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationProgress {
    pub fields_total: usize,
    pub fields_acknowledged: usize,
    pub fields_verified: usize,
    pub phase: String,
    /// Save command ACK, not proof of Flash durability across power loss.
    pub save_acknowledged: bool,
}
