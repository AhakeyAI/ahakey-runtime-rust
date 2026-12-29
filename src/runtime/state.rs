use super::Runtime;
use crate::{
    error::Result,
    operation::Mutation,
    storage::Journal,
    wire::{ConfigurationDocument, Device},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct Event {
    pub sequence: u64,
    pub kind: &'static str,
    pub data: Value,
}
pub(super) enum Job {
    Connect,
    Disconnect,
    Apply(Mutation),
    ReadConfiguration(Option<crate::configuration::ReadTarget>),
    ReadOled(oneshot::Sender<Result<crate::oled::State>>),
    Control(
        crate::ahakey::controls::Request,
        oneshot::Sender<Result<Value>>,
    ),
    ReadLever(oneshot::Sender<Result<crate::ahakey::lever::Reading>>),
    ReadVoiceHandoff {
        connection_id: String,
        reply: oneshot::Sender<Result<crate::voice::handoff::Preview>>,
    },
    VerifyVoiceHandoff {
        operation_id: String,
        connection_id: String,
        reply: oneshot::Sender<Result<crate::operation::Operation>>,
    },
    ReadVoiceInitialization {
        connection_id: String,
        reply: oneshot::Sender<Result<crate::voice::initialization::Preview>>,
    },
    VerifyVoiceInitialization {
        operation_id: String,
        connection_id: String,
        reply: oneshot::Sender<Result<crate::operation::Operation>>,
    },
    ResumeConfiguration(Mutation),
    ResumeOled(crate::oled::Upload),
    ResumeOledEdit(crate::oled::Edit),
    Shutdown,
}
pub(super) struct Entry {
    pub(super) device: Device,
    pub(super) document: ConfigurationDocument,
    pub(super) sender: mpsc::Sender<Job>,
    pub(super) busy: bool,
    pub(super) active_read: Option<super::observation::ActiveRead>,
    pub(super) desired_connected: bool,
    pub(super) pending_ide: Option<u8>,
    pub(super) lighting_supported: bool,
    pub(super) readback_supported: bool,
    pub(super) upload_pause: Option<(String, watch::Sender<bool>)>,
}
pub(super) struct State {
    pub(super) recovery: super::recovery::Recovery,
    pub(super) recovery_path: std::path::PathBuf,
    pub(super) resume_voice: bool,
    pub(super) resume_hooks: bool,
    pub(super) input: crate::input::InputState,
    pub(super) fn_commands: watch::Sender<crate::voice::function::Command>,
    pub(super) ahatype: crate::cloud::View,
    pub(super) voice: crate::voice::Controller,
    pub(super) hooks: crate::hooks::Controller,
    pub(super) devices: BTreeMap<String, Entry>,
    pub(super) journal: Journal,
    pub(super) sequence: u64,
    pub(super) events: broadcast::Sender<Event>,
    pub(super) storage_healthy: bool,
    pub(super) stopping: bool,
    pub(super) device_scan: super::DeviceScan,
}
impl State {
    pub(super) fn voice_reconfiguration_busy(&self) -> bool {
        self.journal.operations.values().any(|r| {
            matches!(
                r.request,
                Mutation::VoiceInitialization(_) | Mutation::VoiceHandoff(_)
            ) && matches!(r.operation.status.as_str(), "accepted" | "running")
        })
    }

    pub(super) fn emit(&mut self, kind: &'static str, data: Value) {
        if matches!(kind, "configuration.changed" | "configuration.invalidated") {
            self.reconcile_voice_route();
        }
        if matches!(
            kind,
            "device.changed" | "operation.changed" | "configuration.invalidated"
        ) {
            crate::debug::event(kind, || data.clone());
        }
        self.sequence += 1;
        let _ = self.events.send(Event {
            sequence: self.sequence,
            kind,
            data,
        });
    }
    pub(super) fn invalidate(&mut self, id: &str) {
        if self.hooks.preferences.enabled && self.hooks.preferences.device_id.as_deref() == Some(id)
        {
            self.hooks.deactivate();
            let view = json!(self.hooks);
            self.emit("hooks.changed", view);
        }
        self.invalidate_configuration(id);
    }
    /// Read-only observation loses the cached baseline, not the keyboard or its live hooks.
    pub(super) fn invalidate_configuration(&mut self, id: &str) {
        if let Some(entry) = self.devices.get_mut(id) {
            if entry
                .document
                .read
                .as_ref()
                .is_some_and(|read| read.status == "completed")
            {
                entry.document.read = None;
            }
            entry.document.configuration = None;
            entry.document.readback = None;
            entry.document.base_token = Uuid::new_v4().to_string();
        }
        self.emit("configuration.invalidated", json!({"deviceId": id}));
    }
}

impl Runtime {
    pub async fn subscribe(&self) -> (Value, broadcast::Receiver<Event>) {
        let state = self.state.lock().await;
        // Receiver registration and the snapshot share the exact same mutation boundary.
        let receiver = state.events.subscribe();
        let snapshot = json!({"instanceId": self.instance_id, "sequence": state.sequence.to_string(),
            "devices": state.devices.values().map(|e| &e.device).collect::<Vec<_>>(),
            "operations": state.journal.operations.values().map(|r| &r.operation).collect::<Vec<_>>(),
            "input": state.input, "voice": state.voice.view, "ahatype": state.ahatype, "hooks": state.hooks, "discovery": state.device_scan});
        (snapshot, receiver)
    }
    // Permission-only observations must not attach a keyboard, reset approval
    // bindings, or interrupt a voice session as an input disconnection would.
    #[cfg(target_os = "macos")]
    pub(crate) async fn report_input_permission(&self, permission: &str) {
        let mut state = self.state.lock().await;
        if !state.stopping
            && state.input.status == "disabled"
            && state.input.permission != permission
        {
            state.input.permission = permission.into();
            let view = json!(state.input);
            state.emit("input.changed", view);
        }
    }
    pub async fn input_message(self: &std::sync::Arc<Self>, message: crate::input::InputMessage) {
        use crate::input::InputMessage;
        let mut state = self.state.lock().await;
        if state.stopping && !matches!(&message, InputMessage::FnMapping(_)) {
            return;
        }
        let mut deadline = None;
        match message {
            InputMessage::FnMapping(status) => {
                let current = state.fn_commands.borrow().clone();
                if status.request_id == current.request_id
                    && status.input_device_id == current.input_device_id
                    && [
                        "disabled",
                        "active",
                        "deviceUnavailable",
                        "conflict",
                        "readError",
                        "writeError",
                        "restoreError",
                        "storageError",
                        "timeout",
                    ]
                    .contains(&status.status.as_str())
                {
                    state.voice.view.fn_mapping = status;
                    let view = json!(state.voice.view);
                    state.emit("voice.changed", view);
                }
            }
            InputMessage::State(input) => {
                if state.input == input {
                    return;
                }
                state.input = input.clone();
                state.reconcile_fn_mapping();
                state.emit("input.changed", json!(input));
                if state.hooks.preferences.input_device_id.is_some()
                    && (input.status != "listening"
                        || !input.devices.iter().any(|d| {
                            Some(&d.input_device_id)
                                == state.hooks.preferences.input_device_id.as_ref()
                        }))
                {
                    state.resume_hooks = state.hooks.preferences.enabled;
                    state.hooks.deactivate();
                    state.hooks.preferences.input_device_id = None;
                    state.hooks.preferences.approve_usage = None;
                    state.hooks.preferences.reject_usage = None;
                    state.hooks.learning = None;
                    let view = json!(state.hooks);
                    state.emit("hooks.changed", view);
                }
                if state.voice.view.preferences.enabled
                    && (input.status != "listening"
                        || !input.devices.iter().any(|device| {
                            Some(&device.input_device_id)
                                == state.voice.view.preferences.input_device_id.as_ref()
                        }))
                {
                    state.resume_voice = true;
                    let _ = state.voice.cancel();
                    state.voice.view.preferences.enabled = false;
                    state.voice.view.preferences.input_device_id = None;
                    state.voice.view.error = Some("VOICE_INPUT_LOST".into());
                    let view = json!(state.voice.view);
                    state.emit("voice.changed", view);
                } else if state.voice.reconcile_input(&input) {
                    let view = json!(state.voice.view);
                    state.emit("voice.changed", view);
                }
            }
            InputMessage::Key(event) => {
                if state.input.apply_key(&event) {
                    state.emit("input.key", json!(event));
                    let single_key = state.input.devices.iter().any(|d| {
                        d.input_device_id == event.input_device_id
                            && d.pressed_usages == [event.usage]
                    });
                    let learning = state.hooks.learning.is_some();
                    if single_key && state.hooks.key(&event) {
                        if learning {
                            let preferences = state.hooks.preferences.clone();
                            if let Err(error) = state.remember_hooks(&preferences) {
                                eprintln!("Unable to save approval key: {error}");
                            }
                        }
                        let view = json!(state.hooks);
                        state.emit("hooks.changed", view);
                    }
                    let prior_deadline = state.voice.deadline();
                    // A modifier chord is not the standalone F18 route. Releases
                    // still reach the captured owner after modifiers change.
                    let modified = state.input.devices.iter().any(|d| {
                        d.input_device_id == event.input_device_id
                            && d.pressed_usages
                                .iter()
                                .any(|usage| (224..=231).contains(usage))
                    });
                    if (!event.pressed || !modified) && state.voice.key(&event) {
                        if state.voice.deadline() != prior_deadline {
                            deadline = state.voice.deadline();
                        }
                        let view = json!(state.voice.view);
                        state.emit("voice.changed", view);
                    }
                }
            }
        }
        state.restore_features();
        drop(state);
        if let Some(ticket) = deadline {
            let runtime = std::sync::Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep_until(ticket.at).await;
                if let Some(runtime) = runtime.upgrade() {
                    let mut state = runtime.state.lock().await;
                    if !state.stopping && state.voice.threshold(ticket) {
                        let view = json!(state.voice.view);
                        state.emit("voice.changed", view);
                    }
                }
            });
        }
    }
}
