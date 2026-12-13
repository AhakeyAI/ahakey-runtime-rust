//! Durable firmware bootstrap and read-only recovery on the device worker.
use super::{Runtime, state::Job};
use crate::{
    ahakey::hardware::Hardware,
    error::{Error, Result},
    operation::{Mutation, Operation},
    voice::initialization::{Edit, Preview, Request},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::oneshot;

impl Runtime {
    pub async fn voice_initialization(&self, request: Request) -> Result<Value> {
        match request {
            Request::Initialize { request } => Ok(json!(
                self.accept(Mutation::VoiceInitialization(request), false)
                    .await?
            )),
            Request::Prepare { device_id } => {
                let (connection_id, receiver) = {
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
                    let connection_id = entry
                        .device
                        .information
                        .as_ref()
                        .map(|i| i.connection_id.clone())
                        .filter(|id| !id.is_empty())
                        .ok_or(Error("DEVICE_NOT_READY"))?;
                    let (reply, receiver) = oneshot::channel();
                    entry
                        .sender
                        .try_send(Job::ReadVoiceInitialization {
                            connection_id: connection_id.clone(),
                            reply,
                        })
                        .map_err(|_| Error("BUSY"))?;
                    entry.busy = true;
                    (connection_id, receiver)
                };
                let value = receiver.await.map_err(|_| Error("DEVICE_DISCONNECTED"))??;
                self.voice_device_session(&device_id, &connection_id, None)
                    .await?;
                Ok(json!(value))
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
                    let Mutation::VoiceInitialization(request) = &record.request else {
                        return Err(Error("INVALID_PARAMS"));
                    };
                    if !record.operation.terminal() {
                        return Err(Error("BUSY"));
                    }
                    let device_id = request.device_id.clone();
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
                    if entry.device.information.as_ref().map(|i| &i.connection_id)
                        != Some(&connection_id)
                    {
                        return Err(Error("CONNECTION_CHANGED"));
                    }
                    let (reply, receiver) = oneshot::channel();
                    entry
                        .sender
                        .try_send(Job::VerifyVoiceInitialization {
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
    pub(super) async fn voice_device_session(
        &self,
        id: &str,
        connection: &str,
        hardware_connection: Option<String>,
    ) -> Result<()> {
        let state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let entry = state.devices.get(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        if !entry.desired_connected
            || entry.device.connection_state != "ready"
            || entry
                .device
                .information
                .as_ref()
                .map(|i| i.connection_id.as_str())
                != Some(connection)
            || hardware_connection.is_some_and(|id| id != connection)
        {
            return Err(Error("CONNECTION_CHANGED"));
        }
        Ok(())
    }
    pub(super) async fn read_initialization_on_worker(
        &self,
        id: &str,
        connection: &str,
        hardware: &mut dyn Hardware,
    ) -> Result<Preview> {
        let result = async {
            self.voice_device_session(id, connection, Some(hardware_connection(hardware)))
                .await?;
            let baseline = tokio::time::timeout(
                Duration::from_secs(25),
                hardware.prepare_voice_initialization(),
            )
            .await
            .map_err(|_| Error("DEVICE_TIMEOUT"))??;
            self.voice_device_session(id, connection, Some(hardware_connection(hardware)))
                .await?;
            Ok(Preview {
                device_id: id.into(),
                connection_id: connection.into(),
                baseline,
            })
        }
        .await;
        self.voice_device_transport_error(id, hardware, result.as_ref().err())
            .await;
        self.state.lock().await.devices.get_mut(id).unwrap().busy = false;
        result
    }
    pub(super) async fn voice_device_transport_error(
        &self,
        id: &str,
        hardware: &mut dyn Hardware,
        error: Option<&Error>,
    ) {
        if error.is_some_and(|e| {
            matches!(
                e.0,
                "DEVICE_TIMEOUT"
                    | "DEVICE_DISCONNECTED"
                    | "DEVICE_NOT_READY"
                    | "DEVICE_INVALID_RESPONSE"
                    | "CONNECTION_CHANGED"
                    | "VOICE_INITIALIZATION_UNCONFIRMED"
                    | "VOICE_HANDOFF_UNCONFIRMED"
            )
        }) {
            let _ = hardware.disconnect().await;
            self.disconnected(id).await;
        }
    }
    async fn run_voice_initialization(
        &self,
        hardware: &mut dyn Hardware,
        request: &Edit,
    ) -> Result<()> {
        self.voice_device_session(
            &request.device_id,
            &request.connection_id,
            Some(hardware_connection(hardware)),
        )
        .await?;
        let before = hardware.prepare_voice_initialization().await?;
        if before.modes != request.baseline.modes {
            return Err(Error("VOICE_INITIALIZATION_CHANGED"));
        }
        let commands = hardware.voice_initialization_commands(&before)?;
        if commands.len() < 2 {
            return Err(Error("INVALID_PARAMS"));
        }
        {
            let mut state = self.state.lock().await;
            if state.voice.active() {
                return Err(Error("VOICE_BUSY"));
            }
            state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation
                .effect = "unknown".into();
            if self.storage.save(&state.journal).await.is_err() {
                state.storage_healthy = false;
                state
                    .journal
                    .operations
                    .get_mut(&request.operation_id)
                    .unwrap()
                    .operation
                    .effect = "none".into();
                return Err(Error("STORAGE_ERROR"));
            }
        }
        for (index, command) in commands.iter().enumerate() {
            self.voice_device_session(
                &request.device_id,
                &request.connection_id,
                Some(hardware_connection(hardware)),
            )
            .await?;
            let commit = index + 1 == commands.len();
            if commit {
                let latest = hardware.prepare_voice_initialization().await?;
                if latest.modes != before.modes {
                    return Err(Error("VOICE_INITIALIZATION_CHANGED"));
                }
                self.voice_device_session(
                    &request.device_id,
                    &request.connection_id,
                    Some(hardware_connection(hardware)),
                )
                .await?;
            }
            let result = hardware.write_confirmed(command).await;
            if let Err(error) = result {
                if !commit {
                    return Err(error);
                }
                // A lost COMMIT is never replayed. Only exact readback can confirm it.
                self.voice_device_session(
                    &request.device_id,
                    &request.connection_id,
                    Some(hardware_connection(hardware)),
                )
                .await
                .map_err(|_| Error("VOICE_INITIALIZATION_UNCONFIRMED"))?;
                hardware
                    .verify_voice_initialization(&before)
                    .await
                    .map_err(|_| Error("VOICE_INITIALIZATION_UNCONFIRMED"))?;
                self.voice_device_session(
                    &request.device_id,
                    &request.connection_id,
                    Some(hardware_connection(hardware)),
                )
                .await?;
                return Ok(());
            }
            let mut state = self.state.lock().await;
            let operation = &mut state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation;
            operation.progress = (index + 1) as f64 / (commands.len() + 1) as f64;
            let value = json!(operation);
            state.emit("operation.changed", value);
        }
        self.voice_device_session(
            &request.device_id,
            &request.connection_id,
            Some(hardware_connection(hardware)),
        )
        .await?;
        hardware
            .verify_voice_initialization(&before)
            .await
            .map_err(|e| {
                if e.0 == "VOICE_INITIALIZATION_MISMATCH" {
                    e
                } else {
                    Error("VOICE_INITIALIZATION_UNCONFIRMED")
                }
            })?;
        self.voice_device_session(
            &request.device_id,
            &request.connection_id,
            Some(hardware_connection(hardware)),
        )
        .await
    }
    pub(super) async fn execute_voice_initialization(
        &self,
        hardware: &mut dyn Hardware,
        request: &Edit,
    ) {
        {
            let mut state = self.state.lock().await;
            state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation
                .status = "running".into();
            let value = json!(state.journal.operations[&request.operation_id].operation);
            state.emit("operation.changed", value);
        }
        let result = tokio::time::timeout(
            Duration::from_secs(120),
            self.run_voice_initialization(hardware, request),
        )
        .await
        .unwrap_or(Err(Error("DEVICE_TIMEOUT")));
        self.voice_device_transport_error(&request.device_id, hardware, result.as_ref().err())
            .await;
        self.finish_voice_initialization(
            &request.operation_id,
            &request.connection_id,
            false,
            result,
        )
        .await;
    }
    pub(super) async fn verify_initialization_on_worker(
        &self,
        operation_id: &str,
        connection: &str,
        hardware: &mut dyn Hardware,
    ) -> Result<Operation> {
        let request = {
            let state = self.state.lock().await;
            let Mutation::VoiceInitialization(request) =
                &state.journal.operations[operation_id].request
            else {
                return Err(Error("INVALID_PARAMS"));
            };
            request.clone()
        };
        let result = tokio::time::timeout(Duration::from_secs(110), async {
            self.voice_device_session(
                &request.device_id,
                connection,
                Some(hardware_connection(hardware)),
            )
            .await?;
            hardware
                .verify_voice_initialization(&request.baseline)
                .await?;
            self.voice_device_session(
                &request.device_id,
                connection,
                Some(hardware_connection(hardware)),
            )
            .await
        })
        .await
        .unwrap_or(Err(Error("DEVICE_TIMEOUT")));
        self.voice_device_transport_error(&request.device_id, hardware, result.as_ref().err())
            .await;
        self.finish_voice_initialization(operation_id, connection, true, result)
            .await;
        self.operation(operation_id).await
    }
    async fn finish_voice_initialization(
        &self,
        id: &str,
        connection: &str,
        recovered: bool,
        result: Result<()>,
    ) {
        let mut state = self.state.lock().await;
        let operation = &mut state.journal.operations.get_mut(id).unwrap().operation;
        let device = operation.device_id.clone();
        match result {
            Ok(()) => {
                operation.status = "completed".into();
                operation.progress = 1.0;
                operation.effect = "complete".into();
                operation.error_code = None;
                let status = operation.voice_initialization.as_mut().unwrap();
                status.verified_connection_id = Some(connection.into());
                status.recovered = recovered;
            }
            Err(error) => {
                if operation.effect == "complete" {
                    operation.effect = "unknown".into();
                }
                operation.status = "failed".into();
                operation.error_code = Some(error.0.into());
                operation
                    .voice_initialization
                    .as_mut()
                    .unwrap()
                    .verified_connection_id = None;
            }
        }
        if self.storage.save(&state.journal).await.is_err() {
            state.storage_healthy = false;
            let operation = &mut state.journal.operations.get_mut(id).unwrap().operation;
            operation.status = "failed".into();
            operation.effect = "unknown".into();
            operation.error_code = Some("STORAGE_ERROR".into());
            operation
                .voice_initialization
                .as_mut()
                .unwrap()
                .verified_connection_id = None;
        }
        let entry = state.devices.get_mut(&device).unwrap();
        entry.busy = false;
        entry.upload_pause = None;
        state.invalidate(&device);
        let value = json!(state.journal.operations[id].operation);
        state.emit("operation.changed", value);
    }
}

fn hardware_connection(hardware: &dyn Hardware) -> String {
    hardware
        .information()
        .map(|info| info.connection_id)
        .unwrap_or_default()
}
