//! Multi-slot screen editing. Persist effects before BEGIN and each verified slot before proceeding.
use super::Runtime;
use crate::{
    ahakey::hardware::Hardware,
    error::{Error, Result},
    oled::{Baseline, Conflict, Edit, Prepared, Receipt, State},
    operation::{Mutation, Operation},
};
use serde_json::json;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

impl Runtime {
    pub async fn edit_oled(&self, mut request: Edit) -> Result<Operation> {
        request.validate()?;
        request.canonicalize();
        if let Some(record) = self
            .state
            .lock()
            .await
            .journal
            .operations
            .get(&request.operation_id)
        {
            return if record.request == Mutation::OledEdit(request.clone()) {
                Ok(record.operation.clone())
            } else {
                Err(Error("OPERATION_ID_CONFLICT"))
            };
        }
        for item in &request.items {
            let asset = self.resources.load(&item.resource_id).await?;
            if asset.info.frame_count > item.target.max_frames() {
                return Err(Error("TOO_MANY_FRAMES"));
            }
        }
        self.accept(Mutation::OledEdit(request), false).await
    }
    async fn oled_edit_session(&self, request: &Edit) -> Result<()> {
        let state = self.state.lock().await;
        let entry = state
            .devices
            .get(&request.device_id)
            .ok_or(Error("DEVICE_NOT_FOUND"))?;
        if state.stopping || !entry.desired_connected {
            return Err(Error("UPLOAD_PAUSED"));
        }
        if entry.device.connection_state != "ready" {
            return Err(Error("DEVICE_DISCONNECTED"));
        }
        Ok(())
    }
    async fn screen_read(&self, hardware: &mut dyn Hardware, request: &Edit) -> Result<State> {
        self.oled_edit_session(request).await?;
        let read = tokio::time::timeout(Duration::from_secs(65), hardware.oled_state())
            .await
            .map_err(|_| Error("DEVICE_TIMEOUT"))??;
        self.oled_edit_session(request).await?;
        if read.entries.iter().any(|e| e.write_state == "writing") {
            return Err(Error("RESOURCE_RECOVERY_PENDING"));
        }
        Ok(read)
    }
    async fn screen_conflict(&self, request: &Edit, current: Vec<Baseline>) -> Error {
        let mut state = self.state.lock().await;
        state
            .journal
            .operations
            .get_mut(&request.operation_id)
            .unwrap()
            .operation
            .oled_conflict = Some(Conflict { current });
        Error("OLED_CONFLICT")
    }
    async fn screen_receipt(&self, request: &Edit, receipt: Receipt) -> Result<()> {
        let mut state = self.state.lock().await;
        let before = state.journal.operations[&request.operation_id].clone();
        let record = state
            .journal
            .operations
            .get_mut(&request.operation_id)
            .unwrap();
        record
            .operation
            .oled_receipts
            .retain(|r| r.baseline.entry.target != receipt.baseline.entry.target);
        record.operation.oled_receipts.push(receipt);
        record.operation.progress =
            record.operation.oled_receipts.len() as f64 / request.items.len() as f64;
        record.operation.effect = "partial".into();
        record.oled_transaction = false;
        if self.storage.save(&state.journal).await.is_err() {
            state
                .journal
                .operations
                .insert(request.operation_id.clone(), before);
            state.storage_healthy = false;
            return Err(Error("STORAGE_ERROR"));
        }
        let op = json!(state.journal.operations[&request.operation_id].operation);
        state.emit("operation.changed", op);
        Ok(())
    }
    async fn run_oled_edit(
        &self,
        hardware: &mut dyn Hardware,
        request: &Edit,
        mut pause: watch::Receiver<bool>,
        resumed: bool,
    ) -> Result<()> {
        if *pause.borrow() {
            return Err(Error("UPLOAD_PAUSED"));
        }
        let mut assets = Vec::<Prepared>::new();
        for item in &request.items {
            assets.push(self.resources.load(&item.resource_id).await?);
        }
        let fresh = self.screen_read(hardware, request).await?;
        let confirmed = self.state.lock().await.journal.operations[&request.operation_id]
            .operation
            .oled_receipts
            .clone();
        let mut conflicts = Vec::new();
        // All targets are checked before the first write, including already-confirmed slots on resume.
        for (item, asset) in request.items.iter().zip(&assets) {
            let current = fresh
                .entries
                .iter()
                .find(|e| e.target == item.target)
                .ok_or(Error("DEVICE_INVALID_RESPONSE"))?;
            if !current.writable_baseline() {
                return Err(Error("DEVICE_INVALID_RESPONSE"));
            }
            let completed = current.matches_resource(&asset.info);
            let previously_confirmed = confirmed
                .iter()
                .any(|r| r.baseline.entry.target == item.target);
            if fresh.profile != item.baseline.profile
                || (!resumed && current != &item.baseline.entry)
                || (resumed
                    && !completed
                    && (previously_confirmed || current != &item.baseline.entry))
            {
                conflicts.push(Baseline {
                    profile: fresh.profile.clone(),
                    entry: current.clone(),
                });
            }
        }
        if !conflicts.is_empty() {
            return Err(self.screen_conflict(request, conflicts).await);
        }
        for (index, (item, asset)) in request.items.iter().zip(&assets).enumerate() {
            self.oled_edit_session(request).await?;
            if *pause.borrow() {
                return Err(Error("UPLOAD_PAUSED"));
            }
            let before = fresh
                .entries
                .iter()
                .find(|e| e.target == item.target)
                .unwrap()
                .clone();
            // Even a no-op target is rechecked immediately before issuing its receipt.
            // On resume its already-committed metadata is the reviewed transport baseline.
            let transport_baseline = if before.matches_resource(&asset.info) {
                Baseline {
                    profile: fresh.profile.clone(),
                    entry: before,
                }
            } else {
                item.baseline.clone()
            };
            {
                let mut state = self.state.lock().await;
                let record = state
                    .journal
                    .operations
                    .get_mut(&request.operation_id)
                    .unwrap();
                record.oled_transaction = true;
                record.operation.effect = "unknown".into();
                if self.storage.save(&state.journal).await.is_err() {
                    state
                        .journal
                        .operations
                        .get_mut(&request.operation_id)
                        .unwrap()
                        .oled_transaction = false;
                    state.storage_healthy = false;
                    return Err(Error("STORAGE_ERROR"));
                }
            }
            let (progress, mut updates) = mpsc::channel(4);
            let result = {
                let upload = hardware.upload_oled_checked(
                    &transport_baseline,
                    asset,
                    pause.clone(),
                    progress,
                );
                tokio::pin!(upload);
                loop {
                    tokio::select! {
                        result=&mut upload=>break result,
                        _=pause.changed()=>{if *pause.borrow(){break Err(Error("UPLOAD_PAUSED"));}},
                        Some(value)=updates.recv()=>{
                            let mut state=self.state.lock().await;
                            let op=&mut state.journal.operations.get_mut(&request.operation_id).unwrap().operation;
                            op.progress=(index as f64+value.clamp(0.0,0.99))/request.items.len() as f64;
                            let event=json!(op);state.emit("operation.changed",event);
                        }
                    }
                }
            };
            let actual = match result {
                Ok(actual) => actual,
                Err(error)
                    if matches!(
                        error.0,
                        "OLED_CONFLICT" | "RESOURCE_RECOVERY_PENDING" | "UNSUPPORTED_CAPABILITY"
                    ) =>
                {
                    self.state
                        .lock()
                        .await
                        .journal
                        .operations
                        .get_mut(&request.operation_id)
                        .unwrap()
                        .oled_transaction = false;
                    if error.0 == "OLED_CONFLICT" {
                        let read = self.screen_read(hardware, request).await?;
                        let current = read
                            .entries
                            .into_iter()
                            .find(|e| e.target == item.target)
                            .ok_or(Error("DEVICE_INVALID_RESPONSE"))?;
                        return Err(self
                            .screen_conflict(
                                request,
                                vec![Baseline {
                                    profile: read.profile,
                                    entry: current,
                                }],
                            )
                            .await);
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            if actual.target != item.target || !actual.matches_resource(&asset.info) {
                return Err(Error("RESOURCE_VERIFY_FAILED"));
            }
            self.screen_receipt(
                request,
                Receipt {
                    resource_id: item.resource_id.clone(),
                    baseline: Baseline {
                        profile: fresh.profile.clone(),
                        entry: actual,
                    },
                },
            )
            .await?;
        }
        Ok(())
    }
    pub(super) async fn execute_oled_edit(
        &self,
        hardware: &mut dyn Hardware,
        request: &Edit,
        resumed: bool,
    ) {
        let setup = async {
            self.oled_edit_session(request).await?;
            let mut state = self.state.lock().await;
            let entry = &state.devices[&request.device_id];
            if !resumed && entry.document.base_token != request.base_token {
                return Err(Error("BASE_CONFLICT"));
            }
            let pause = entry
                .upload_pause
                .as_ref()
                .ok_or(Error("OPERATION_NOT_PAUSED"))?
                .1
                .subscribe();
            let record = state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap();
            record.operation.status = "running".into();
            record.operation.error_code = None;
            record.operation.oled_conflict = None;
            let event = json!(record.operation);
            state.emit("operation.changed", event);
            Ok(pause)
        }
        .await;
        let result = match setup {
            Ok(pause) => self.run_oled_edit(hardware, request, pause, resumed).await,
            Err(error) => Err(error),
        };
        let armed =
            self.state.lock().await.journal.operations[&request.operation_id].oled_transaction;
        if result.is_err()
            && (armed
                || result.as_ref().err().is_some_and(|e| {
                    matches!(
                        e.0,
                        "DEVICE_TIMEOUT" | "DEVICE_DISCONNECTED" | "DEVICE_INVALID_RESPONSE"
                    )
                }))
        {
            let _ = hardware.disconnect().await;
            self.disconnected(&request.device_id).await;
        }
        let mut state = self.state.lock().await;
        let record = state
            .journal
            .operations
            .get_mut(&request.operation_id)
            .unwrap();
        let op = &mut record.operation;
        match result {
            Ok(()) => {
                op.status = "completed".into();
                op.effect = "complete".into();
                op.progress = 1.0;
                op.error_code = None;
                record.oled_transaction = false;
            }
            Err(error) => {
                op.status = if matches!(
                    error.0,
                    "OLED_CONFLICT"
                        | "BASE_CONFLICT"
                        | "UNSUPPORTED_CAPABILITY"
                        | "INVALID_PARAMS"
                        | "TOO_MANY_FRAMES"
                        | "RESOURCE_NOT_FOUND"
                        | "RESOURCE_CORRUPT"
                ) {
                    "failed"
                } else {
                    "paused"
                }
                .into();
                op.effect = if armed {
                    "unknown"
                } else if op.oled_receipts.is_empty() {
                    "none"
                } else {
                    "partial"
                }
                .into();
                op.error_code = Some(error.0.into());
            }
        }
        if self.storage.save(&state.journal).await.is_err() {
            state.storage_healthy = false;
            let op = &mut state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation;
            op.status = "paused".into();
            op.effect = "unknown".into();
            op.error_code = Some("STORAGE_ERROR".into());
        }
        let op = state.journal.operations[&request.operation_id]
            .operation
            .clone();
        let entry = state.devices.get_mut(&request.device_id).unwrap();
        entry.busy = false;
        entry.upload_pause = None;
        if !op.oled_receipts.is_empty() {
            entry.document.base_token = uuid::Uuid::new_v4().to_string();
            state.emit("oled.changed", json!({"deviceId":request.device_id}));
        }
        state.emit("operation.changed", json!(op));
    }
}
