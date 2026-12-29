use super::{
    Runtime,
    state::{Entry, Job, State},
};
use crate::{
    configuration::{Apply, Configuration, Scope},
    error::{Error, Result},
    operation::{Mutation, Operation},
    storage::Record,
};
use serde_json::json;
use tokio::sync::{OwnedMutexGuard, watch};

const MAX_OPERATIONS: usize = 128;
impl Runtime {
    pub async fn operation(&self, id: &str) -> Result<Operation> {
        self.state
            .lock()
            .await
            .journal
            .operations
            .get(id)
            .map(|r| r.operation.clone())
            .ok_or(Error("OPERATION_NOT_FOUND"))
    }
    pub async fn pause_operation(&self, id: &str) -> Result<Operation> {
        let state = self.state.lock().await;
        let record = state
            .journal
            .operations
            .get(id)
            .ok_or(Error("OPERATION_NOT_FOUND"))?;
        if !record.resumable() {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        if record.operation.status == "paused" || record.operation.terminal() {
            return Ok(record.operation.clone());
        }
        let entry = &state.devices[&record.operation.device_id];
        if let Some((active_id, signal)) = &entry.upload_pause
            && active_id == id
        {
            signal.send_replace(true);
        }
        Ok(record.operation.clone())
    }
    pub async fn resume_operation(&self, id: &str) -> Result<Operation> {
        let state = self.state.clone().lock_owned().await;
        let record = state
            .journal
            .operations
            .get(id)
            .ok_or(Error("OPERATION_NOT_FOUND"))?;
        if !record.resumable() {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        if record.operation.status != "paused" {
            if matches!(
                record.operation.status.as_str(),
                "accepted" | "running" | "completed"
            ) {
                return Ok(record.operation.clone());
            }
            return Err(Error("OPERATION_NOT_PAUSED"));
        }
        let request = record.request.clone();
        self.submit(state, request, Admission::Resume).await
    }

    pub(super) async fn accept(&self, mut request: Mutation) -> Result<Operation> {
        request.validate()?;
        request.canonicalize();
        let assets = request.oled_assets();
        if !assets.is_empty() {
            // Retries must still find a receipt after its local asset disappears.
            // Release the state lock for disk IO and check identity again in submit.
            if let Some(existing) = self.state.lock().await.existing_operation(&request)? {
                return Ok(existing);
            }
            for (id, target) in assets {
                if self.resources.load(id).await?.info.frame_count > target.max_frames() {
                    return Err(Error("TOO_MANY_FRAMES"));
                }
            }
        }
        let state = self.state.clone().lock_owned().await;
        self.submit(state, request, Admission::Start).await
    }

    /// Only explicit startup initialization can supply all modes without a baseline.
    pub(super) async fn initialize_configuration(
        &self,
        id: &str,
        changes: Configuration,
    ) -> Result<Operation> {
        let state = self.state.clone().lock_owned().await;
        let entry = state.devices.get(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        let mut request = Apply {
            operation_id: uuid::Uuid::new_v4().to_string(),
            device_id: id.into(),
            base_token: entry.document.base_token.clone(),
            scope: Scope {
                device_fields: vec!["brightnessPercent".into()],
                modes: vec![0, 1, 2, 3],
            },
            changes,
        };
        request.validate()?;
        request.canonicalize();
        self.submit(state, request.into(), Admission::Initialize)
            .await
    }

    async fn submit(
        &self,
        mut state: OwnedMutexGuard<State>,
        request: Mutation,
        admission: Admission,
    ) -> Result<Operation> {
        // Deduplication must precede readiness, busy, and baseline checks.
        if admission != Admission::Resume
            && let Some(existing) = state.existing_operation(&request)?
        {
            return Ok(existing);
        }
        let entry = state.check_admission(&request, admission)?;
        // Reserve queue capacity before persistence. An unavailable worker must not
        // leave an accepted job behind, or consume a previously paused operation.
        let permit = entry
            .sender
            .clone()
            .try_reserve_owned()
            .map_err(|_| Error("DEVICE_NOT_READY"))?;
        let storage = self.storage.clone();
        // Once the journal write starts, dropping the reply must not cancel dispatch.
        // Keep the original lock through publication so shutdown and retries see
        // either the previous state or a durable, queued operation.
        tokio::task::spawn_blocking(move || {
            let id = request.operation_id().to_owned();
            let record = match admission {
                Admission::Start | Admission::Initialize => Record {
                    operation: Operation::accepted(&request),
                    request: request.clone(),
                    oled_transaction: false,
                    configuration_transaction: None,
                },
                Admission::Resume => {
                    let mut record = state.journal.operations[&id].clone();
                    record.operation.status = "accepted".into();
                    record.operation.error_code = None;
                    record
                }
            };
            let operation = record.operation.clone();
            let previous = state.journal.operations.insert(id.clone(), record);
            if storage.save_blocking(&state.journal).is_err() {
                state.storage_healthy = false;
                if let Some(paused) = previous {
                    state.journal.operations.insert(id, paused);
                } else {
                    let failed = &mut state.journal.operations.get_mut(&id).unwrap().operation;
                    failed.status = "failed".into();
                    failed.error_code = Some("STORAGE_ERROR".into());
                    let _ = storage.save_blocking(&state.journal);
                }
                return Err(Error("STORAGE_ERROR"));
            }
            let entry = state.devices.get_mut(request.device_id()).unwrap();
            entry.busy = true;
            entry.upload_pause = Some((id, watch::channel(false).0));
            permit.send(match admission {
                Admission::Start | Admission::Initialize => Job::Apply(request),
                Admission::Resume => match request {
                    Mutation::Oled(upload) => Job::ResumeOled(upload),
                    Mutation::OledEdit(edit) => Job::ResumeOledEdit(edit),
                    request => Job::ResumeConfiguration(request),
                },
            });
            state.reconcile_voice_route();
            state.emit("operation.changed", json!(operation));
            Ok(operation)
        })
        .await
        .map_err(|_| Error("STORAGE_ERROR"))?
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Start,
    Initialize,
    Resume,
}

impl State {
    fn existing_operation(&self, request: &Mutation) -> Result<Option<Operation>> {
        match self.journal.operations.get(request.operation_id()) {
            None => Ok(None),
            Some(record) if &record.request == request => Ok(Some(record.operation.clone())),
            Some(_) => Err(Error("OPERATION_ID_CONFLICT")),
        }
    }

    fn check_admission(&self, request: &Mutation, admission: Admission) -> Result<&Entry> {
        if self.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if !self.storage_healthy {
            return Err(Error("STORAGE_ERROR"));
        }
        if admission != Admission::Resume {
            if let Mutation::VoiceHandoff(edit) = request {
                self.check_handoff_host(edit, false)?;
            }
            // No silent eviction: every accepted ID remains recoverable until explicit maintenance.
            if self.journal.operations.len() >= MAX_OPERATIONS {
                return Err(Error("BUSY"));
            }
        }
        if matches!(
            request,
            Mutation::VoiceInitialization(_) | Mutation::VoiceHandoff(_)
        ) && (self.voice.active() || self.voice_reconfiguration_busy())
        {
            return Err(Error("VOICE_BUSY"));
        }
        let entry = self
            .devices
            .get(request.device_id())
            .ok_or(Error("DEVICE_NOT_FOUND"))?;
        if entry.device.connection_state != "ready" {
            return Err(Error("DEVICE_NOT_READY"));
        }
        if entry.busy {
            return Err(Error("BUSY"));
        }
        // A resumed job must re-read the hardware. Its original base belongs
        // to the previous session and cannot authorize or reject this attempt.
        if admission == Admission::Resume {
            return Ok(entry);
        }
        if matches!(
            request,
            Mutation::Lever(_) | Mutation::VoiceInitialization(_) | Mutation::VoiceHandoff(_)
        ) {
            if entry
                .device
                .information
                .as_ref()
                .map(|i| i.connection_id.as_str())
                != Some(request.base_token())
            {
                return Err(Error("CONNECTION_CHANGED"));
            }
        } else if entry.document.base_token != request.base_token() {
            return Err(Error("BASE_CONFLICT"));
        }
        if matches!(request, Mutation::Configuration(_)) {
            if !entry.lighting_supported {
                return Err(Error("UNSUPPORTED_CAPABILITY"));
            }
            if entry.document.configuration.is_none() && admission != Admission::Initialize {
                return Err(Error("INCOMPLETE_WRITE_GROUP"));
            }
        }
        Ok(entry)
    }
}
