use super::Runtime;
use crate::{
    error::{Error, Result},
    voice::{Preferences, View},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

impl Runtime {
    pub async fn voice(&self) -> View {
        self.state.lock().await.voice.view.clone()
    }
    pub async fn attach_voice(&self, sender: mpsc::Sender<Value>) {
        self.state.lock().await.voice.sender = Some(sender);
    }
    pub async fn detach_voice(&self) {
        let mut state = self.state.lock().await;
        state.voice.helper_lost();
        state.voice.sender = None;
        state.voice.view.available = false;
        let _ = state.voice.cancel();
        state.voice.view.error = Some("VOICE_UNAVAILABLE".into());
        let view = json!(state.voice.view);
        state.emit("voice.changed", view);
    }
    pub async fn voice_event(self: &std::sync::Arc<Self>, event: Value) {
        let mut state = self.state.lock().await;
        if state.stopping {
            return;
        }
        state.voice.native_event(event);
        let processing = state.voice.pending_processing.take();
        state.restore_features();
        let view = json!(state.voice.view);
        state.emit("voice.changed", view);
        drop(state);
        if let Some(processing) = processing {
            let runtime = self.clone();
            tokio::spawn(async move {
                let result = runtime.cloud.process(processing.text).await;
                runtime.publish_cloud(runtime.cloud.view().await).await;
                let mut state = runtime.state.lock().await;
                if !state.stopping {
                    state.voice.processed(&processing.id, result);
                    let view = json!(state.voice.view);
                    state.emit("voice.changed", view);
                }
            });
        }
    }
    pub async fn configure_voice(&self, preferences: Preferences) -> Result<View> {
        let mut state = self.state.lock().await;
        self.apply_voice_preferences(&mut state, preferences)
    }
    pub(super) fn apply_voice_preferences(
        &self,
        state: &mut super::state::State,
        preferences: Preferences,
    ) -> Result<View> {
        preferences.validate()?;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if state.voice.active() || state.voice_reconfiguration_busy() {
            return Err(Error("VOICE_BUSY"));
        }
        if preferences.enabled {
            if preferences.device_id.is_none() && !state.journal.voice_routes.is_empty() {
                return Err(Error("VOICE_DEVICE_REQUIRED"));
            }
            if let Some(id) = preferences.device_id.as_deref() {
                state
                    .voice_route_context_for(id)
                    .ok_or(Error("VOICE_DEVICE_NOT_READY"))?;
            }
            let id = preferences
                .input_device_id
                .as_ref()
                .ok_or(Error("VOICE_INPUT_REQUIRED"))?;
            let input = state
                .input
                .devices
                .iter()
                .find(|device| &device.input_device_id == id)
                .ok_or(Error("VOICE_INPUT_REQUIRED"))?;
            if state.input.status != "listening" || !input.pressed_usages.is_empty() {
                return Err(Error("VOICE_INPUT_NOT_READY"));
            }
        }
        self.persist_voice_preferences(state, preferences)
    }
    pub(super) fn persist_voice_preferences(
        &self,
        state: &mut super::state::State,
        preferences: Preferences,
    ) -> Result<View> {
        // Keep legacy preferences readable; restoration uses the stable HID identity separately.
        let mut saved = preferences.clone();
        saved.enabled = false;
        saved.input_device_id = None;
        crate::storage::atomic_write(
            &self.voice_preferences_path,
            &serde_json::to_vec(&saved).map_err(|_| Error("STORAGE_ERROR"))?,
        )?;
        state.remember_voice(&preferences)?;
        state.voice.reset_press();
        state.voice.view.preferences = preferences;
        state.reconcile_voice_route();
        let view = state.voice.view.clone();
        state.emit("voice.changed", json!(view));
        Ok(view)
    }
    pub async fn control_voice(&self, action: &str, session_id: Option<&str>) -> Result<View> {
        let mut state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if !matches!(action, "start" | "permissions" | "refresh")
            && (session_id.is_none() || session_id != state.voice.view.session_id.as_deref())
        {
            return Err(Error("VOICE_SESSION_CHANGED"));
        }
        if action == "start" && state.voice_reconfiguration_busy() {
            return Err(Error("VOICE_BUSY"));
        }
        match action {
            "start" => {
                state.voice.start()?;
                state.voice.reset_press();
                state.voice.session_auto_insert = false;
            }
            "stop" => state.voice.stop()?,
            "cancel" | "clear" => state.voice.cancel()?,
            "permissions" | "refresh" => state.voice.send(json!({"command":action}))?,
            "copy" if state.voice.view.requires_review => {
                return Err(Error("VOICE_REVIEW_REQUIRED"));
            }
            "copy" if state.voice.view.status == "completed" => state
                .voice
                .send(json!({"command":"copy", "sessionId":session_id}))?,
            _ => return Err(Error("INVALID_PARAMS")),
        }
        let view = state.voice.view.clone();
        state.emit("voice.changed", json!(view));
        Ok(view)
    }
}

impl super::state::State {
    pub(super) fn voice_route_context_for(&self, id: &str) -> Option<crate::voice::RouteContext> {
        let entry = self.devices.get(id)?;
        if entry.device.connection_state != "ready" || !entry.desired_connected {
            return None;
        }
        let mode = entry.device.work_mode.filter(|mode| *mode < 4)?;
        let connection_id = entry.device.information.as_ref()?.connection_id.clone();
        if connection_id.is_empty() {
            return None;
        }
        Some(crate::voice::RouteContext {
            device_id: id.into(),
            connection_id,
            mode,
        })
    }
    pub(super) fn reconcile_voice_route(&mut self) {
        let context = self
            .voice
            .view
            .preferences
            .device_id
            .as_deref()
            .and_then(|id| self.voice_route_context_for(id));
        let before = json!(self.voice.view);
        let applied = context
            .as_ref()
            .and_then(|context| {
                self.journal
                    .voice_routes
                    .get(&context.device_id)
                    .and_then(|modes| modes.get(&context.mode))
            })
            .cloned();
        let matches = applied.as_ref().is_none_or(|route| {
            context
                .as_ref()
                .and_then(|context| {
                    self.devices
                        .get(&context.device_id)
                        .and_then(|entry| entry.document.readback.as_ref())
                        .and_then(|read| {
                            read.modes
                                .iter()
                                .find(|m| m.mode == context.mode)
                                .and_then(|m| m.keys.iter().find(|k| k.role == "voice"))
                                .and_then(crate::voice::setup::effective_action)
                        })
                })
                .is_some_and(|action| action == route.action)
        });
        self.voice.view.routes = self.journal.voice_routes.clone();
        self.voice.reconcile_route(context);
        self.voice.reconcile_applied_route(applied, matches);
        if self.voice_reconfiguration_busy()
            || (self.voice.view.preferences.device_id.is_none()
                && !self.journal.voice_routes.is_empty())
        {
            self.voice.view.route_ready = false;
        }
        self.reconcile_fn_mapping();
        if before != json!(self.voice.view) {
            self.emit("voice.changed", json!(self.voice.view));
        }
    }
}

impl super::state::State {
    pub(super) fn reconcile_fn_mapping(&mut self) {
        let target = if !self.stopping
            && self.voice.view.preferences.enabled
            && self.voice.view.route_ready
            && self
                .voice
                .view
                .applied_route
                .as_ref()
                .is_some_and(|r| r.settings.preset == crate::voice::routes::Preset::FnGlobe)
            && self.input.status == "listening"
        {
            self.voice
                .view
                .preferences
                .input_device_id
                .clone()
                .filter(|id| self.input.devices.iter().any(|d| &d.input_device_id == id))
        } else {
            None
        };
        if self.fn_commands.borrow().input_device_id != target {
            let command = crate::voice::function::Command::new(target.clone());
            self.voice.view.fn_mapping = crate::voice::function::Status {
                request_id: command.request_id.clone(),
                input_device_id: target,
                status: "pending".into(),
            };
            self.fn_commands.send_replace(command);
        }
    }
}
impl Runtime {
    pub(crate) async fn input_commands(
        &self,
    ) -> tokio::sync::watch::Receiver<crate::voice::function::Command> {
        let mut state = self.state.lock().await;
        let target = state.fn_commands.borrow().input_device_id.clone();
        state
            .fn_commands
            .send_replace(crate::voice::function::Command::new(target));
        state.voice.view.fn_mapping = Default::default();
        state.fn_commands.subscribe()
    }
}

impl Runtime {
    pub async fn voice_transcript(
        &self,
        request: crate::voice::transcripts::Request,
    ) -> Result<Value> {
        use crate::voice::transcripts::Request;
        let (id, response) = {
            let mut state = self.state.lock().await;
            if state.stopping {
                return Err(Error("RUNTIME_STOPPING"));
            }
            match request {
                Request::Read { id } => return Ok(json!(state.voice.transcripts.read(&id)?)),
                Request::Edit { id, revision, text } => {
                    let entry = state.voice.transcripts.edit(&id, revision, text)?;
                    state.voice.refresh_transcripts();
                    let view = json!(state.voice.view);
                    state.emit("voice.changed", view);
                    return Ok(json!(entry));
                }
                Request::Copy {
                    id,
                    revision,
                    confirmed_review,
                } => {
                    let (request, command, response) =
                        state
                            .voice
                            .transcripts
                            .begin_copy(&id, revision, confirmed_review)?;
                    if let Err(error) = state.voice.send(command) {
                        state.voice.transcripts.expire(&request);
                        return Err(error);
                    }
                    (request, response)
                }
            }
        };
        match tokio::time::timeout(std::time::Duration::from_secs(3), response).await {
            Ok(Ok(true)) => Ok(json!({"copied":true})),
            Ok(Ok(false)) => Err(Error("VOICE_COPY_FAILED")),
            _ => {
                self.state.lock().await.voice.transcripts.expire(&id);
                Err(Error("VOICE_COPY_UNCONFIRMED"))
            }
        }
    }
}
