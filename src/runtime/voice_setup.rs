use super::{Runtime, state::State};
use crate::{
    error::{Error, Result},
    voice::setup::{Mode, Preview, Request},
};
use serde_json::{Value, json};

impl State {
    fn voice_setup_preview(&self, id: &str) -> Result<Preview> {
        if self.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let entry = self.devices.get(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        if entry.device.connection_state != "ready" || !entry.desired_connected {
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
        let modes = (0..4)
            .map(|mode| {
                let key = entry
                    .document
                    .readback
                    .as_ref()
                    .and_then(|r| r.modes.iter().find(|m| m.mode == mode))
                    .and_then(|m| m.keys.iter().find(|k| k.role == "voice"));
                let saved = self.journal.voice_routes.get(id).and_then(|m| m.get(&mode));
                crate::voice::setup::observe(mode, key, saved)
            })
            .collect::<Vec<Mode>>();
        Ok(Preview {
            device_id: id.into(),
            connection_id,
            base_token: entry.document.base_token.clone(),
            modes,
        })
    }
}
impl Runtime {
    pub async fn voice_setup(&self, request: Request) -> Result<Value> {
        let mut state = self.state.lock().await;
        match request {
            Request::Prepare { device_id } => Ok(json!(state.voice_setup_preview(&device_id)?)),
            Request::Activate {
                mut baseline,
                input_device_id,
                auto_insert,
            } => {
                // Apply changed saved host choices. Everything else must still match the
                // original proposal, including its connection and observed key records.
                for mode in &mut baseline.modes {
                    mode.saved = mode.route.clone();
                }
                let current = state.voice_setup_preview(&baseline.device_id)?;
                if current != baseline {
                    return Err(Error("VOICE_SETUP_CHANGED"));
                }
                if current.modes.iter().any(|m| m.route.is_none()) {
                    return Err(Error("VOICE_SETUP_INCOMPLETE"));
                }
                let mut preferences = state.voice.view.preferences.clone();
                preferences.enabled = true;
                preferences.device_id = Some(current.device_id);
                preferences.input_device_id = Some(input_device_id);
                preferences.trigger = crate::voice::Trigger::Combined;
                preferences.auto_insert = auto_insert;
                // Connection check and enabling share one lock: a queued reconnect cannot
                // silently attach this proposal to a replacement connection.
                Ok(json!(
                    self.apply_voice_preferences(&mut state, preferences)?
                ))
            }
            Request::Apply { baseline } => {
                if state.voice.active() || state.voice_reconfiguration_busy() {
                    return Err(Error("VOICE_BUSY"));
                }
                let current = state.voice_setup_preview(&baseline.device_id)?;
                if current != baseline {
                    return Err(Error("VOICE_SETUP_CHANGED"));
                }
                let routes = current
                    .modes
                    .iter()
                    .map(|m| m.route.clone().map(|r| (m.mode, r)))
                    .collect::<Option<std::collections::BTreeMap<_, _>>>()
                    .ok_or(Error("VOICE_SETUP_INCOMPLETE"))?;
                if !state.storage_healthy {
                    return Err(Error("STORAGE_ERROR"));
                }
                let mut journal = state.journal.clone();
                journal.voice_routes.insert(current.device_id, routes);
                self.storage.save(&journal).await?;
                state.journal = journal;
                state.reconcile_voice_route();
                // This confirms host choices only; enabling the selected HID input is explicit.
                Ok(json!(state.voice.view))
            }
        }
    }
}
