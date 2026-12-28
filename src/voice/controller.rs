//! Own the foreground recording and preserve unfinished work when a new session starts.
mod events;
mod input;
mod output;

use super::{Gesture, Preferences, Processing, View, press, transcripts};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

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
            view: View::new(preferences),
        }
    }

    pub fn active(&self) -> bool {
        self.view.press_pending
            || self.view.finishing()
            || matches!(self.view.status.as_str(), "recording" | "inserting")
    }

    pub fn send(&self, command: Value) -> Result<()> {
        self.sender
            .as_ref()
            .ok_or(Error("VOICE_UNAVAILABLE"))?
            .try_send(command)
            .map_err(|_| Error("VOICE_UNAVAILABLE"))
    }

    /// Start a Studio preview. Only physical gestures can enable paste or AhaType.
    pub fn start(&mut self) -> Result<()> {
        self.start_gesture(None)?;
        self.reset_press();
        Ok(())
    }

    pub(super) fn start_gesture(&mut self, gesture: Option<Gesture>) -> Result<()> {
        if self.active() && !self.view.finishing() {
            return Err(Error("VOICE_BUSY"));
        }
        if !self.view.can_record() {
            return Err(Error("VOICE_PERMISSION_REQUIRED"));
        }
        let id = Uuid::new_v4().to_string();
        // The native paste target and the final output share one decision.
        // A Studio preview has no physical gesture and is always copy-only.
        let auto_insert = gesture.is_some() && self.view.preferences.auto_insert;
        self.send(
            json!({"command":"start", "sessionId":id, "locale":self.view.preferences.locale,
            "onDeviceOnly":self.view.preferences.on_device_only, "gesture":gesture,
            "autoInsert": auto_insert}),
        )?;
        if self.view.finishing()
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
        self.view.gesture = gesture;
        self.session_auto_insert = auto_insert;
        self.session_cloud = self.cloud_enabled
            && gesture
                .zip(self.view.applied_route.as_ref())
                .is_some_and(|(gesture, route)| route.settings.uses_aha_type(gesture));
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

    pub fn cancel(&mut self) -> Result<()> {
        let result = self.send(json!({"command":"cancel", "sessionId":self.view.session_id}));
        self.clear_session();
        result
    }

    fn clear_session(&mut self) {
        self.reset_press();
        self.session_auto_insert = false;
        self.session_cloud = false;
        self.pending_processing = None;
        self.view.gesture = None;
        self.view.capture_phase = None;
        self.view.processing_error = None;
        self.view.requires_review = false;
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
    }
}
