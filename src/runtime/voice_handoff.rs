//! Explicit desktop takeover: back up, prepare host, stage four keys, then release firmware ownership.
use super::{
    Runtime,
    state::{Job, State},
};
use crate::{
    ahakey::hardware::Hardware,
    error::{Error, Result},
    operation::{Mutation, Operation},
    voice::handoff::{Choice, Edit, Preview, Request, Snapshot},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::oneshot;

impl State {
    pub(super) fn check_handoff_host(&self, request: &Edit, prepared: bool) -> Result<()> {
        if self.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if self.voice.active() {
            return Err(Error("VOICE_BUSY"));
        }
        let voice = &self.voice.view;
        if !voice.available || self.voice.sender.is_none() {
            return Err(Error("VOICE_UNAVAILABLE"));
        }
        if voice.microphone != "granted" || voice.speech != "granted" || !voice.accessibility {
            return Err(Error("VOICE_PERMISSION_REQUIRED"));
        }
        let input = self
            .input
            .devices
            .iter()
            .find(|d| d.input_device_id == request.input_device_id)
            .ok_or(Error("VOICE_INPUT_REQUIRED"))?;
        if self.input.status != "listening"
            || self.input.permission != "granted"
            || !input.pressed_usages.is_empty()
        {
            return Err(Error("VOICE_INPUT_NOT_READY"));
        }
        if request.choice == Choice::Cloud && !self.ahatype.logged_in {
            return Err(Error("AHATYPE_LOGIN_REQUIRED"));
        }
        if prepared
            && (!voice.preferences.enabled
                || voice.preferences.device_id.as_deref() != Some(request.device_id.as_str())
                || voice.preferences.input_device_id.as_deref()
                    != Some(request.input_device_id.as_str())
                || self.ahatype.enabled != (request.choice == Choice::Cloud))
        {
            return Err(Error("VOICE_HANDOFF_HOST_CHANGED"));
        }
        Ok(())
    }
}
impl Runtime {
    pub async fn voice_handoff(&self, request: Request) -> Result<Value> {
        match request {
            Request::Apply { request } => Ok(json!(
                self.accept(Mutation::VoiceHandoff(request), false).await?
            )),
            Request::Prepare { device_id } => {
                let (connection, receiver) = {
                    let mut state = self.state.lock().await;
                    if state.stopping {
                        return Err(Error("RUNTIME_STOPPING"));
                    }
                    let entry = state
                        .devices
                        .get_mut(&device_id)
                        .ok_or(Error("DEVICE_NOT_FOUND"))?;
                    if !entry.desired_connected || entry.device.connection_state != "ready" {
                        return Err(Error("DEVICE_NOT_READY"));
                    }
                    if entry.busy {
                        return Err(Error("BUSY"));
                    }
                    let connection = entry
                        .device
                        .information
                        .as_ref()
                        .map(|i| i.connection_id.clone())
                        .filter(|id| !id.is_empty())
                        .ok_or(Error("DEVICE_NOT_READY"))?;
                    let (reply, receiver) = oneshot::channel();
                    entry
                        .sender
                        .try_send(Job::ReadVoiceHandoff {
                            connection_id: connection.clone(),
                            reply,
                        })
                        .map_err(|_| Error("BUSY"))?;
                    entry.busy = true;
                    (connection, receiver)
                };
                let preview = receiver.await.map_err(|_| Error("DEVICE_DISCONNECTED"))??;
                self.voice_device_session(&device_id, &connection, None)
                    .await?;
                Ok(json!(preview))
            }
            Request::Verify {
                operation_id,
                connection_id,
            } => {
                let receiver = {
                    let mut state = self.state.lock().await;
                    if state.stopping {
                        return Err(Error("RUNTIME_STOPPING"));
                    }
                    if !state.storage_healthy {
                        return Err(Error("STORAGE_ERROR"));
                    }
                    let record = state
                        .journal
                        .operations
                        .get(&operation_id)
                        .ok_or(Error("OPERATION_NOT_FOUND"))?;
                    if !matches!(record.request, Mutation::VoiceHandoff(_)) {
                        return Err(Error("INVALID_PARAMS"));
                    }
                    if !record.operation.terminal() {
                        return Err(Error("BUSY"));
                    }
                    let device = record.operation.device_id.clone();
                    let entry = state
                        .devices
                        .get_mut(&device)
                        .ok_or(Error("DEVICE_NOT_FOUND"))?;
                    if !entry.desired_connected || entry.device.connection_state != "ready" {
                        return Err(Error("DEVICE_NOT_READY"));
                    }
                    if entry.busy {
                        return Err(Error("BUSY"));
                    }
                    if entry.device.information.as_ref().map(|i| &i.connection_id)
                        != Some(&connection_id)
                    {
                        return Err(Error("CONNECTION_CHANGED"));
                    }
                    let (reply, receiver) = oneshot::channel();
                    entry
                        .sender
                        .try_send(Job::VerifyVoiceHandoff {
                            operation_id,
                            connection_id,
                            reply,
                        })
                        .map_err(|_| Error("BUSY"))?;
                    entry.busy = true;
                    receiver
                };
                Ok(json!(
                    receiver.await.map_err(|_| Error("DEVICE_DISCONNECTED"))??
                ))
            }
        }
    }
    pub(super) async fn read_handoff_on_worker(
        &self,
        id: &str,
        connection: &str,
        hardware: &mut dyn Hardware,
    ) -> Result<Preview> {
        let result = tokio::time::timeout(Duration::from_secs(130), async {
            self.voice_device_session(id, connection, Some(hardware_connection(hardware)))
                .await?;
            let baseline = hardware.read_voice_handoff().await?;
            self.voice_device_session(id, connection, Some(hardware_connection(hardware)))
                .await?;
            Ok(Preview {
                device_id: id.into(),
                connection_id: connection.into(),
                baseline,
            })
        })
        .await
        .unwrap_or(Err(Error("DEVICE_TIMEOUT")));
        self.voice_device_transport_error(id, hardware, result.as_ref().err())
            .await;
        self.state.lock().await.devices.get_mut(id).unwrap().busy = false;
        result
    }
    async fn handoff_phase(
        &self,
        id: &str,
        phase: &str,
        progress: f64,
        effect: bool,
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        let op = &mut state.journal.operations.get_mut(id).unwrap().operation;
        op.status = "running".into();
        op.progress = progress;
        op.voice_handoff.as_mut().unwrap().phase = phase.into();
        if effect {
            op.effect = "unknown".into();
        }
        if self.storage.save(&state.journal).await.is_err() {
            state.storage_healthy = false;
            return Err(Error("STORAGE_ERROR"));
        }
        let value = json!(state.journal.operations[id].operation);
        state.emit("operation.changed", value);
        Ok(())
    }
    async fn prepare_handoff_host(&self, request: &Edit) -> Result<()> {
        self.handoff_phase(&request.operation_id, "preparingHost", 0.1, false)
            .await?;
        self.state.lock().await.check_handoff_host(request, false)?;
        // Choice explicitly includes the global cloud switch, as in native VoiceHandoffHost.
        self.control_ahatype(crate::cloud::Request::SetEnabled {
            enabled: request.choice == Choice::Cloud,
        })
        .await?;
        let mut state = self.state.lock().await;
        state.check_handoff_host(request, false)?;
        let mut prefs = state.voice.view.preferences.clone();
        prefs.device_id = Some(request.device_id.clone());
        prefs.input_device_id = Some(request.input_device_id.clone());
        prefs.enabled = true;
        prefs.auto_insert = true;
        prefs.trigger = crate::voice::Trigger::Combined;
        let route = crate::voice::routes::Applied {
            action: crate::voice::routes::shortcut(109),
            settings: crate::voice::routes::Settings {
                preset: crate::voice::routes::Preset::AppTranscription,
                policy: crate::voice::routes::Policy {
                    short_press_aha_type: request.choice == Choice::Cloud,
                    long_press_aha_type: request.choice == Choice::Cloud,
                    long_press_threshold_ms: prefs.long_press_threshold_ms,
                },
            },
        };
        let mut journal = state.journal.clone();
        journal.voice_routes.insert(
            request.device_id.clone(),
            (0..4).map(|mode| (mode, route.clone())).collect(),
        );
        if self.storage.save(&journal).await.is_err() {
            state.storage_healthy = false;
            return Err(Error("STORAGE_ERROR"));
        }
        state.journal = journal;
        self.persist_voice_preferences(&mut state, prefs)?;
        state
            .journal
            .operations
            .get_mut(&request.operation_id)
            .unwrap()
            .operation
            .voice_handoff
            .as_mut()
            .unwrap()
            .host_prepared = true;
        if self.storage.save(&state.journal).await.is_err() {
            state.storage_healthy = false;
            return Err(Error("STORAGE_ERROR"));
        }
        Ok(())
    }
    async fn check_handoff_session(&self, connection: String, request: &Edit) -> Result<()> {
        // This owned value is captured before waiting on Runtime state.
        self.voice_device_session(&request.device_id, &request.connection_id, Some(connection))
            .await
    }
    async fn run_handoff(&self, hardware: &mut dyn Hardware, request: &Edit) -> Result<Snapshot> {
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        self.state.lock().await.check_handoff_host(request, false)?;
        let current = hardware.read_voice_handoff().await?;
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        if current != request.baseline {
            return Err(Error("VOICE_HANDOFF_CHANGED"));
        }
        let commands = hardware.voice_handoff_commands(&current)?;
        self.prepare_handoff_host(request).await?;
        for (index, command) in commands.iter().enumerate() {
            self.check_handoff_session(hardware_connection(hardware), request)
                .await?;
            self.state.lock().await.check_handoff_host(request, true)?;
            self.handoff_phase(
                &request.operation_id,
                "writingBindings",
                0.2 + 0.4 * index as f64 / commands.len() as f64,
                true,
            )
            .await?;
            hardware.write_confirmed(command).await?;
        }
        self.handoff_phase(&request.operation_id, "verifyingBindings", 0.65, false)
            .await?;
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        let staged = if commands.is_empty() {
            current.clone()
        } else {
            hardware.read_voice_handoff().await?
        };
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        let target = current.desktop();
        if staged.keys != target.keys {
            return Err(Error("VOICE_HANDOFF_BINDINGS_MISMATCH"));
        }
        if staged.voice_state != current.voice_state {
            return Err(Error("VOICE_HANDOFF_CHANGED"));
        }
        self.state.lock().await.check_handoff_host(request, true)?;
        if staged.voice_state == 3 {
            return Ok(staged);
        }
        self.handoff_phase(&request.operation_id, "switchingOwner", 0.8, true)
            .await?;
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        self.state.lock().await.check_handoff_host(request, true)?;
        let sent = hardware
            .write_confirmed(&[0xaa, 0xbb, 0x96, 3, 0xcc, 0xdd])
            .await;
        self.handoff_phase(&request.operation_id, "verifyingOwner", 0.9, false)
            .await?;
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        let actual = hardware.read_voice_handoff().await.map_err(|e| {
            if sent.is_err() {
                Error("VOICE_HANDOFF_UNCONFIRMED")
            } else {
                e
            }
        })?;
        self.check_handoff_session(hardware_connection(hardware), request)
            .await?;
        if actual != target {
            return Err(Error("VOICE_HANDOFF_UNCONFIRMED"));
        }
        Ok(actual)
    }
    pub(super) async fn execute_voice_handoff(&self, hardware: &mut dyn Hardware, request: &Edit) {
        let result = tokio::time::timeout(
            Duration::from_secs(360),
            self.run_handoff(hardware, request),
        )
        .await
        .unwrap_or(Err(Error("DEVICE_TIMEOUT")));
        self.voice_device_transport_error(&request.device_id, hardware, result.as_ref().err())
            .await;
        self.finish_handoff(&request.operation_id, &request.connection_id, false, result)
            .await;
    }
    pub(super) async fn verify_handoff_on_worker(
        &self,
        id: &str,
        connection: &str,
        hardware: &mut dyn Hardware,
    ) -> Result<Operation> {
        let request = {
            let state = self.state.lock().await;
            let Mutation::VoiceHandoff(request) = &state.journal.operations[id].request else {
                return Err(Error("INVALID_PARAMS"));
            };
            request.clone()
        };
        let result = tokio::time::timeout(Duration::from_secs(130), async {
            self.voice_device_session(
                &request.device_id,
                connection,
                Some(hardware_connection(hardware)),
            )
            .await?;
            let actual = hardware.read_voice_handoff().await?;
            self.voice_device_session(
                &request.device_id,
                connection,
                Some(hardware_connection(hardware)),
            )
            .await?;
            if actual != request.baseline.desktop() {
                return Err(Error("VOICE_HANDOFF_BINDINGS_MISMATCH"));
            }
            Ok(actual)
        })
        .await
        .unwrap_or(Err(Error("DEVICE_TIMEOUT")));
        self.voice_device_transport_error(&request.device_id, hardware, result.as_ref().err())
            .await;
        self.finish_handoff(id, connection, true, result).await;
        self.operation(id).await
    }
    async fn finish_handoff(
        &self,
        id: &str,
        connection: &str,
        recovered: bool,
        result: Result<Snapshot>,
    ) {
        let mut state = self.state.lock().await;
        let op = &mut state.journal.operations.get_mut(id).unwrap().operation;
        let device = op.device_id.clone();
        let status = op.voice_handoff.as_mut().unwrap();
        match &result {
            Ok(_) => {
                op.status = "completed".into();
                op.progress = 1.0;
                op.effect = "complete".into();
                op.error_code = None;
                status.phase = "complete".into();
                status.verified_connection_id = Some(connection.into());
                status.recovered = recovered;
            }
            Err(e) => {
                op.status = "failed".into();
                op.error_code = Some(e.0.into());
                if op.effect == "complete" {
                    op.effect = "unknown".into();
                }
                status.verified_connection_id = None;
            }
        }
        let saved = self.storage.save(&state.journal).await.is_ok();
        if !saved {
            state.storage_healthy = false;
            let op = &mut state.journal.operations.get_mut(id).unwrap().operation;
            op.status = "failed".into();
            op.effect = "unknown".into();
            op.error_code = Some("STORAGE_ERROR".into());
            op.voice_handoff.as_mut().unwrap().verified_connection_id = None;
        }
        let possibly_changed = state.journal.operations[id].operation.effect != "none";
        let selection = crate::configuration::ReadSelection(
            (0..4)
                .map(|mode| crate::configuration::ReadTarget::Key { mode, index: 0 })
                .collect(),
        );
        let entry = state.devices.get_mut(&device).unwrap();
        entry.busy = false;
        entry.upload_pause = None;
        let current = entry.device.connection_state == "ready"
            && entry
                .device
                .information
                .as_ref()
                .is_some_and(|i| i.connection_id == connection);
        if current && (possibly_changed || result.is_ok()) {
            let document = &mut entry.document;
            let readback = document.readback.get_or_insert_with(Default::default);
            if let Ok(actual) = result
                && saved
            {
                selection.merge(
                    readback,
                    crate::configuration::ConfigurationReadback {
                        device: Default::default(),
                        modes: actual
                            .keys
                            .into_iter()
                            .map(|key| crate::configuration::ReadbackMode {
                                mode: key.mode,
                                lights: vec![],
                                keys: vec![crate::configuration::ReadbackKey {
                                    role: "voice".into(),
                                    action: Some(key.action),
                                    description: std::str::from_utf8(&key.raw_description)
                                        .ok()
                                        .filter(|s| s.is_ascii())
                                        .map(str::to_string),
                                    raw_binding: key.raw_binding,
                                    raw_description: Some(key.raw_description),
                                    voice_route: key.route,
                                    legacy_voice_state: Some(actual.voice_state),
                                    read_status: Some(0),
                                }],
                            })
                            .collect(),
                    },
                );
            } else {
                selection.clear(readback);
            }
            document.configuration = readback.complete_configuration();
            document.base_token = uuid::Uuid::new_v4().to_string();
            state.emit("configuration.changed", json!({"deviceId":device}));
        }
        state.reconcile_voice_route();
        let value = json!(state.journal.operations[id].operation);
        state.emit("operation.changed", value);
    }
}
fn hardware_connection(hardware: &dyn Hardware) -> String {
    hardware
        .information()
        .map(|i| i.connection_id)
        .unwrap_or_default()
}
