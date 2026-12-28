//! Serializable voice preferences and Studio's current-session snapshot.
use super::{function, routes, transcripts};
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preferences {
    pub enabled: bool,
    pub input_device_id: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default = "routes::default_threshold")]
    pub long_press_threshold_ms: u16,
    pub trigger: Trigger,
    pub locale: String,
    pub auto_insert: bool,
    pub on_device_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Trigger {
    Hold,
    Toggle,
    Combined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Gesture {
    ShortPress,
    LongPress,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteContext {
    pub device_id: String,
    pub connection_id: String,
    pub mode: u8,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: false,
            input_device_id: None,
            device_id: None,
            long_press_threshold_ms: routes::default_threshold(),
            trigger: Trigger::Combined,
            locale: "zh-CN".into(),
            auto_insert: false,
            on_device_only: false,
        }
    }
}

impl Preferences {
    pub fn validate(&self) -> Result<()> {
        if !routes::THRESHOLD_MS.contains(&self.long_press_threshold_ms)
            || [&self.device_id, &self.input_device_id]
                .into_iter()
                .flatten()
                .any(|id| id.is_empty() || id.len() > 128)
        {
            return Err(Error("INVALID_PARAMS"));
        }
        if self.locale.is_empty()
            || self.locale.len() > 48
            || !self
                .locale
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(Error("INVALID_PARAMS"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub available: bool,
    pub status: String,
    pub preferences: Preferences,
    pub session_id: Option<String>,
    pub text: String,
    pub error: Option<String>,
    pub microphone: String,
    pub speech: String,
    pub accessibility: bool,
    /// Advances only when the native helper reports a permission sample.
    #[serde(default)]
    pub permission_revision: u64,
    pub output: Option<String>,
    pub supported_triggers: Vec<Trigger>,
    pub press_pending: bool,
    pub gesture: Option<Gesture>,
    pub route_context: Option<RouteContext>,
    pub route_ready: bool,
    pub routes: routes::Store,
    pub applied_route: Option<routes::Applied>,
    pub fn_mapping: function::Status,
    #[serde(default)]
    pub deferred_transcripts: Vec<transcripts::Summary>,
    #[serde(default)]
    pub requires_review: bool,
    #[serde(default)]
    pub capture_phase: Option<String>,
    #[serde(default)]
    pub processing_error: Option<String>,
    #[serde(default)]
    pub supports_processed_text: bool,
}

pub struct Processing {
    pub id: String,
    pub text: String,
}

impl View {
    pub(super) fn new(preferences: Preferences) -> Self {
        let route_ready = preferences.device_id.is_none();
        Self {
            available: false,
            status: "unavailable".into(),
            preferences,
            session_id: None,
            text: String::new(),
            error: None,
            microphone: "unknown".into(),
            speech: "unknown".into(),
            accessibility: false,
            permission_revision: 0,
            output: None,
            supported_triggers: vec![Trigger::Combined, Trigger::Hold, Trigger::Toggle],
            press_pending: false,
            gesture: None,
            route_ready,
            route_context: None,
            routes: Default::default(),
            applied_route: None,
            fn_mapping: Default::default(),
            deferred_transcripts: vec![],
            requires_review: false,
            capture_phase: None,
            processing_error: None,
            supports_processed_text: false,
        }
    }

    pub(super) fn can_record(&self) -> bool {
        self.microphone == "granted" && self.speech == "granted"
    }

    pub(super) fn accepts_transcript(&self) -> bool {
        matches!(self.status.as_str(), "recording" | "finalizing")
    }

    pub(super) fn finishing(&self) -> bool {
        matches!(self.status.as_str(), "finalizing" | "processing")
    }
}
