//! Resumable field writes. Journal before effects, pause only between complete fields.
use super::Runtime;
use crate::{
    ahakey::hardware::Hardware,
    configuration::{
        keymap::{KeyBaseline, KeyConflict, KeyValue},
        patch::{BrightnessBaseline, BrightnessConflict},
        transaction::{Checkpoint, Field, Plan},
    },
    error::{Error, Result},
    operation::{ConfigurationProgress, Mutation},
};
use serde_json::json;
use std::time::Duration;
use tokio::sync::watch;

impl Runtime {
    async fn checkpoint(&self, id: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        if self.storage.save(&state.journal).await.is_err() {
            state.storage_healthy = false;
            return Err(Error("STORAGE_ERROR"));
        }
        let operation = state.journal.operations[id].operation.clone();
        state.emit("operation.changed", json!(operation));
        Ok(())
    }
    pub(super) async fn execute_configuration_transaction(
        &self,
        hardware: &mut dyn Hardware,
        request: &Mutation,
        resumed: bool,
    ) {
        let id = request.device_id();
        let operation_id = request.operation_id();
        let planned = hardware.configuration_plan(request);
        let support: Vec<_> = planned
            .as_ref()
            .ok()
            .and_then(|plan| plan.as_ref())
            .map(|plan| {
                plan.groups
                    .iter()
                    .map(|group| {
                        hardware.selected_readback_support(
                            &crate::configuration::ReadSelection::for_groups(std::slice::from_ref(
                                group,
                            )),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let initialized = async {
            let plan = planned?.ok_or(Error("UNSUPPORTED_CAPABILITY"))?;
            let mut state = self.state.lock().await;
            if let Mutation::Keymap(keys) = request
                && let Some(edit) = &keys.voice
                && state.journal.voice_routes.get(id).and_then(|modes| modes.get(&keys.mode)) != edit.baseline.as_ref() {
                let current = state.journal.voice_routes.get(id).and_then(|modes| modes.get(&keys.mode)).cloned();
                state.journal.operations.get_mut(operation_id).unwrap().operation.voice_conflict =
                    Some(crate::voice::routes::Conflict { mode: keys.mode, current });
                return Err(Error("VOICE_ROUTE_CONFLICT"));
            }
            if let Mutation::Keymap(keys) = request
                && keys.voice.as_ref().is_some_and(|edit| edit.settings.preset == crate::voice::routes::Preset::FnGlobe) {
                if !state.voice.view.preferences.enabled || state.voice.view.preferences.device_id.as_deref() != Some(id)
                    || state.input.status != "listening" || state.voice.view.preferences.input_device_id.is_none() {
                    return Err(Error("VOICE_INPUT_REQUIRED"));
                }
                if !["disabled", "active", "conflict"].contains(&state.voice.view.fn_mapping.status.as_str()) {
                    return Err(Error("VOICE_FN_UNAVAILABLE"));
                }
            }
            if let Mutation::Keymap(keys) = request
                && keys.voice.as_ref().is_some_and(|edit| edit.settings.policy.short_press_aha_type || edit.settings.policy.long_press_aha_type) {
                if !state.ahatype.enabled { return Err(Error("AHATYPE_DISABLED")); }
                if !state.ahatype.logged_in { return Err(Error("AHATYPE_LOGIN_REQUIRED")); }
            }
            let entry = &state.devices[id];
            if entry.device.connection_state != "ready" {
                return Err(Error("DEVICE_NOT_READY"));
            }
            if !resumed && entry.document.base_token != request.base_token() {
                return Err(Error("BASE_CONFLICT"));
            }
            let pause = entry
                .upload_pause
                .as_ref()
                .ok_or(Error("OPERATION_NOT_PAUSED"))?
                .1
                .subscribe();
            let before: Vec<_> = plan
                .groups
                .iter()
                .map(|g| {
                    if let Mutation::Patch(patch) = request
                        && let Some(baseline) = &patch.brightness_baseline
                    {
                        return match baseline {
                            BrightnessBaseline::Observed { value } => Some(json!(value)),
                            BrightnessBaseline::Unverified => None,
                        };
                    }
                    if let Mutation::Keymap(keys) = request
                        && let Some(key) = keys.keys.first()
                        && let Some(baseline) = &key.baseline
                    {
                        return baseline.value().and_then(|value| match g.field {
                            Field::Action(_, _) => Some(json!(value.action)),
                            Field::Description(_, _) => Some(json!(value.description)),
                            _ => None,
                        });
                    }
                    entry
                        .document
                        .readback
                        .as_ref()
                        .and_then(|r| g.field.observe(r))
                })
                .collect();
            let explicit_observed = matches!(request, Mutation::Patch(patch) if matches!(patch.brightness_baseline, Some(BrightnessBaseline::Observed { .. })))
                || matches!(request, Mutation::Keymap(keys) if keys.keys.iter().any(|key| matches!(key.baseline, Some(KeyBaseline::Observed { .. }))));
            let verify_fields: Vec<_> = before.iter().zip(&support).map(|(before,support)|
                explicit_observed || before.is_some() || *support == crate::ahakey::information::Observation::Supported
                || (entry.readback_supported && *support != crate::ahakey::information::Observation::Unsupported)
            ).collect();
            let readback_required = verify_fields.iter().any(|required| *required);
            let record = state.journal.operations.get_mut(operation_id).unwrap();
            if !resumed {
                record.configuration_transaction = Some(Checkpoint {
                    before,
                    acknowledged: vec![false; plan.groups.len()],
                    in_flight: None,
                    save_acknowledged: false,
                    readback_required,
                    verify_fields,
                    voice_guard_values: None,
                });
                record.operation.configuration_progress = Some(ConfigurationProgress {
                    fields_total: plan.groups.len(),
                    fields_acknowledged: 0,
                    fields_verified: 0,
                    phase: "writing".into(),
                    save_acknowledged: false,
                });
            }
            let checkpoint = record
                .configuration_transaction
                .as_ref()
                .ok_or(Error("OPERATION_NOT_PAUSED"))?;
            if checkpoint.before.len() != plan.groups.len()
                || checkpoint.acknowledged.len() != plan.groups.len()
            {
                return Err(Error("STORAGE_CORRUPT"));
            }
            record.operation.status = "running".into();
            record.operation.error_code = None;
            record.operation.keymap_conflict = None;
            record.operation.voice_conflict = None;
            record.operation.brightness_conflict = None;
            record.operation.effect = if resumed { "unknown" } else { "none" }.into();
            record
                .operation
                .configuration_progress
                .as_mut()
                .unwrap()
                .phase = if resumed { "verifying" } else { "writing" }.into();
            if resumed {
                record
                    .operation
                    .configuration_progress
                    .as_mut()
                    .unwrap()
                    .fields_verified = 0;
            }
            Ok((plan, pause))
        }
        .await;
        let (plan, pause) = match initialized {
            Ok(value) => value,
            Err(error) => {
                self.finish_apply(request, Some(error), resumed).await;
                return;
            }
        };
        let result = async {
            self.checkpoint(operation_id).await?;
            self.run_configuration_transaction(hardware, request, &plan, pause, resumed)
                .await
        }
        .await;
        if result.as_ref().is_err_and(|e| {
            matches!(
                e.0,
                "DEVICE_TIMEOUT" | "DEVICE_DISCONNECTED" | "DEVICE_INVALID_RESPONSE"
            )
        }) {
            let _ = hardware.disconnect().await;
            self.disconnected(id).await;
        }
        // A rejected first preflight has not changed the keyboard. It is a terminal
        // proposal, not a partially applied transaction to resume without review.
        let rejected_preflight = !resumed
            && result.as_ref().is_err_and(|error| {
                matches!(
                    error.0,
                    "CONFIGURATION_CONFLICT" | "CONFIGURATION_UNVERIFIABLE"
                )
            })
            && self.state.lock().await.journal.operations[operation_id]
                .operation
                .effect
                == "none";
        let paused = result.is_err() && !rejected_preflight;
        self.finish_apply(request, result.err(), paused).await;
    }
    async fn run_configuration_transaction(
        &self,
        hardware: &mut dyn Hardware,
        request: &Mutation,
        plan: &Plan,
        pause: watch::Receiver<bool>,
        resumed: bool,
    ) -> Result<()> {
        let operation_id = request.operation_id();
        let mut skip = vec![false; plan.groups.len()];
        if *pause.borrow() {
            return Err(Error("CONFIGURATION_PAUSED"));
        }
        let mut verify_fields = {
            let state = self.state.lock().await;
            let checkpoint = state.journal.operations[operation_id]
                .configuration_transaction
                .as_ref()
                .unwrap();
            if resumed {
                vec![true; plan.groups.len()]
            } else if checkpoint.verify_fields.is_empty() {
                vec![checkpoint.readback_required; plan.groups.len()]
            } else {
                if checkpoint.verify_fields.len() != plan.groups.len() {
                    return Err(Error("STORAGE_CORRUPT"));
                }
                checkpoint.verify_fields.clone()
            }
        };
        // Typed K1 commits are never an ACK-only compatibility write.
        for (required, group) in verify_fields.iter_mut().zip(&plan.groups) {
            if group
                .commands
                .iter()
                .any(|command| command.get(2) == Some(&0x9e))
            {
                *required = true;
            }
        }
        let verification_groups: Vec<_> = plan
            .groups
            .iter()
            .zip(&verify_fields)
            .filter(|(_, required)| **required)
            .map(|(group, _)| group.clone())
            .collect();
        let mut selection = crate::configuration::ReadSelection::for_groups(&verification_groups);
        for mode in &plan.voice_guard_modes {
            let target = crate::configuration::ReadTarget::Key {
                mode: *mode,
                index: 0,
            };
            if !selection.0.contains(&target) {
                selection.0.push(target);
            }
        }
        let required = !verification_groups.is_empty() || !plan.voice_guard_modes.is_empty();
        if required {
            {
                let mut state = self.state.lock().await;
                state
                    .journal
                    .operations
                    .get_mut(operation_id)
                    .unwrap()
                    .operation
                    .configuration_progress
                    .as_mut()
                    .unwrap()
                    .phase = "verifying".into();
            }
            self.checkpoint(operation_id).await?;
            let read = tokio::time::timeout(
                Duration::from_secs(50),
                hardware.read_selected_configuration(&selection),
            )
            .await
            .unwrap_or(Err(Error("DEVICE_TIMEOUT")))?
            .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
            let mut state = self.state.lock().await;
            let record = state.journal.operations.get_mut(operation_id).unwrap();
            let brightness_conflict = if let Mutation::Patch(patch) = request
                && patch.brightness_baseline.is_some()
            {
                let conflict = BrightnessConflict {
                    current: read
                        .device
                        .brightness_percent
                        .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?,
                };
                if !resumed
                    && !matches!(patch.brightness_baseline,
                    Some(BrightnessBaseline::Observed { value }) if value == conflict.current)
                {
                    record.operation.brightness_conflict = Some(conflict);
                    return Err(Error("CONFIGURATION_CONFLICT"));
                }
                Some(conflict)
            } else {
                None
            };
            let key_conflict = if let Mutation::Keymap(keys) = request
                && let Some(key) = keys.keys.first()
                && key.baseline.is_some()
            {
                Some(KeyConflict {
                    mode: keys.mode,
                    index: key.index,
                    current: KeyValue::read(&read, keys.mode, key.index)
                        .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?,
                })
            } else {
                None
            };
            if !resumed && let Some(conflict) = &key_conflict {
                let Mutation::Keymap(keys) = request else {
                    unreachable!()
                };
                let expected = keys.keys[0]
                    .baseline
                    .as_ref()
                    .unwrap()
                    .value()
                    .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
                if conflict.current != expected {
                    record.operation.keymap_conflict = key_conflict;
                    return Err(Error("CONFIGURATION_CONFLICT"));
                }
            }
            let checkpoint = record.configuration_transaction.as_mut().unwrap();
            // Validate every field before writing any: a third value is an external conflict.
            for (index, group) in plan.groups.iter().enumerate() {
                if !verify_fields[index] {
                    continue;
                }
                let current = group
                    .field
                    .observe(&read)
                    .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
                if current == group.desired {
                    skip[index] = true;
                } else {
                    let before = checkpoint.before[index]
                        .as_ref()
                        .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
                    if before != &current {
                        record.operation.keymap_conflict = key_conflict;
                        record.operation.brightness_conflict = brightness_conflict;
                        return Err(Error("CONFIGURATION_CONFLICT"));
                    }
                }
            }
            if !plan.voice_guard_modes.is_empty() {
                let values =
                    crate::configuration::transaction::voice_guards(&read, &plan.voice_guard_modes)
                        .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
                if resumed {
                    let expected = checkpoint
                        .voice_guard_values
                        .as_ref()
                        .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
                    if expected != &values {
                        return Err(Error("CONFIGURATION_CONFLICT"));
                    }
                } else {
                    checkpoint.voice_guard_values = Some(values);
                }
            }
            checkpoint.acknowledged = skip.clone();
            checkpoint.in_flight = None;
            // If any field needs rewriting, an earlier save ACK cannot cover the new write.
            if skip.iter().any(|v| !v) {
                checkpoint.save_acknowledged = false;
            }
            let progress = record.operation.configuration_progress.as_mut().unwrap();
            progress.fields_verified = skip.iter().filter(|v| **v).count();
            progress.fields_acknowledged = progress.fields_verified;
            progress.save_acknowledged = checkpoint.save_acknowledged;
            progress.phase = "writing".into();
            drop(state);
            self.checkpoint(operation_id).await?;
        }
        for (index, group) in plan.groups.iter().enumerate() {
            if *pause.borrow() {
                return Err(Error("CONFIGURATION_PAUSED"));
            }
            if skip[index] {
                continue;
            }
            {
                let mut state = self.state.lock().await;
                let record = state.journal.operations.get_mut(operation_id).unwrap();
                record.configuration_transaction.as_mut().unwrap().in_flight = Some(index);
                record.operation.effect = "unknown".into();
            }
            self.checkpoint(operation_id).await?;
            // No pause between the two frames that replace a key's action layer.
            for command in &group.commands {
                hardware.write_confirmed(command).await?;
            }
            {
                let mut state = self.state.lock().await;
                let record = state.journal.operations.get_mut(operation_id).unwrap();
                let checkpoint = record.configuration_transaction.as_mut().unwrap();
                checkpoint.in_flight = None;
                checkpoint.acknowledged[index] = true;
                let count = checkpoint.acknowledged.iter().filter(|v| **v).count();
                record
                    .operation
                    .configuration_progress
                    .as_mut()
                    .unwrap()
                    .fields_acknowledged = count;
                record.operation.progress = count as f64 / (plan.groups.len() + 1) as f64;
                record.operation.effect = "partial".into();
            }
            self.checkpoint(operation_id).await?;
        }
        if *pause.borrow() {
            return Err(Error("CONFIGURATION_PAUSED"));
        }
        // Readable firmware must verify field values before the save command. Legacy firmware
        // stays ACK-only and exposes zero verified fields; it cannot silently claim readback.
        if required {
            {
                let mut state = self.state.lock().await;
                state
                    .journal
                    .operations
                    .get_mut(operation_id)
                    .unwrap()
                    .operation
                    .configuration_progress
                    .as_mut()
                    .unwrap()
                    .phase = "verifying".into();
            }
            self.checkpoint(operation_id).await?;
            let read = tokio::time::timeout(
                Duration::from_secs(50),
                hardware.read_selected_configuration(&selection),
            )
            .await
            .unwrap_or(Err(Error("DEVICE_TIMEOUT")))?
            .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
            self.verify_voice_guards(operation_id, &read, &plan.voice_guard_modes)
                .await?;
            for group in &verification_groups {
                if group.field.observe(&read).as_ref() != Some(&group.desired) {
                    return Err(Error("CONFIGURATION_VERIFY_FAILED"));
                }
            }
            let mut state = self.state.lock().await;
            state
                .journal
                .operations
                .get_mut(operation_id)
                .unwrap()
                .operation
                .configuration_progress
                .as_mut()
                .unwrap()
                .fields_verified = verification_groups.len();
        }
        if *pause.borrow() {
            return Err(Error("CONFIGURATION_PAUSED"));
        }
        if !self.state.lock().await.journal.operations[operation_id]
            .configuration_transaction
            .as_ref()
            .unwrap()
            .save_acknowledged
        {
            {
                let mut state = self.state.lock().await;
                let operation = &mut state
                    .journal
                    .operations
                    .get_mut(operation_id)
                    .unwrap()
                    .operation;
                operation.configuration_progress.as_mut().unwrap().phase = "saving".into();
                operation.effect = "unknown".into();
            }
            self.checkpoint(operation_id).await?;
            hardware.write_confirmed(&plan.save).await?;
            {
                let mut state = self.state.lock().await;
                let record = state.journal.operations.get_mut(operation_id).unwrap();
                record
                    .configuration_transaction
                    .as_mut()
                    .unwrap()
                    .save_acknowledged = true;
                record
                    .operation
                    .configuration_progress
                    .as_mut()
                    .unwrap()
                    .save_acknowledged = true;
            }
            self.checkpoint(operation_id).await?;
        }
        if required {
            {
                let mut state = self.state.lock().await;
                let progress = state
                    .journal
                    .operations
                    .get_mut(operation_id)
                    .unwrap()
                    .operation
                    .configuration_progress
                    .as_mut()
                    .unwrap();
                progress.phase = "verifying".into();
                progress.fields_verified = 0;
            }
            self.checkpoint(operation_id).await?;
            // A save ACK can still accompany firmware normalization or a reverted field.
            // Only the observation after save may become the next write's baseline.
            let read = tokio::time::timeout(
                Duration::from_secs(50),
                hardware.read_selected_configuration(&selection),
            )
            .await
            .unwrap_or(Err(Error("DEVICE_TIMEOUT")))?
            .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
            self.verify_voice_guards(operation_id, &read, &plan.voice_guard_modes)
                .await?;
            for group in &verification_groups {
                if group.field.observe(&read).as_ref() != Some(&group.desired) {
                    return Err(Error("CONFIGURATION_VERIFY_FAILED"));
                }
            }
            let mut state = self.state.lock().await;
            state
                .journal
                .operations
                .get_mut(operation_id)
                .unwrap()
                .operation
                .configuration_progress
                .as_mut()
                .unwrap()
                .fields_verified = verification_groups.len();
            let entry = state.devices.get_mut(request.device_id()).unwrap();
            let mut observed = entry.document.readback.take().unwrap_or_default();
            selection.merge(&mut observed, read);
            entry.document.configuration = observed.complete_configuration();
            entry.document.readback = Some(observed);
        }
        Ok(())
    }
}

impl Runtime {
    async fn verify_voice_guards(
        &self,
        operation_id: &str,
        read: &crate::configuration::ConfigurationReadback,
        modes: &[u8],
    ) -> Result<()> {
        if modes.is_empty() {
            return Ok(());
        }
        let current = crate::configuration::transaction::voice_guards(read, modes)
            .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
        let state = self.state.lock().await;
        let expected = state.journal.operations[operation_id]
            .configuration_transaction
            .as_ref()
            .and_then(|checkpoint| checkpoint.voice_guard_values.as_ref())
            .ok_or(Error("CONFIGURATION_UNVERIFIABLE"))?;
        if expected != &current {
            return Err(Error("CONFIGURATION_VERIFY_FAILED"));
        }
        Ok(())
    }
}
