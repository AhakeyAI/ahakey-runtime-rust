use super::{Runtime, state::Job};
use crate::{
    ahakey::{
        controls::{Control, Request},
        hardware::Hardware,
    },
    configuration::{
        ConfigurationReadback, EFFECTS, Light, ReadSelection, ReadTarget, ReadbackMode, STATES,
    },
    error::{Error, Result},
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

impl Runtime {
    pub async fn device_control(&self, request: Request) -> Result<Value> {
        self.device_control_with_id(request, None).await
    }
    pub(crate) async fn device_control_with_id(
        &self,
        request: Request,
        read_id: Option<String>,
    ) -> Result<Value> {
        request.control.validate()?;
        if read_id.is_some()
            && !matches!(
                request.control,
                Control::ReadLights { .. } | Control::ReadRestore {} | Control::ReadStandby {}
            )
        {
            return Err(Error("INVALID_PARAMS"));
        }
        let (sender, receiver) = oneshot::channel();
        {
            let mut state = self.state.lock().await;
            if state.stopping {
                return Err(Error("RUNTIME_STOPPING"));
            }
            if matches!(request.control, Control::Restore { .. })
                && (state.voice.active()
                    || state.voice_reconfiguration_busy()
                    || state
                        .hooks
                        .approvals
                        .iter()
                        .any(|a| a.decision == "pending"))
            {
                return Err(Error("BUSY"));
            }
            let entry = state
                .devices
                .get_mut(&request.device_id)
                .ok_or(Error("DEVICE_NOT_FOUND"))?;
            if !entry.desired_connected
                || entry.device.connection_state != "ready"
                || entry.device.information.as_ref().map(|i| &i.connection_id)
                    != Some(&request.connection_id)
            {
                return Err(Error("CONNECTION_CHANGED"));
            }
            if entry.busy {
                return Err(Error("BUSY"));
            }
            entry
                .sender
                .try_send(Job::Control(request, sender))
                .map_err(|_| Error("BUSY"))?;
            entry.active_read = read_id.map(super::readback::ActiveRead::new);
            entry.busy = true;
        }
        receiver.await.map_err(|_| Error("DEVICE_DISCONNECTED"))?
    }

    pub(super) async fn run_control(
        &self,
        hw: &mut dyn Hardware,
        request: &Request,
    ) -> Result<Value> {
        let id = &request.device_id;
        let session = |hw: &dyn Hardware| {
            hw.information()
                .is_some_and(|i| i.connection_id == request.connection_id)
        };
        if !session(hw) {
            return Err(Error("CONNECTION_CHANGED"));
        }
        let result = hw.control(&request.control).await;
        if matches!(request.control, Control::Restore { .. }) {
            self.state.lock().await.invalidate(id);
        }
        if !session(hw) {
            return Err(Error("CONNECTION_CHANGED"));
        }
        if let Control::ReadLights { mode } | Control::Light { mode, .. } = request.control {
            let mut state = self.state.lock().await;
            let entry = state.devices.get_mut(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
            if entry
                .active_read
                .as_ref()
                .is_some_and(|read| read.cancelled())
            {
                // The worker still handles transport errors, but this read no longer owns the cache.
                return result;
            }
            let doc = &mut entry.document;
            let full_read = matches!(request.control, Control::ReadLights { .. });
            let selection = ReadSelection(vec![ReadTarget::Lights { mode }]);
            if let Ok(response) = &result {
                let effects = if full_read {
                    let values = response["effects"]
                        .as_array()
                        .filter(|v| v.len() == STATES.len())
                        .ok_or(Error("DEVICE_INVALID_RESPONSE"))?;
                    Some(
                        values
                            .iter()
                            .zip(STATES)
                            .map(|(v, name)| {
                                let effect = v
                                    .as_u64()
                                    .and_then(|index| EFFECTS.get(index as usize))
                                    .ok_or(Error("DEVICE_INVALID_RESPONSE"))?;
                                Ok(Light {
                                    state: name.into(),
                                    effect: effect.to_string(),
                                })
                            })
                            .collect::<Result<Vec<_>>>()?,
                    )
                } else {
                    None
                };
                let update = |lights: &mut Vec<Light>| {
                    if let Some(effects) = &effects {
                        *lights = effects.clone();
                    } else if let Control::Light {
                        state: index,
                        effect,
                        ..
                    } = request.control
                        && let Some(light) = lights
                            .iter_mut()
                            .find(|l| l.state == STATES[index as usize])
                    {
                        light.effect = EFFECTS[effect as usize].into();
                    }
                };
                if let Some(config) = doc.configuration.as_mut()
                    && let Some(data) = config.modes.iter_mut().find(|m| m.mode == mode)
                {
                    update(&mut data.lights);
                }
                if let Some(lights) = effects.as_ref() {
                    let observed = ConfigurationReadback {
                        modes: vec![ReadbackMode {
                            mode,
                            keys: vec![],
                            lights: lights.clone(),
                        }],
                        ..Default::default()
                    };
                    selection.merge(doc.readback.get_or_insert_default(), observed);
                } else if let Some(readback) = doc.readback.as_mut()
                    && let Some(data) = readback.modes.iter_mut().find(|m| m.mode == mode)
                {
                    update(&mut data.lights);
                }
                if doc.configuration.is_none() {
                    doc.configuration = doc
                        .readback
                        .as_ref()
                        .and_then(|r| r.complete_configuration());
                }
            } else {
                if let Some(readback) = doc.readback.as_mut() {
                    selection.clear(readback);
                }
                doc.configuration = None;
            }
            doc.base_token = uuid::Uuid::new_v4().to_string();
            state.emit("configuration.changed", json!({"deviceId":id}));
        }
        let value = result?;
        if let Control::Mode { .. } = request.control {
            let status = hw.refresh().await?;
            self.publish_hardware(id, &status, hw.information()).await;
        }
        Ok(value)
    }
}
