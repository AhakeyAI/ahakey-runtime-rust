//! Volatile voice sessions. Audio stays in the native process; transcripts never enter the journal.
#[cfg(test)]
mod cloud_tests;
pub mod function;
pub mod handoff;
pub mod initialization;
pub mod native;
mod press;
pub mod routes;
pub mod setup;
pub mod transcripts;
use crate::error::{Error, Result};
pub(crate) use press::Deadline;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preferences {
    pub enabled: bool,
    pub input_device_id: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default = "default_threshold")]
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
fn default_threshold() -> u16 {
    500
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
            long_press_threshold_ms: default_threshold(),
            trigger: Trigger::Combined,
            locale: "zh-CN".into(),
            auto_insert: false,
            on_device_only: false,
        }
    }
}
impl Preferences {
    pub fn validate(&self) -> Result<()> {
        if !(200..=2_000).contains(&self.long_press_threshold_ms)
            || self
                .device_id
                .as_ref()
                .is_some_and(|id| id.is_empty() || id.len() > 128)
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
        if self
            .input_device_id
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 128)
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
struct Finishing {
    text: String,
    cloud: bool,
}
pub struct Controller {
    pub view: View,
    pub sender: Option<mpsc::Sender<Value>>,
    pub session_auto_insert: bool,
    pub cloud_enabled: bool,
    session_cloud: bool,
    use_configured_trigger: bool,
    pub pending_processing: Option<Processing>,
    press: press::PressGate,
    pub transcripts: transcripts::Store,
    finishing: std::collections::BTreeMap<String, Finishing>,
}
impl Controller {
    pub fn new(preferences: Preferences) -> Self {
        Self {
            session_auto_insert: false,
            cloud_enabled: false,
            session_cloud: false,
            use_configured_trigger: false,
            pending_processing: None,
            press: Default::default(),
            sender: None,
            transcripts: Default::default(),
            finishing: Default::default(),
            view: View {
                available: false,
                status: "unavailable".into(),
                preferences: preferences.clone(),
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
                route_ready: preferences.device_id.is_none(),
                route_context: None,
                routes: Default::default(),
                applied_route: None,
                fn_mapping: Default::default(),
                deferred_transcripts: vec![],
                requires_review: false,
                capture_phase: None,
                processing_error: None,
                supports_processed_text: false,
            },
        }
    }
    pub fn active(&self) -> bool {
        self.view.press_pending
            || matches!(
                self.view.status.as_str(),
                "recording" | "finalizing" | "processing" | "inserting"
            )
    }
    pub fn send(&self, command: Value) -> Result<()> {
        self.sender
            .as_ref()
            .ok_or(Error("VOICE_UNAVAILABLE"))?
            .try_send(command)
            .map_err(|_| Error("VOICE_UNAVAILABLE"))
    }
    pub fn start(&mut self) -> Result<()> {
        self.start_gesture(None)
    }
    fn start_gesture(&mut self, gesture: Option<Gesture>) -> Result<()> {
        if self.active() && !matches!(self.view.status.as_str(), "finalizing" | "processing") {
            return Err(Error("VOICE_BUSY"));
        }
        if self.view.microphone != "granted" || self.view.speech != "granted" {
            return Err(Error("VOICE_PERMISSION_REQUIRED"));
        }
        let id = Uuid::new_v4().to_string();
        self.send(
            json!({"command":"start", "sessionId":id, "locale":self.view.preferences.locale,
            "onDeviceOnly":self.view.preferences.on_device_only, "gesture":gesture,
            "autoInsert": gesture.is_some() && self.view.preferences.auto_insert}),
        )?;
        if matches!(self.view.status.as_str(), "finalizing" | "processing")
            && let Some(previous) = self.view.session_id.as_ref()
        {
            self.finishing.insert(
                previous.clone(),
                Finishing {
                    text: self.view.text.clone(),
                    cloud: self.view.status == "processing",
                },
            );
        }
        self.view.session_id = Some(id);
        self.view.requires_review = false;
        self.view.capture_phase = Some("starting".into());
        self.view.gesture = None;
        self.session_auto_insert = self.view.preferences.auto_insert;
        self.session_cloud = self.cloud_enabled
            && self.view.applied_route.as_ref().is_some_and(|route| {
                route.settings.preset == routes::Preset::AppTranscription
                    && match gesture {
                        Some(Gesture::ShortPress) => route.settings.policy.short_press_aha_type,
                        Some(Gesture::LongPress) => route.settings.policy.long_press_aha_type,
                        None => false,
                    }
            });
        self.view.processing_error = None;
        self.view.status = "recording".into();
        self.view.text.clear();
        self.view.error = None;
        self.view.output = None;
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        if self.view.status != "recording" {
            return Err(Error("VOICE_NOT_RECORDING"));
        }
        self.send(json!({"command":"stop", "sessionId":self.view.session_id}))?;
        self.view.status = "finalizing".into();
        Ok(())
    }
    pub fn reset_press(&mut self) {
        self.press.reset();
        self.view.press_pending = false;
    }
    pub fn reconcile_applied_route(&mut self, route: Option<routes::Applied>, matches: bool) {
        if self.view.applied_route != route || !matches {
            self.invalidate_press();
        }
        self.view.applied_route = route;
        if !matches {
            self.view.route_ready = false;
        }
    }
    pub fn reconcile_route(&mut self, context: Option<RouteContext>) {
        let ready = self.view.preferences.device_id.is_none() || context.is_some();
        if self.view.route_context != context || self.view.route_ready != ready {
            self.invalidate_press();
        }
        self.view.route_context = context;
        self.view.route_ready = ready;
    }
    fn invalidate_press(&mut self) {
        self.reset_press();
        // Native route changes finish held audio but preserve a tap-started
        // session and its captured output policy.
        if self.view.gesture == Some(Gesture::LongPress)
            && self.view.status == "recording"
            && let Err(error) = self.stop()
        {
            self.view.error = Some(error.0.into());
        }
    }
    pub fn reconcile_input(&mut self, input: &crate::input::InputState) -> bool {
        if self.press.retained_by(input) {
            return false;
        }
        self.invalidate_press();
        true
    }
    pub fn cancel(&mut self) -> Result<()> {
        self.reset_press();
        self.view.gesture = None;
        self.pending_processing = None;
        self.view.capture_phase = None;
        self.view.requires_review = false;
        let result = self.send(json!({"command":"cancel", "sessionId":self.view.session_id}));
        self.view.session_id = None;
        self.view.status = if self.view.available {
            "idle"
        } else {
            "unavailable"
        }
        .into();
        self.view.text.clear();
        self.view.error = None;
        self.view.output = None;
        result
    }
    pub(crate) fn deadline(&self) -> Option<Deadline> {
        self.press.deadline()
    }
    fn act(&mut self, action: press::Action) {
        self.view.press_pending = self.press.deadline().is_some();
        let result = match action {
            press::Action::Start(gesture) => self
                .start_gesture(Some(gesture))
                .map(|_| self.view.gesture = Some(gesture)),
            press::Action::Stop if self.view.status == "recording" => self.stop(),
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.reset_press();
            self.view.error = Some(error.0.into());
        }
    }
    pub(crate) fn threshold(&mut self, ticket: Deadline) -> bool {
        let action = self.press.threshold(ticket);
        if action == press::Action::None {
            return false;
        }
        self.act(action);
        true
    }
    pub fn key(&mut self, event: &crate::input::KeyEvent) -> bool {
        if !self.view.preferences.enabled
            || !self.view.route_ready
            || self
                .view
                .applied_route
                .as_ref()
                .is_some_and(|r| r.settings.preset != routes::Preset::AppTranscription)
            || event.usage != 109
            || self.view.preferences.input_device_id.as_deref() != Some(&event.input_device_id)
        {
            return false;
        }
        if event.pressed
            && (self.view.status == "inserting"
                || (self.view.status == "recording" && self.view.gesture.is_none()))
        {
            return false;
        }
        let action = if event.pressed {
            self.press.down(
                event,
                if self.view.applied_route.is_some() && !self.use_configured_trigger {
                    Trigger::Combined
                } else {
                    self.view.preferences.trigger
                },
                self.view
                    .applied_route
                    .as_ref()
                    .map(|r| r.settings.policy.long_press_threshold_ms)
                    .unwrap_or(self.view.preferences.long_press_threshold_ms),
                self.view.status == "recording",
            )
        } else {
            self.press.up(event)
        };
        self.act(action);
        true
    }
    pub fn processed(&mut self, id: &str, result: crate::cloud::Processed) {
        if self.view.session_id.as_deref() != Some(id) || self.view.status != "processing" {
            if self.finishing.get(id).is_some_and(|p| p.cloud) {
                self.finishing.remove(id);
                self.transcripts.retain(id, &result.text, None, false);
                self.refresh_transcripts();
            }
            return;
        }
        self.view.text = result.text;
        self.view.processing_error = result.failure.map(|f| f.code().into());
        self.view.status = "completed".into();
        let result = self.send(
            json!({"command":"resolve", "sessionId":id, "text":self.view.text,
            "autoInsert":self.session_auto_insert, "failure":self.view.processing_error}),
        );
        if let Err(error) = result {
            self.view.error = Some(error.0.into());
            self.retain_current(None, false);
        } else if self.session_auto_insert {
            self.view.status = "inserting".into();
        } else {
            self.retain_current(None, false);
        }
    }
    pub fn refresh_transcripts(&mut self) {
        self.view.deferred_transcripts = self.transcripts.summaries();
    }
    fn retain_current(&mut self, previous: Option<&str>, review: bool) {
        if let Some(id) = &self.view.session_id {
            self.transcripts
                .retain(id, &self.view.text, previous, review);
            self.refresh_transcripts();
        }
    }
    pub fn helper_lost(&mut self) {
        if self.active() {
            self.retain_current(None, true);
        }
        for (id, text) in std::mem::take(&mut self.finishing) {
            self.transcripts.retain(&id, &text.text, None, true);
        }
        self.transcripts.disconnect();
        self.refresh_transcripts();
    }
    pub fn native_event(&mut self, event: Value) {
        if event["type"] == "copyReceipt" {
            if let Some(id) = event["requestId"].as_str() {
                if let Some(entry) = self
                    .transcripts
                    .receipt(id, event["copied"].as_bool() == Some(true))
                    && self.view.session_id.as_deref() == Some(&entry.id)
                {
                    self.view.text = entry.text;
                    self.view.requires_review = false;
                    self.view.output = Some("copied".into());
                }
                self.refresh_transcripts();
            }
            return;
        }
        if event["type"] == "permissions" {
            self.view.permission_revision = self.view.permission_revision.wrapping_add(1);
            self.view.available = true;
            self.use_configured_trigger = event["useConfiguredTrigger"] == true;
            self.view.supports_processed_text =
                event["supportsProcessedText"].as_bool().unwrap_or(false);
            if self.view.status == "unavailable" {
                self.view.status = "idle".into();
            }
            self.view.microphone = event["microphone"].as_str().unwrap_or("unknown").into();
            self.view.speech = event["speech"].as_str().unwrap_or("unknown").into();
            self.view.accessibility = event["accessibility"].as_bool().unwrap_or(false);
            if self.active() && (self.view.microphone != "granted" || self.view.speech != "granted")
            {
                let _ = self.cancel();
                self.view.error = Some("VOICE_PERMISSION_REQUIRED".into());
            }
            return;
        }
        if self.view.session_id.is_none()
            || event["sessionId"].as_str() != self.view.session_id.as_deref()
        {
            if let Some(id) = event["sessionId"].as_str()
                && let Some(previous) = self.finishing.get_mut(id).filter(|p| !p.cloud)
            {
                match event["type"].as_str() {
                    Some("partial") => previous.text = event["text"].as_str().unwrap_or("").into(),
                    Some("final") | Some("error") => {
                        let text = event["text"].as_str().unwrap_or(&previous.text);
                        let review = event["type"] == "error"
                            || event["requiresReview"].as_bool() == Some(true);
                        self.transcripts
                            .retain(id, text, event["previousText"].as_str(), review);
                        self.finishing.remove(id);
                        self.refresh_transcripts();
                    }
                    Some("cancelled") => {
                        self.finishing.remove(id);
                    }
                    _ => {}
                }
            }
            return;
        }
        match event["type"].as_str() {
            Some("starting") | Some("started") if self.view.status == "recording" => {
                self.view.capture_phase = Some(
                    if event["type"] == "starting" {
                        "starting"
                    } else {
                        "recording"
                    }
                    .into(),
                );
            }
            Some("finalizing") if self.view.status == "recording" => {
                self.view.capture_phase = Some("finalizing".into());
                self.view.status = "finalizing".into();
            }
            Some("partial") if matches!(self.view.status.as_str(), "recording" | "finalizing") => {
                self.view.text = event["text"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(16_384)
                    .collect();
            }
            Some("final") if matches!(self.view.status.as_str(), "recording" | "finalizing") => {
                self.reset_press();
                self.view.text = event["text"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(16_384)
                    .collect();
                self.view.status = "completed".into();
                self.view.capture_phase = None;
                self.view.requires_review = event["requiresReview"].as_bool() == Some(true);
                if self.session_cloud && !self.view.supports_processed_text {
                    self.view.processing_error = Some("AHATYPE_HELPER_UPDATE_REQUIRED".into());
                }
                if self.session_cloud
                    && self.view.supports_processed_text
                    && !self.view.text.is_empty()
                    && !self.view.requires_review
                {
                    self.view.status = "processing".into();
                    let id = self.view.session_id.clone().unwrap();
                    let _ = self.send(json!({"command":"processing", "sessionId":id}));
                    self.pending_processing = Some(Processing {
                        id,
                        text: self.view.text.clone(),
                    });
                    return;
                }
                if self.session_auto_insert
                    && !self.view.text.is_empty()
                    && !self.view.requires_review
                {
                    match self.send(json!({"command":"insert", "sessionId":self.view.session_id})) {
                        Ok(()) => self.view.status = "inserting".into(),
                        Err(error) => {
                            self.view.error = Some(error.0.into());
                            self.retain_current(None, false);
                        }
                    }
                } else {
                    self.retain_current(event["previousText"].as_str(), self.view.requires_review);
                }
            }
            Some("output")
                if matches!(
                    self.view.status.as_str(),
                    "inserting" | "completed" | "processing"
                ) =>
            {
                if self.view.status == "processing" && event["result"] != "copied" {
                    return;
                }
                self.view.status = "completed".into();
                self.view.output = event["result"].as_str().map(str::to_owned);
                match self.view.output.as_deref() {
                    Some("copied") => {
                        if let Some(id) = &self.view.session_id {
                            self.transcripts.copied_current(id);
                        }
                        self.refresh_transcripts();
                    }
                    Some("pasteSent") => {}
                    _ => self.retain_current(None, self.view.requires_review),
                }
            }
            Some("cancelled") => {
                self.view.capture_phase = None;
                self.view.requires_review = false;
                self.reset_press();
                self.view.session_id = None;
                self.view.status = "idle".into();
                self.view.text.clear();
                self.view.error = None;
                self.view.output = None;
            }
            Some("error") => {
                self.retain_current(None, true);
                self.view.capture_phase = None;
                self.reset_press();
                self.view.status = "failed".into();
                self.view.error = Some(event["code"].as_str().unwrap_or("VOICE_ERROR").into());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn controller() -> (Controller, mpsc::Receiver<Value>) {
        let (tx, rx) = mpsc::channel(32);
        let mut c = Controller::new(Preferences {
            enabled: true,
            input_device_id: Some("hid-1".into()),
            trigger: Trigger::Hold,
            ..Preferences::default()
        });
        c.sender = Some(tx);
        c.native_event(json!({"type":"permissions", "microphone":"granted", "speech":"granted", "accessibility":true}));
        (c, rx)
    }
    #[test]
    fn only_native_permission_reports_advance_the_revision() {
        let (mut c, _rx) = controller();
        let before = c.view.permission_revision;
        c.send(json!({"command":"refresh"})).unwrap();
        c.native_event(json!({"type":"unknown"}));
        assert_eq!(c.view.permission_revision, before);
        for (i, granted) in [true, false].into_iter().enumerate() {
            c.native_event(json!({"type":"permissions","accessibility":granted}));
            assert_eq!(c.view.permission_revision, before + i as u64 + 1);
            assert_eq!(c.view.accessibility, granted);
        }
    }
    fn key(id: &str, pressed: bool) -> crate::input::KeyEvent {
        crate::input::KeyEvent {
            input_device_id: id.into(),
            name: "AhaKey".into(),
            usage: 109,
            pressed,
            timestamp_ms: "0".into(),
            held_ms: None,
        }
    }
    #[test]
    fn review_result_is_retained_without_auto_insert() {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        c.start().unwrap();
        rx.try_recv().unwrap();
        c.native_event(json!({"type":"final", "sessionId":c.view.session_id, "text":"new words", "previousText":"earlier words", "requiresReview":true}));
        assert!(rx.try_recv().is_err());
        assert!(c.view.requires_review);
        let entry = c
            .transcripts
            .read(c.view.session_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(entry.previous_text.as_deref(), Some("earlier words"));
    }
    #[test]
    fn finishing_session_can_complete_behind_new_recording_without_pasting() {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        c.start().unwrap();
        let old = rx.try_recv().unwrap()["sessionId"].clone();
        c.stop().unwrap();
        rx.try_recv().unwrap();
        c.start().unwrap();
        let current = rx.try_recv().unwrap()["sessionId"].clone();
        c.native_event(json!({"type":"final", "sessionId":old, "text":"first recording"}));
        assert!(rx.try_recv().is_err());
        assert_eq!(json!(c.view.session_id), current);
        assert_eq!(c.view.status, "recording");
        assert!(c.view.text.is_empty());
        assert_eq!(c.view.deferred_transcripts.len(), 1);
        c.native_event(json!({"type":"final", "sessionId":old, "text":"duplicate"}));
        assert_eq!(c.view.deferred_transcripts.len(), 1);
    }
    #[test]
    fn only_automatic_hardware_recordings_prepare_the_paste_target() {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        c.start().unwrap();
        assert_eq!(rx.try_recv().unwrap()["autoInsert"], false);
        c.cancel().unwrap();
        rx.try_recv().unwrap();
        c.key(&key("hid-1", true));
        assert_eq!(rx.try_recv().unwrap()["autoInsert"], true);
    }

    #[test]
    fn hold_records_only_selected_source_and_finishes_on_release() {
        let (mut c, mut rx) = controller();
        assert!(!c.key(&key("other", true)));
        assert!(rx.try_recv().is_err());
        c.key(&key("hid-1", true));
        let start = rx.try_recv().unwrap();
        assert_eq!(start["command"], "start");
        assert_eq!(start["autoInsert"], false);
        c.key(&key("hid-1", false));
        assert_eq!(rx.try_recv().unwrap()["command"], "stop");
        c.native_event(json!({"type":"final", "sessionId":start["sessionId"], "text":"你好"}));
        assert_eq!(c.view.status, "completed");
        assert_eq!(c.view.text, "你好");
    }
    #[test]
    fn configured_hold_can_override_combined_gesture_on_a_transcription_route() {
        let (mut c, mut rx) = controller();
        c.view.applied_route = Some(routes::Applied {
            settings: routes::Settings {
                preset: routes::Preset::AppTranscription,
                policy: Default::default(),
            },
            action: routes::shortcut(109),
        });
        c.key(&key("hid-1", true));
        assert!(c.view.press_pending);
        assert!(rx.try_recv().is_err());
        c.reset_press();
        c.native_event(json!({"type":"permissions","speech":"granted","microphone":"granted","useConfiguredTrigger":true}));
        c.key(&key("hid-1", true));
        assert_eq!(rx.try_recv().unwrap()["command"], "start");
        c.key(&key("hid-1", false));
        assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    }
    #[test]
    fn cancel_discards_late_results_and_never_inserts_them() {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        c.start().unwrap();
        let id = c.view.session_id.clone();
        rx.try_recv().unwrap();
        c.cancel().unwrap();
        rx.try_recv().unwrap();
        c.native_event(json!({"type":"final", "sessionId":id, "text":"late"}));
        assert!(c.view.text.is_empty());
        assert!(rx.try_recv().is_err());
        c.start().unwrap();
        rx.try_recv().unwrap();
        c.native_event(json!({"type":"partial", "sessionId":id, "text":"old"}));
        assert!(c.view.text.is_empty());
    }
    #[test]
    fn toggle_ignores_release_and_finishes_on_next_press() {
        let (mut c, mut rx) = controller();
        c.view.preferences.trigger = Trigger::Toggle;
        c.key(&key("hid-1", true));
        rx.try_recv().unwrap();
        c.key(&key("hid-1", false));
        assert!(rx.try_recv().is_err());
        c.key(&key("hid-1", true));
        assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    }
    #[test]
    fn duplicate_final_cannot_repeat_output_and_permissions_gate_start() {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        c.start().unwrap();
        rx.try_recv().unwrap();
        let final_event = json!({"type":"final", "sessionId":c.view.session_id, "text":"hello"});
        c.native_event(final_event.clone());
        assert_eq!(rx.try_recv().unwrap()["command"], "insert");
        c.native_event(final_event);
        assert!(rx.try_recv().is_err());
        c.cancel().unwrap();
        c.view.microphone = "denied".into();
        assert_eq!(c.start().unwrap_err().0, "VOICE_PERMISSION_REQUIRED");
    }
    #[test]
    fn native_deadline_and_revoked_permission_update_the_current_session() {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        c.start().unwrap();
        let start = rx.try_recv().unwrap();
        c.native_event(json!({"type":"finalizing", "sessionId":start["sessionId"]}));
        assert_eq!(c.view.status, "finalizing");
        c.native_event(json!({"type":"permissions", "microphone":"denied", "speech":"granted", "accessibility":true}));
        assert_eq!(rx.try_recv().unwrap()["command"], "cancel");
        assert_eq!(c.view.error.as_deref(), Some("VOICE_PERMISSION_REQUIRED"));
        assert!(c.view.session_id.is_none());
        c.native_event(json!({"type":"final", "sessionId":start["sessionId"], "text":"late"}));
        assert!(c.view.text.is_empty());
        assert!(rx.try_recv().is_err());
    }
}
