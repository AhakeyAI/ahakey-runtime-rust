use super::{Runtime, state::Job};
use crate::{
    ahakey::hardware::Hardware,
    configuration::{Apply, Configuration, Scope},
    error::Error,
    operation::Mutation,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

impl Runtime {
    pub(super) async fn worker(
        self: Arc<Self>,
        id: String,
        mut hardware: Box<dyn Hardware>,
        mut receiver: mpsc::Receiver<Job>,
        mut initialize: Option<Configuration>,
        simulated: bool,
    ) {
        // Some X1 firmware does not push lever changes. Refresh only the small
        // status frame while idle; queued jobs and notifications take priority.
        let mut status_poll = tokio::time::interval(Duration::from_millis(100));
        status_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        status_poll.reset();
        let mut information_poll = tokio::time::interval(Duration::from_secs(3));
        information_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut retry = tokio::time::interval(Duration::from_secs(3));
        retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous_focus = None;
        let mut connected = false;
        let mut preview: Option<(tokio::time::Instant, String)> = None;
        let mut seed_mock = simulated;
        let mut recover_oled = self
            .state
            .lock()
            .await
            .journal
            .operations
            .values()
            .any(|record| record.operation.device_id == id && record.needs_oled_recovery());
        loop {
            let job = tokio::select! {
                biased;
                event = hardware.next_event(), if connected => {
                    match event {
                        Ok(status) => self.publish_hardware(&id, &status, hardware.information()).await,
                        Err(error) => {
                            if error.0 == "BLE_PAIRING_LOST" {
                                self.pairing.pause(&id);
                            }
                            eprintln!("Device {id}: {error}");
                            let _ = hardware.disconnect().await;
                            connected = false;
                            self.disconnected(&id).await;
                        }
                    }
                    continue;
                },
                job = receiver.recv() => match job { Some(job) => Some(job), None => break },
                _ = retry.tick(), if !connected => None,
                _ = async {
                    if let Some((deadline,_)) = &preview {tokio::time::sleep_until(*deadline).await;}
                }, if preview.is_some() => {
                    // The WebView may disappear while previewing. Never stop a different connection.
                    if let Some((_,connection))=preview.take()
                        && connected && hardware.information().is_some_and(|i|i.connection_id==connection){
                        let _ = tokio::time::timeout(Duration::from_secs(2),hardware.control(&crate::ahakey::controls::Control::StopPreview{})).await;
                    }
                    continue;
                },
                _ = status_poll.tick(), if connected && !simulated => {
                    let light={
                        let mut state = self.state.lock().await;
                        let entry = &state.devices[&id];
                        if state.stopping || entry.busy || !entry.desired_connected { continue; }
                        let multi = entry.device.presentation_slots.is_some();
                        let enabled=state.hooks.preferences.enabled && state.hooks.preferences.device_id.as_deref()==Some(&id);
                        let pending=state.devices.get_mut(&id).unwrap().pending_ide.take().filter(|_|enabled);
                        let slots=pending.map(|_|state.hooks.presentation_slots());
                        let focus=if enabled{state.hooks.focused_slot()}else{None};
                        let changed=focus!=previous_focus;
                        previous_focus=focus;
                        (pending.is_some() || changed).then(||{
                            let slots=if enabled{slots.unwrap_or_else(||state.hooks.presentation_slots())}else{[0;4]};
                            (pending, slots, focus, multi)
                        })
                    };
                    if let Some((light, slots, focus, multi)) = light {
                        let result = tokio::time::timeout(
                            Duration::from_secs(2), hardware.show_ide_state(light, slots, focus)
                        ).await;
                        if multi && matches!(result, Ok(Ok(()))) {
                            self.publish_presentation(&id, Some(slots)).await;
                        }
                    }
                    // This worker owns the transport, so an arriving user job
                    // queues behind the query. Do not clear that job's busy flag.
                    match hardware.refresh().await {
                        Ok(status) => self.publish_hardware(&id, &status, hardware.information()).await,
                        Err(error) => {
                            if error.0 == "BLE_PAIRING_LOST" {
                                self.pairing.pause(&id);
                            }
                            eprintln!("Device {id}: {error}");
                            let _ = hardware.disconnect().await;
                            connected = false;
                            self.disconnected(&id).await;
                        }
                    }
                    continue;
                },
                _ = information_poll.tick(), if connected && !simulated => {
                    hardware.refresh_information().await;
                    self.publish_information(&id, hardware.information()).await;
                    continue;
                },
            };
            match job {
                Some(Job::Shutdown) => break,
                Some(Job::ReadVoiceHandoff {
                    connection_id,
                    reply,
                }) => {
                    let result = self
                        .read_handoff_on_worker(&id, &connection_id, hardware.as_mut())
                        .await;
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    let _ = reply.send(result);
                    continue;
                }
                Some(Job::VerifyVoiceHandoff {
                    operation_id,
                    connection_id,
                    reply,
                }) => {
                    let result = self
                        .verify_handoff_on_worker(&operation_id, &connection_id, hardware.as_mut())
                        .await;
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    let _ = reply.send(result);
                    continue;
                }
                Some(Job::ReadVoiceInitialization {
                    connection_id,
                    reply,
                }) => {
                    let result = self
                        .read_initialization_on_worker(&id, &connection_id, hardware.as_mut())
                        .await;
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    let _ = reply.send(result);
                    continue;
                }
                Some(Job::VerifyVoiceInitialization {
                    operation_id,
                    connection_id,
                    reply,
                }) => {
                    let result = self
                        .verify_initialization_on_worker(
                            &operation_id,
                            &connection_id,
                            hardware.as_mut(),
                        )
                        .await;
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    let _ = reply.send(result);
                    continue;
                }
                Some(Job::Control(request, reply)) => {
                    if matches!(
                        request.control,
                        crate::ahakey::controls::Control::Reconnect {}
                    ) {
                        let result = if !connected
                            || !hardware
                                .information()
                                .is_some_and(|i| i.connection_id == request.connection_id)
                        {
                            Err(Error("CONNECTION_CHANGED"))
                        } else {
                            let _ = hardware.disconnect().await;
                            connected = false;
                            preview = None;
                            self.disconnected(&id).await;
                            retry.reset_immediately();
                            Ok(json!({"reconnecting":true}))
                        };
                        self.state.lock().await.devices.get_mut(&id).unwrap().busy = false;
                        let _ = reply.send(result);
                        continue;
                    }
                    let guard = self.start_read(&id, hardware.as_mut()).await;
                    let result = if reply.is_closed() {
                        Err(Error("CANCELLED"))
                    } else {
                        tokio::time::timeout(
                            Duration::from_secs(match request.control {
                                crate::ahakey::controls::Control::VerifyRestore { .. } => 75,
                                crate::ahakey::controls::Control::Presentation { .. } => 50,
                                _ => 14,
                            }),
                            guard.run(self.run_control(hardware.as_mut(), &request)),
                        )
                        .await
                        .unwrap_or(Err(Error("DEVICE_TIMEOUT")))
                    };
                    if result.is_ok() {
                        use crate::ahakey::controls::Control;
                        match request.control {
                            Control::Preview { .. } => {
                                preview = Some((
                                    tokio::time::Instant::now() + Duration::from_secs(5),
                                    request.connection_id.clone(),
                                ))
                            }
                            Control::StopPreview {} => preview = None,
                            Control::Presentation { multi } => {
                                self.publish_presentation(&id, multi.then_some([0; 4]))
                                    .await;
                                if multi {
                                    let mut state = self.state.lock().await;
                                    state
                                        .devices
                                        .get_mut(&id)
                                        .unwrap()
                                        .pending_ide
                                        .get_or_insert(8);
                                }
                            }
                            _ => {}
                        }
                    }
                    if matches!(
                        &result,
                        Err(Error(
                            "DEVICE_TIMEOUT"
                                | "DEVICE_DISCONNECTED"
                                | "CONNECTION_CHANGED"
                                | "RESTORE_UNCONFIRMED"
                        ))
                    ) {
                        let _ = hardware.disconnect().await;
                        connected = false;
                        self.disconnected(&id).await;
                    }
                    self.finish_read(&id, hardware.as_mut()).await;
                    let _ = reply.send(if guard.cancelled() {
                        Err(Error("READ_CANCELLED"))
                    } else {
                        result
                    });
                    continue;
                }
                Some(Job::ReadLever(reply)) => {
                    let guard = self.start_read(&id, hardware.as_mut()).await;
                    let result = tokio::time::timeout(
                        Duration::from_secs(3),
                        guard.run(hardware.refresh_lever()),
                    )
                    .await
                    .unwrap_or(Err(Error("DEVICE_TIMEOUT")));
                    if let Ok(reading) = &result {
                        if !guard.cancelled() {
                            self.publish_hardware(&id, &reading.hardware, hardware.information())
                                .await;
                        }
                    } else if !matches!(result, Err(Error("READ_CANCELLED"))) {
                        let _ = hardware.disconnect().await;
                        connected = false;
                        self.disconnected(&id).await;
                    }
                    self.finish_read(&id, hardware.as_mut()).await;
                    let _ = reply.send(if guard.cancelled() {
                        Err(Error("READ_CANCELLED"))
                    } else {
                        result
                    });
                    continue;
                }
                Some(Job::Apply(request)) => {
                    self.execute_apply(hardware.as_mut(), &request).await;
                    if matches!(request, Mutation::Oled(_) | Mutation::OledEdit(_)) {
                        recover_oled = self.state.lock().await.journal.operations
                            [request.operation_id()]
                        .needs_oled_recovery();
                    }
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    continue;
                }
                Some(Job::ResumeConfiguration(request)) => {
                    self.execute_configuration_transaction(hardware.as_mut(), &request, true)
                        .await;
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    continue;
                }
                Some(Job::ResumeOled(request)) => {
                    self.execute_oled(hardware.as_mut(), &request, true).await;
                    recover_oled = self.state.lock().await.journal.operations
                        [&request.operation_id]
                        .needs_oled_recovery();
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    continue;
                }
                Some(Job::ResumeOledEdit(request)) => {
                    self.execute_oled_edit(hardware.as_mut(), &request, true)
                        .await;
                    recover_oled = self.state.lock().await.journal.operations
                        [&request.operation_id]
                        .needs_oled_recovery();
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    continue;
                }
                Some(Job::ReadConfiguration(target)) => {
                    self.execute_read_configuration(&id, hardware.as_mut(), target)
                        .await;
                    connected =
                        self.state.lock().await.devices[&id].device.connection_state == "ready";
                    continue;
                }
                Some(Job::ReadOled(reply)) => {
                    let guard = self.start_read(&id, hardware.as_mut()).await;
                    let result = guard.run(hardware.oled_state()).await;
                    self.publish_information(&id, hardware.information()).await;
                    if result.as_ref().err().is_some_and(|error| {
                        !matches!(error.0, "UNSUPPORTED_CAPABILITY" | "READ_CANCELLED")
                    }) {
                        let _ = hardware.disconnect().await;
                        connected = false;
                        self.disconnected(&id).await;
                    }
                    self.finish_read(&id, hardware.as_mut()).await;
                    let _ = reply.send(if guard.cancelled() {
                        Err(Error("READ_CANCELLED"))
                    } else {
                        result
                    });
                    continue;
                }
                Some(Job::Disconnect) => {
                    let _ = hardware.disconnect().await;
                    connected = false;
                    self.disconnected(&id).await;
                }
                Some(Job::Connect) | None => {
                    let wanted = self.state.lock().await.devices[&id].desired_connected;
                    if !wanted || connected {
                        if job.is_some() {
                            self.state.lock().await.devices.get_mut(&id).unwrap().busy = false;
                        }
                        continue;
                    }
                    let manual = job.is_some();
                    if !manual && !self.pairing.allows_auto(&id) {
                        let mut state = self.state.lock().await;
                        let entry = state.devices.get_mut(&id).unwrap();
                        if !entry.busy && entry.device.manual_connection_required != Some(true) {
                            entry.device.manual_connection_required = Some(true);
                            let device = entry.device.clone();
                            state.emit("device.changed", json!(device));
                        }
                        continue;
                    }
                    self.set_connecting(&id).await;
                    let result = async {
                        let mut status = hardware.connect().await?;
                        if recover_oled {
                            let screen = hardware.oled_state().await?;
                            if screen
                                .entries
                                .iter()
                                .any(|entry| entry.write_state == "writing")
                            {
                                return Err(Error("RESOURCE_RECOVERY_PENDING"));
                            }
                        }
                        let configuration = match hardware.read_configuration().await {
                            Ok(configuration) => configuration,
                            Err(error)
                                if matches!(
                                    error.0,
                                    "UNSUPPORTED_CONFIGURATION" | "CONFIGURATION_CHANGED"
                                ) =>
                            {
                                eprintln!("Device {id} configuration readback: {error}");
                                None
                            }
                            Err(error) => return Err(error),
                        };
                        if let Some(configuration) = &configuration {
                            // Consume the latest status after the chunk sequence,
                            // including notifications observed during readback.
                            status = hardware.refresh().await?;
                            if let Some(brightness) = configuration.device.brightness_percent
                                && status.brightness
                                    != (1..=100).contains(&brightness).then_some(brightness)
                            {
                                return Err(Error("CONFIGURATION_CHANGED"));
                            }
                        }
                        Ok((status, configuration))
                    }
                    .await;
                    match result {
                        Ok((status, configuration)) => {
                            connected = true;
                            if manual {
                                self.pairing.verified(&id);
                            }
                            recover_oled = false;
                            if let Some(configuration) = configuration {
                                let mut state = self.state.lock().await;
                                let entry = state.devices.get_mut(&id).unwrap();
                                entry.readback_supported = true;
                                entry.document.configuration =
                                    configuration.complete_configuration();
                                entry.document.readback = Some(configuration);
                                entry.document.base_token = Uuid::new_v4().to_string();
                                state.emit("configuration.changed", json!({"deviceId": id}));
                            }
                            self.publish_hardware(&id, &status, hardware.information())
                                .await;
                            if seed_mock {
                                let mut state = self.state.lock().await;
                                state.devices.get_mut(&id).unwrap().document.configuration =
                                    Some(Configuration::mock_defaults());
                                state.emit("configuration.changed", json!({"deviceId": id}));
                                seed_mock = false;
                            }
                        }
                        Err(error) => {
                            if error.0 == "BLE_PAIRING_LOST" {
                                self.pairing.pause(&id);
                            }
                            eprintln!("Device {id}: {error}");
                            let _ = hardware.disconnect().await;
                            connected = false;
                            self.disconnected(&id).await;
                        }
                    }
                }
            }
            // Clear only a reservation for this control job, never one admitted while connecting.
            if job.is_some() {
                self.state.lock().await.devices.get_mut(&id).unwrap().busy = false;
            }
            if connected && let Some(changes) = initialize.take() {
                let base_token = self.configuration(&id).await.unwrap().base_token;
                let request = Apply {
                    operation_id: Uuid::new_v4().to_string(),
                    device_id: id.clone(),
                    base_token,
                    scope: Scope {
                        device_fields: vec!["brightnessPercent".into()],
                        modes: vec![0, 1, 2, 3],
                    },
                    changes,
                };
                match self.accept(request.into(), true).await {
                    Ok(operation) => {
                        eprintln!("Initialization accepted: {}", operation.operation_id)
                    }
                    Err(error) => eprintln!("Initialization failed: {error}"),
                }
            }
        }
        let _ = hardware.disconnect().await;
        self.disconnected(&id).await;
    }
}
