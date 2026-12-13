use super::Runtime;
use crate::{
    ahakey::{
        hardware::Hardware,
        lever::{BindingSource, Conflict, Edit, Reading, Receipt},
    },
    error::{Error, Result},
    operation::{Mutation, Operation},
};
use serde_json::json;
use std::time::Duration;

impl Runtime {
    pub async fn edit_lever(&self, request: Edit) -> Result<Operation> {
        self.accept(Mutation::Lever(request), false).await
    }
    async fn lever_session(&self, request: &Edit) -> Result<()> {
        let state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let entry = &state.devices[&request.device_id];
        if !entry.desired_connected
            || entry.device.connection_state != "ready"
            || entry
                .device
                .information
                .as_ref()
                .map(|i| i.connection_id.as_str())
                != Some(request.connection_id.as_str())
        {
            return Err(Error("CONNECTION_CHANGED"));
        }
        Ok(())
    }
    async fn observe_lever(&self, hardware: &mut dyn Hardware, request: &Edit) -> Result<Reading> {
        self.lever_session(request).await?;
        let read = tokio::time::timeout(Duration::from_secs(3), hardware.refresh_lever())
            .await
            .map_err(|_| Error("DEVICE_TIMEOUT"))??;
        self.lever_session(request).await?;
        if read.connection_id.as_deref() != Some(&request.connection_id)
            || hardware
                .information()
                .as_ref()
                .map(|i| i.connection_id.as_str())
                != Some(request.connection_id.as_str())
        {
            return Err(Error("CONNECTION_CHANGED"));
        }
        self.publish_hardware(&request.device_id, &read.hardware, hardware.information())
            .await;
        if read.bindings.as_ref().map(|b| &b.source) != Some(&BindingSource::Readback) {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        Ok(read)
    }
    async fn run_lever_edit(&self, hardware: &mut dyn Hardware, request: &Edit) -> Result<Receipt> {
        let current = self
            .observe_lever(hardware, request)
            .await?
            .bindings
            .unwrap()
            .positions;
        if current != request.baseline {
            self.state
                .lock()
                .await
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation
                .lever_conflict = Some(Conflict {
                connection_id: request.connection_id.clone(),
                current,
            });
            return Err(Error("LEVER_CONFLICT"));
        }
        let wrote = current != request.positions;
        if wrote {
            let command = hardware.lever_command(&request.positions)?;
            self.lever_session(request).await?;
            {
                let mut state = self.state.lock().await;
                // Persist possible effects before the first byte leaves the host.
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
            tokio::time::timeout(Duration::from_secs(5), hardware.write_confirmed(&command))
                .await
                .map_err(|_| Error("DEVICE_TIMEOUT"))??;
            let actual = self
                .observe_lever(hardware, request)
                .await?
                .bindings
                .unwrap()
                .positions;
            if actual != request.positions {
                return Err(Error("LEVER_READBACK_MISMATCH"));
            }
        }
        Ok(Receipt {
            connection_id: request.connection_id.clone(),
            positions: request.positions.clone(),
            wrote,
        })
    }
    pub(super) async fn execute_lever(&self, hardware: &mut dyn Hardware, request: &Edit) {
        {
            let mut state = self.state.lock().await;
            let operation = &mut state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation;
            operation.status = "running".into();
            let event = json!(operation);
            state.emit("operation.changed", event);
        }
        let result = self.run_lever_edit(hardware, request).await;
        if result.as_ref().err().is_some_and(|e| {
            !matches!(
                e.0,
                "LEVER_CONFLICT"
                    | "UNSUPPORTED_CAPABILITY"
                    | "LEVER_READBACK_MISMATCH"
                    | "INVALID_PARAMS"
            )
        }) {
            let _ = hardware.disconnect().await;
            self.disconnected(&request.device_id).await;
        }
        let mut state = self.state.lock().await;
        let operation = &mut state
            .journal
            .operations
            .get_mut(&request.operation_id)
            .unwrap()
            .operation;
        match result {
            Ok(receipt) => {
                operation.status = "completed".into();
                operation.progress = 1.0;
                operation.effect = "complete".into();
                operation.lever_receipt = Some(receipt);
            }
            Err(error) => {
                operation.status = "failed".into();
                operation.error_code = Some(error.0.into());
            }
        }
        if self.storage.save(&state.journal).await.is_err() {
            state.storage_healthy = false;
            let operation = &mut state
                .journal
                .operations
                .get_mut(&request.operation_id)
                .unwrap()
                .operation;
            operation.status = "failed".into();
            operation.effect = "unknown".into();
            operation.error_code = Some("STORAGE_ERROR".into());
            operation.lever_receipt = None;
            let _ = self.storage.save(&state.journal).await;
        }
        let entry = state.devices.get_mut(&request.device_id).unwrap();
        entry.busy = false;
        entry.upload_pause = None;
        let event = json!(state.journal.operations[&request.operation_id].operation);
        state.emit("operation.changed", event);
    }
}
