use super::*;
use crate::{
    ahakey::{
        device::AhaKey,
        hardware::Hardware,
        information::{DeviceInformation, Observation},
        state::HardwareState,
    },
    configuration::{
        Configuration, ConfigurationReadback, ReadSelection, ReadTarget,
        keymap::{KeyBaseline, KeyBinding, KeymapApply},
    },
    operation::Mutation,
    runtime::Runtime,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn voice_edit(
    preset: crate::voice::routes::Preset,
    baseline: Option<crate::voice::routes::Applied>,
) -> crate::voice::routes::Edit {
    crate::voice::routes::Edit {
        baseline,
        settings: crate::voice::routes::Settings {
            preset,
            policy: crate::voice::routes::Policy {
                long_press_threshold_ms: 700,
                ..Default::default()
            },
        },
    }
}
async fn enable_voice(runtime: &Arc<Runtime>) -> tokio::sync::mpsc::Receiver<serde_json::Value> {
    let (sender, receiver) = tokio::sync::mpsc::channel(32);
    runtime.attach_voice(sender).await;
    runtime.voice_event(serde_json::json!({"type":"permissions","microphone":"granted","speech":"granted","accessibility":true})).await;
    runtime
        .input_message(crate::input::InputMessage::State(
            crate::input::InputState {
                status: "listening".into(),
                permission: "granted".into(),
                devices: vec![crate::input::InputDevice {
                    input_device_id: "hid-42".into(),
                    name: "AhaKey".into(),
                    stable_id: Some("stable-keyboard".into()),
                    pressed_usages: vec![],
                }],
            },
        ))
        .await;
    runtime
        .configure_voice(crate::voice::Preferences {
            enabled: true,
            input_device_id: Some("hid-42".into()),
            device_id: Some("k1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    receiver
}
async fn tap(runtime: &Arc<Runtime>, usage: u32) {
    for pressed in [true, false] {
        runtime
            .input_message(crate::input::InputMessage::Key(crate::input::KeyEvent {
                input_device_id: "hid-42".into(),
                name: "AhaKey".into(),
                usage,
                pressed,
                timestamp_ms: "1".into(),
                held_ms: None,
            }))
            .await;
    }
}

#[tokio::test]
async fn host_policies_require_verified_save_and_cloud_authorization() {
    {
        use crate::voice::routes::{Preset, shortcut};
        let (dir, runtime, memory) = open().await;
        let mut commands = enable_voice(&runtime).await;
        let mut edit = request(&runtime, "explicit-custom", shortcut(109)).await;
        edit.voice = Some(voice_edit(Preset::Custom, None));
        runtime.apply_keymap(edit).await.unwrap();
        assert_eq!(done(&runtime, "explicit-custom").await.status, "completed");
        assert_eq!(
            runtime.voice().await.applied_route.unwrap().settings.preset,
            Preset::Custom
        );
        tap(&runtime, 109).await;
        assert!(commands.try_recv().is_err());
        assert_ne!(runtime.voice().await.status, "recording");
        let before = runtime.voice().await.routes["k1"][&2].clone();
        let mut edit = request(&runtime, "explicit-app", shortcut(109)).await;
        edit.voice = Some(voice_edit(Preset::AppTranscription, Some(before)));
        runtime.apply_keymap(edit).await.unwrap();
        assert_eq!(done(&runtime, "explicit-app").await.status, "completed");
        tap(&runtime, 109).await;
        assert_eq!(commands.recv().await.unwrap()["command"], "start");
        assert_eq!(
            runtime.voice().await.gesture,
            Some(crate::voice::Gesture::ShortPress)
        );
        assert_eq!(
            runtime
                .voice()
                .await
                .applied_route
                .unwrap()
                .settings
                .policy
                .long_press_threshold_ms,
            700
        );
        assert_eq!(runtime.voice().await.routes["k1"].len(), 1);
        assert!(memory.lock().unwrap().writes.iter().all(|w| w[2] == 4)); // Only host choice changed.
        runtime.shutdown().await;
        let reopened = Runtime::open(dir.path().join("journal.json"))
            .await
            .unwrap();
        // Use the actual journal filename selected by open(), asserted below by the test helper.
        drop(reopened);
    }

    {
        use crate::voice::routes::{Preset, shortcut};
        let (_dir, runtime, memory) = open().await;
        let mut edit = request(&runtime, "first-policy", shortcut(109)).await;
        edit.voice = Some(voice_edit(Preset::AppTranscription, None));
        runtime.apply_keymap(edit).await.unwrap();
        assert_eq!(done(&runtime, "first-policy").await.status, "completed");
        let original = runtime.voice().await.routes.clone();
        let written = memory.lock().unwrap().writes.len();
        let mut stale = request(&runtime, "stale-policy", shortcut(109)).await;
        stale.voice = Some(voice_edit(Preset::Custom, None));
        runtime.apply_keymap(stale).await.unwrap();
        assert_eq!(
            done(&runtime, "stale-policy").await.error_code.as_deref(),
            Some("VOICE_ROUTE_CONFLICT")
        );
        assert_eq!(
            runtime
                .operation("stale-policy")
                .await
                .unwrap()
                .voice_conflict
                .unwrap()
                .current
                .unwrap(),
            original["k1"][&2]
        );
        assert_eq!(memory.lock().unwrap().writes.len(), written);
        assert_eq!(runtime.voice().await.routes, original);
        // A separate session exercises failed hardware persistence, not an invalidated cache.
        runtime.shutdown().await;
        let (_dir, runtime, memory) = open().await;
        let mut fail = request(
            &runtime,
            "failed-policy",
            crate::configuration::Action::Consumer { usage: 207 },
        )
        .await;
        fail.voice = Some(voice_edit(Preset::SystemDictation, None));
        memory.lock().unwrap().revert = true;
        runtime.apply_keymap(fail).await.unwrap();
        assert_eq!(done(&runtime, "failed-policy").await.status, "paused");
        assert!(runtime.voice().await.routes.is_empty());
        runtime.shutdown().await;
    }

    cloud_policy_requires_account_before_device_writes_and_processes_the_physical_key_once().await;
}

async fn cloud_policy_requires_account_before_device_writes_and_processes_the_physical_key_once() {
    use crate::cloud::{Failure, Gateway, Request};
    use crate::voice::routes::{Preset, shortcut};
    use serde_json::{Value, json};
    struct Cloud;
    #[async_trait::async_trait]
    impl Gateway for Cloud {
        async fn request(
            &self,
            path: &str,
            body: Option<Value>,
            _: Option<&str>,
        ) -> std::result::Result<Value, Failure> {
            match path {
                "api/v1/auth/login" => Ok(json!({"token":"synthetic-token"})),
                "api/v1/auth/users/me" => Ok(json!({"token_valid_until":"2099-01-01T00:00:00Z"})),
                "api/v1/typeless/process" => {
                    assert_eq!(body, Some(json!({"text":"local original"})));
                    Ok(json!({"text":"processed result"}))
                }
                _ => panic!("unexpected cloud route"),
            }
        }
    }
    let (_dir, runtime, memory) = open_with_gateway(Some(Arc::new(Cloud))).await;
    for (id, expected) in [
        ("disabled-cloud", "AHATYPE_DISABLED"),
        ("logged-out-cloud", "AHATYPE_LOGIN_REQUIRED"),
    ] {
        let mut edit = request(&runtime, id, shortcut(109)).await;
        let mut host = voice_edit(Preset::AppTranscription, None);
        host.settings.policy.short_press_aha_type = true;
        edit.voice = Some(host);
        runtime.apply_keymap(edit).await.unwrap();
        assert_eq!(
            done(&runtime, id).await.error_code.as_deref(),
            Some(expected)
        );
        assert!(memory.lock().unwrap().writes.is_empty());
        runtime.read_configuration("k1").await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if runtime
                    .configuration("k1")
                    .await
                    .unwrap()
                    .read
                    .as_ref()
                    .is_some_and(|r| r.status == "completed")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        runtime
            .control_ahatype(Request::SetEnabled { enabled: true })
            .await
            .unwrap();
    }
    runtime
        .control_ahatype(Request::Login {
            phone: "test-phone".into(),
            password: "test-password".into(),
        })
        .await
        .unwrap();
    let mut commands = enable_voice(&runtime).await;
    runtime.voice_event(json!({"type":"permissions","microphone":"granted","speech":"granted","accessibility":true,"supportsProcessedText":true})).await;
    let mut preferences = runtime.voice().await.preferences;
    preferences.auto_insert = true;
    runtime.configure_voice(preferences).await.unwrap();
    let mut edit = request(&runtime, "cloud-ready", shortcut(109)).await;
    let mut host = voice_edit(Preset::AppTranscription, None);
    host.settings.policy.short_press_aha_type = true;
    edit.voice = Some(host);
    runtime.apply_keymap(edit).await.unwrap();
    assert_eq!(done(&runtime, "cloud-ready").await.status, "completed");
    tap(&runtime, 109).await;
    let start = commands.recv().await.unwrap();
    assert_eq!(start["command"], "start");
    runtime
        .control_ahatype(Request::SetEnabled { enabled: false })
        .await
        .unwrap();
    tap(&runtime, 109).await;
    assert_eq!(commands.recv().await.unwrap()["command"], "stop");
    let event = json!({"type":"final","sessionId":start["sessionId"],"text":"local original"});
    runtime.voice_event(event.clone()).await;
    assert_eq!(commands.recv().await.unwrap()["command"], "processing");
    let resolve = tokio::time::timeout(Duration::from_secs(2), commands.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolve["command"], "resolve");
    assert_eq!(resolve["text"], "processed result");
    assert_eq!(resolve["autoInsert"], true);
    runtime.voice_event(event).await;
    assert!(commands.try_recv().is_err());
    runtime.shutdown().await;
}

#[tokio::test]
async fn consumer_mode_selection_conflicts_and_commit_recovery() {
    fn_mapping_tracks_confirmed_mode_and_ignores_old_helper_replies().await;

    {
        use crate::configuration::Action;
        let (_dir, runtime, memory) = open().await;
        for (id, action) in [
            ("consumer", Action::Consumer { usage: 0xcf }),
            (
                "native",
                Action::Shortcut {
                    modifiers: vec![],
                    key_code: 109,
                },
            ),
        ] {
            runtime
                .apply_keymap(request(&runtime, id, action.clone()).await)
                .await
                .unwrap();
            let op = done(&runtime, id).await;
            assert_eq!(op.status, "completed", "{op:?}");
            let doc = runtime.configuration("k1").await.unwrap();
            assert_eq!(
                crate::configuration::keymap::KeyValue::read(doc.readback.as_ref().unwrap(), 2, 0)
                    .unwrap()
                    .action,
                action
            );
            assert!(
                memory
                    .lock()
                    .unwrap()
                    .routes
                    .iter()
                    .enumerate()
                    .all(|(mode, bytes)| mode == 2 || *bytes == f18_route())
            );
        }
        assert!(
            memory
                .lock()
                .unwrap()
                .writes
                .iter()
                .filter(|q| q[2] == 0x9e)
                .all(|q| if q[4] == 0x20 { q[5] == 2 } else { q[9] == 2 })
        );
        runtime.shutdown().await;
    }

    {
        use crate::configuration::Action;
        let (_dir, runtime, memory) = open().await;
        let proposal = request(&runtime, "stale", Action::Consumer { usage: 0xcf }).await;
        memory.lock().unwrap().routes[2] = Route::consumer(0xcf).unwrap().serialized();
        runtime.apply_keymap(proposal).await.unwrap();
        let op = done(&runtime, "stale").await;
        assert_eq!(op.error_code.as_deref(), Some("CONFIGURATION_CONFLICT"));
        assert!(memory.lock().unwrap().writes.is_empty());
        runtime.shutdown().await;
        let (_other_dir, runtime, memory) = open().await;
        memory.lock().unwrap().revert = true;
        runtime
            .apply_keymap(request(&runtime, "revert", Action::Consumer { usage: 0xcf }).await)
            .await
            .unwrap();
        let op = done(&runtime, "revert").await;
        assert_eq!(
            op.error_code.as_deref(),
            Some("CONFIGURATION_VERIFY_FAILED")
        );
        assert_ne!(op.status, "completed");
        runtime.shutdown().await;
    }

    {
        let (_dir, runtime, memory) = open().await;
        memory.lock().unwrap().lose_commit = true;
        runtime
            .apply_keymap(
                request(
                    &runtime,
                    "lost",
                    crate::configuration::Action::Consumer { usage: 0xcf },
                )
                .await,
            )
            .await
            .unwrap();
        let op = done(&runtime, "lost").await;
        assert_ne!(op.status, "completed");
        let commits = || {
            memory
                .lock()
                .unwrap()
                .writes
                .iter()
                .filter(|q| q[2] == 0x9e && q[4] == 0x22)
                .count()
        };
        assert_eq!(commits(), 1);
        runtime.connect("k1", true).await.unwrap();
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if runtime
                    .configuration("k1")
                    .await
                    .unwrap()
                    .readback
                    .is_some()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        runtime.resume_operation("lost").await.unwrap();
        let op = done(&runtime, "lost").await;
        assert_eq!(op.status, "completed", "{op:?}");
        assert_eq!(commits(), 1);
        runtime.shutdown().await;
    }

    untouched_mode_guards_are_journaled_and_rechecked_after_restart().await;
}

async fn fn_mapping_tracks_confirmed_mode_and_ignores_old_helper_replies() {
    use crate::voice::{
        function::Status,
        routes::{Preset, shortcut},
    };
    let (_dir, runtime, memory) = open().await;
    let _speech = enable_voice(&runtime).await;
    let mut mapping = runtime.input_commands().await;
    let initial = mapping.borrow_and_update().clone();
    runtime
        .input_message(crate::input::InputMessage::FnMapping(Status {
            request_id: initial.request_id,
            input_device_id: None,
            status: "disabled".into(),
        }))
        .await;
    let mut edit = request(&runtime, "fn-preset", shortcut(110)).await;
    edit.voice = Some(voice_edit(Preset::FnGlobe, None));
    runtime.apply_keymap(edit).await.unwrap();
    assert_eq!(done(&runtime, "fn-preset").await.status, "completed");
    mapping.changed().await.unwrap();
    let active = mapping.borrow_and_update().clone();
    assert_eq!(active.input_device_id.as_deref(), Some("hid-42"));
    runtime
        .input_message(crate::input::InputMessage::FnMapping(Status {
            request_id: active.request_id.clone(),
            input_device_id: active.input_device_id.clone(),
            status: "active".into(),
        }))
        .await;
    assert_eq!(runtime.voice().await.fn_mapping.status, "active");
    tap(&runtime, 110).await;
    assert_ne!(runtime.voice().await.status, "recording");
    memory.lock().unwrap().mode = 1;
    runtime.read_configuration("k1").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if runtime
                .voice()
                .await
                .route_context
                .is_some_and(|r| r.mode == 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    mapping.changed().await.unwrap();
    assert_eq!(mapping.borrow_and_update().input_device_id, None);
    runtime
        .input_message(crate::input::InputMessage::FnMapping(Status {
            request_id: active.request_id,
            input_device_id: active.input_device_id,
            status: "active".into(),
        }))
        .await;
    assert_ne!(runtime.voice().await.fn_mapping.status, "active");
    let owner = runtime.clone();
    let stopping = tokio::spawn(async move { owner.shutdown().await });
    mapping.changed().await.unwrap();
    let shutdown = mapping.borrow_and_update().clone();
    assert_eq!(shutdown.command, "shutdown");
    assert_eq!(shutdown.input_device_id, None);
    runtime
        .input_message(crate::input::InputMessage::FnMapping(Status {
            request_id: shutdown.request_id,
            input_device_id: None,
            status: "disabled".into(),
        }))
        .await;
    tokio::time::timeout(Duration::from_millis(500), stopping)
        .await
        .unwrap()
        .unwrap();
}

async fn untouched_mode_guards_are_journaled_and_rechecked_after_restart() {
    let (dir, runtime, memory) = open().await;
    memory.lock().unwrap().change_peer = true;
    runtime
        .apply_keymap(
            request(
                &runtime,
                "peer",
                crate::configuration::Action::Consumer { usage: 0xcf },
            )
            .await,
        )
        .await
        .unwrap();
    let operation = done(&runtime, "peer").await;
    assert_eq!(
        operation.error_code.as_deref(),
        Some("CONFIGURATION_VERIFY_FAILED")
    );
    let writes = memory.lock().unwrap().writes.len();
    runtime.shutdown().await;
    drop(runtime);
    let restarted = Runtime::open(dir.path().join("state.json")).await.unwrap();
    restarted
        .register(
            AhaKey {
                device_id: "k1".into(),
                name: "K1 fixture".into(),
                hardware: Box::new(Keyboard {
                    memory: memory.clone(),
                    pending: None,
                    generation: 0,
                }),
            },
            None,
            false,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if restarted
                .configuration("k1")
                .await
                .unwrap()
                .readback
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    restarted.resume_operation("peer").await.unwrap();
    let operation = done(&restarted, "peer").await;
    assert_eq!(
        operation.error_code.as_deref(),
        Some("CONFIGURATION_CONFLICT")
    );
    assert_ne!(operation.status, "completed");
    assert_eq!(memory.lock().unwrap().writes.len(), writes);
    restarted.shutdown().await;
}

struct Memory {
    mode: u8,
    routes: [[u8; 102]; 4],
    descriptions: [String; 4],
    writes: Vec<Vec<u8>>,
    buffer: Vec<u8>,
    revert: bool,
    lose_commit: bool,
    change_peer: bool,
    legacy_state: Option<u8>,
    initialization: Option<InitializationMemory>,
    handoff: Option<HandoffMemory>,
}
#[derive(Default)]
struct InitializationMemory {
    state: u8,
    handled: bool,
    attempt: u32,
    change_after_begin: bool,
    unreadable: bool,
    disconnect_on_commit: bool,
    gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}
#[derive(Default)]
struct HandoffMemory {
    legacy: bool,
    fail_opcode: Option<u8>,
    revert_after_save: bool,
    change_owner_save: bool,
    lose_owner_reply: bool,
    unreadable: bool,
    gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}
struct Keyboard {
    memory: Arc<Mutex<Memory>>,
    pending: Option<Pending>,
    generation: u64,
}
fn f18_route() -> [u8; 102] {
    let mut bytes = [0; 102];
    bytes[..5].copy_from_slice(&[0, 3, 0x73, 1, 109]);
    bytes
}
#[async_trait::async_trait]
impl CommandTransport for Keyboard {
    async fn read_voice_route(&mut self, mode: u8) -> Result<Option<Route>> {
        {
            let m = self.memory.lock().unwrap();
            if m.initialization
                .as_ref()
                .map_or(m.legacy_state.is_some(), |i| i.state == 4)
            {
                return Ok(None);
            }
        }
        Ok(Some(read_mode(self, mode).await?))
    }
    async fn read_legacy_voice_state(&mut self) -> Result<Option<u8>> {
        Ok(self.memory.lock().unwrap().legacy_state)
    }
    async fn query(&mut self, q: &[u8]) -> Result<Vec<u8>> {
        let data = self.memory.lock().unwrap();
        if data.initialization.as_ref().is_some_and(|i| i.unreadable) {
            return Err(Error("DEVICE_DISCONNECTED"));
        }
        if data.handoff.as_ref().is_some_and(|h| h.unreadable) {
            return Err(Error("DEVICE_DISCONNECTED"));
        }
        match q[2] {
            0x96 => Ok(frame(0x96, &[0, data.legacy_state.unwrap_or(0)])),
            0x9f => Ok(frame(0x9f, b"\0x1-c582-hw2-p1-1.0.1-r001")),
            0x87 => {
                assert_eq!(q[4], 0);
                let mode = q[3] as usize;
                let route = &data.routes[mode];
                let action = if route[0] == 1 || route[1] == 0 {
                    vec![0, 0]
                } else {
                    route[2..2 + route[1] as usize].to_vec()
                };
                let mut payload = vec![0, q[3], 0];
                payload.extend(action);
                payload.push(data.descriptions[mode].len() as u8);
                payload.extend(data.descriptions[mode].as_bytes());
                Ok(frame(0x87, &payload))
            }
            0x9e => {
                if q[4] == 0 && data.handoff.as_ref().is_some_and(|h| h.legacy) {
                    return Ok(frame(0x9e, &[0]));
                }
                if q[4] == 0 || q[4] == 0x30 {
                    let mut payload = vec![0, 1, q[4]];
                    payload.extend(&q[5..9]);
                    if q[4] == 0 {
                        payload.extend([3, 4]);
                    } else {
                        let i = data.initialization.as_ref().unwrap();
                        payload[0] = u8::from(!i.handled);
                        payload.push(i.state);
                        payload.extend(i.attempt.to_le_bytes());
                    }
                    return Ok(frame(0x9e, &payload));
                }
                assert_eq!(q[4], 0x10);
                let route = &data.routes[q[9] as usize];
                let mut payload = vec![0, 1, 0x10];
                payload.extend(&q[5..9]);
                payload.extend([q[9], q[10], 102, 0]);
                payload.extend(crate::oled::crc32(route).to_le_bytes());
                payload.extend(&route[q[10] as usize..(q[10] + q[11]) as usize]);
                Ok(frame(0x9e, &payload))
            }
            _ => panic!("unrelated query {q:?}"),
        }
    }
}
#[async_trait::async_trait]
impl Hardware for Keyboard {
    async fn read_voice_handoff(&mut self) -> Result<crate::voice::handoff::Snapshot> {
        super::super::handoff::read(self).await
    }
    fn voice_handoff_commands(
        &self,
        baseline: &crate::voice::handoff::Snapshot,
    ) -> Result<Vec<Vec<u8>>> {
        super::super::handoff::commands(baseline)
    }

    async fn prepare_voice_initialization(
        &mut self,
    ) -> Result<crate::voice::initialization::Preparation> {
        initialization::prepare(self).await
    }
    fn voice_initialization_commands(
        &self,
        baseline: &crate::voice::initialization::Preparation,
    ) -> Result<Vec<Vec<u8>>> {
        initialization::commands(baseline, 62)
    }
    async fn verify_voice_initialization(
        &mut self,
        baseline: &crate::voice::initialization::Preparation,
    ) -> Result<()> {
        initialization::verify(self, baseline).await
    }

    fn information(&self) -> Option<DeviceInformation> {
        let mut info = DeviceInformation::new(format!("k1-connection-{}", self.generation));
        info.capabilities.k1_routes = Observation::Supported;
        info.capabilities.consumer_routes = Observation::Supported;
        Some(info)
    }
    fn configuration_commands(&self, _: &Configuration) -> Result<Vec<Vec<u8>>> {
        panic!("must use a typed transaction")
    }
    fn configuration_plan(
        &self,
        request: &Mutation,
    ) -> Result<Option<crate::configuration::transaction::Plan>> {
        Ok(Some(connection_plan(
            super::super::commands::transaction_plan(request)?,
            Some(true),
        )?))
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.generation += 1;
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            work_mode: self.memory.lock().unwrap().mode,
            light_mode: 0,
            battery: Some(80),
            lever_position: None,
            brightness: None,
        })
    }
    async fn read_configuration(&mut self) -> Result<Option<ConfigurationReadback>> {
        self.read_selected_configuration(&ReadSelection(
            (0..4)
                .map(|mode| ReadTarget::Key { mode, index: 0 })
                .collect(),
        ))
        .await
    }
    async fn read_selected_configuration(
        &mut self,
        selection: &ReadSelection,
    ) -> Result<Option<ConfigurationReadback>> {
        super::super::readback::read_selected(self, selection).await
    }
    async fn write_confirmed(&mut self, q: &[u8]) -> Result<()> {
        let gate = self
            .memory
            .lock()
            .unwrap()
            .handoff
            .as_mut()
            .and_then(|h| h.gate.take());
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }

        let gate = if q[2] == 0x9e && q[4] == 0x20 {
            self.memory
                .lock()
                .unwrap()
                .initialization
                .as_mut()
                .and_then(|i| i.gate.take())
        } else {
            None
        };
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        let mut data = self.memory.lock().unwrap();
        data.writes.push(q.to_vec());
        if data
            .handoff
            .as_ref()
            .is_some_and(|h| h.fail_opcode == Some(q[2]))
        {
            return Err(Error("DEVICE_REJECTED"));
        }
        if q[2] == 0x96 {
            assert_eq!(q[3], 3);
            data.legacy_state = Some(3);
            let h = data.handoff.as_mut().unwrap();
            if h.lose_owner_reply {
                h.unreadable = true;
                return Err(Error("DEVICE_DISCONNECTED"));
            }
            return Ok(());
        }
        if q[2] == 0x73 && q[3] == 0x73 {
            assert_eq!(q[5], 0);
            assert_eq!(q[6], 109);
            data.routes[q[4] as usize] = f18_route();
            return Ok(());
        }

        if q[2] == 0x73 {
            assert_eq!(q[3], 0x75);
            assert_eq!(q[5], 0);
            data.descriptions[q[4] as usize] =
                String::from_utf8(q[6..q.len() - 2].to_vec()).unwrap();
            return Ok(());
        }
        if q[2] == 0x04 {
            if data.handoff.as_ref().is_some_and(|h| h.revert_after_save) {
                data.routes[2][4] = 112;
            }
            if data.handoff.as_ref().is_some_and(|h| h.change_owner_save) {
                data.legacy_state = Some(1);
            }

            if data.change_peer {
                data.routes[1] = Route::consumer(0xcf)?.serialized();
            }
            if data.revert {
                data.routes[2] = f18_route();
            }
            return Ok(());
        }
        assert_eq!(q[2], 0x9e);
        let mut payload = vec![0, 1, q[4]];
        match q[4] {
            0x20 => {
                data.buffer.clear();
                if data
                    .initialization
                    .as_ref()
                    .is_some_and(|i| i.change_after_begin)
                {
                    data.routes[3][4] = 112;
                }
                payload.extend(&q[12..16]);
                payload.extend(&q[12..16]);
                payload.extend([0, 0]);
            }
            0x21 => {
                assert_eq!(
                    data.buffer.len(),
                    u16::from_le_bytes([q[10], q[11]]) as usize
                );
                data.buffer.extend(&q[13..q.len() - 2]);
                payload.extend(&q[5..9]);
                payload.push(q[9]);
                payload.extend((data.buffer.len() as u16).to_le_bytes());
                payload.push(q[12]);
            }
            0x22 => {
                let bytes = data.buffer.clone();
                if q[9] == 0xff {
                    assert_eq!(bytes.len(), 408);
                    for (mode, chunk) in bytes.as_chunks::<102>().0.iter().enumerate() {
                        let record = *chunk;
                        Route::parse(&record).unwrap();
                        data.routes[mode] = record;
                    }
                    let i = data.initialization.as_mut().unwrap();
                    i.state = 0;
                    i.handled = true;
                    if i.disconnect_on_commit {
                        i.unreadable = true;
                        return Err(Error("DEVICE_DISCONNECTED"));
                    }
                } else {
                    let record: [u8; 102] = bytes.clone().try_into().unwrap();
                    Route::parse(&record).unwrap();
                    data.routes[q[9] as usize] = record;
                }
                payload.extend(&q[5..9]);
                payload.push(q[9]);
                payload.extend(crate::oled::crc32(&bytes).to_le_bytes());
                if std::mem::take(&mut data.lose_commit) {
                    return Err(Error("DEVICE_TIMEOUT"));
                }
            }
            _ => unreachable!(),
        }
        confirm(q, &frame(0x9e, &payload), &mut self.pending)
    }
}
async fn open() -> (tempfile::TempDir, Arc<Runtime>, Arc<Mutex<Memory>>) {
    open_with_gateway(None).await
}
async fn open_with_gateway(
    gateway: Option<Arc<dyn crate::cloud::Gateway>>,
) -> (tempfile::TempDir, Arc<Runtime>, Arc<Mutex<Memory>>) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = if let Some(gateway) = gateway {
        let cloud =
            crate::cloud::Service::with_gateway(dir.path().join("account.json"), gateway).unwrap();
        Runtime::open_with_cloud(dir.path().join("state.json"), cloud)
            .await
            .unwrap()
    } else {
        Runtime::open(dir.path().join("state.json")).await.unwrap()
    };
    let memory = Arc::new(Mutex::new(Memory {
        mode: 2,
        routes: [f18_route(); 4],
        descriptions: std::array::from_fn(|_| "Voice".into()),
        writes: vec![],
        buffer: vec![],
        revert: false,
        lose_commit: false,
        change_peer: false,
        legacy_state: None,
        initialization: None,
        handoff: None,
    }));
    runtime
        .register(
            AhaKey {
                device_id: "k1".into(),
                name: "K1 fixture".into(),
                hardware: Box::new(Keyboard {
                    memory: memory.clone(),
                    pending: None,
                    generation: 0,
                }),
            },
            None,
            false,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if runtime
                .configuration("k1")
                .await
                .unwrap()
                .readback
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    (dir, runtime, memory)
}
async fn request(runtime: &Runtime, id: &str, action: crate::configuration::Action) -> KeymapApply {
    let doc = runtime.configuration("k1").await.unwrap();
    let key =
        crate::configuration::keymap::KeyValue::read(doc.readback.as_ref().unwrap(), 2, 0).unwrap();
    KeymapApply {
        voice: None,
        operation_id: id.into(),
        device_id: "k1".into(),
        base_token: doc.base_token,
        mode: 2,
        keys: vec![KeyBinding {
            index: 0,
            action,
            description: Some("Voice".into()),
            baseline: Some(KeyBaseline::Observed {
                action: key.action,
                description: key.description,
            }),
        }],
    }
}
async fn done(runtime: &Runtime, id: &str) -> crate::operation::Operation {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let op = runtime.operation(id).await.unwrap();
            if matches!(op.status.as_str(), "completed" | "paused" | "failed") {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

async fn setup_preview(runtime: &Runtime) -> crate::voice::setup::Preview {
    serde_json::from_value(
        runtime
            .voice_setup(crate::voice::setup::Request::Prepare {
                device_id: "k1".into(),
            })
            .await
            .unwrap(),
    )
    .unwrap()
}
async fn refresh_voice_setup(runtime: &Runtime) {
    runtime.read_configuration("k1").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let doc = runtime.configuration("k1").await.unwrap();
            if doc.read.as_ref().is_some_and(|r| r.status == "completed") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn first_use_activation_follows_confirmed_routes_and_consumer_priority() {
    {
        use crate::voice::setup::Request;
        let (dir, runtime, memory) = open().await;
        let plan = setup_preview(&runtime).await;
        assert!(
            plan.modes
                .iter()
                .all(|m| m.route.as_ref().unwrap().settings.preset
                    == crate::voice::routes::Preset::AppTranscription)
        );
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../../contracts/runtime-v1/schema.json"))
                .unwrap();
        let validate = |name: &str| {
            jsonschema::validator_for(
                &serde_json::json!({"$ref":format!("#/$defs/{name}"),"$defs":schema["$defs"]}),
            )
            .unwrap()
        };
        assert!(validate("VoiceSetupPreview").is_valid(&serde_json::to_value(&plan).unwrap()));
        let request = Request::Apply { baseline: plan };
        assert!(validate("VoiceSetupRequest").is_valid(&serde_json::to_value(&request).unwrap()));
        runtime.voice_setup(request).await.unwrap();
        assert!(!runtime.voice().await.preferences.enabled);
        assert_eq!(runtime.voice().await.routes["k1"].len(), 4);
        assert!(memory.lock().unwrap().writes.is_empty());
        let mut native = enable_voice(&runtime).await;
        tap(&runtime, 109).await;
        assert_eq!(native.recv().await.unwrap()["command"], "start");
        tap(&runtime, 109).await;
        assert_eq!(native.recv().await.unwrap()["command"], "stop");
        runtime.shutdown().await;
        let restored = Runtime::open(dir.path().join("state.json")).await.unwrap();
        assert_eq!(restored.voice().await.routes["k1"].len(), 4);
        assert!(!restored.voice().await.preferences.enabled);
        restored.shutdown().await;
    }

    {
        use crate::voice::{routes::Preset, setup::Request};
        let (_dir, runtime, memory) = open().await;
        memory.lock().unwrap().legacy_state = Some(2);
        refresh_voice_setup(&runtime).await;
        let plan = setup_preview(&runtime).await;
        assert!(
            plan.modes
                .iter()
                .all(|m| m.route.as_ref().unwrap().settings.preset == Preset::SystemDictation)
        );
        runtime
            .voice_setup(Request::Apply { baseline: plan })
            .await
            .unwrap();
        let mut native = enable_voice(&runtime).await;
        assert!(runtime.voice().await.route_ready);
        tap(&runtime, 109).await;
        assert!(native.try_recv().is_err());
        assert!(memory.lock().unwrap().writes.is_empty());
        runtime.shutdown().await;
        let (_dir, runtime, memory) = open().await;
        memory.lock().unwrap().routes[1][4] = 110;
        memory.lock().unwrap().routes[0][4] = 110;
        refresh_voice_setup(&runtime).await;
        let plan = setup_preview(&runtime).await;
        assert_eq!(
            plan.modes[0].route.as_ref().unwrap().settings.preset,
            Preset::Custom
        );
        assert_eq!(
            plan.modes[1].route.as_ref().unwrap().settings.preset,
            Preset::FnGlobe
        );
        runtime.shutdown().await;
    }

    first_use_authenticated_ipc_publishes_saved_routes_before_input_enablement().await;
}

async fn first_use_authenticated_ipc_publishes_saved_routes_before_input_enablement() {
    use serde_json::json;
    let (_dir, runtime, memory) = open().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(crate::ipc::serve(
        listener,
        runtime.clone(),
        "test-token".into(),
    ));
    let mut client = setup_rpc::Client::open(&endpoint).await;
    let prepare = json!({"action":"prepare","deviceId":"k1"});
    assert_eq!(
        client.call("voice.setup", prepare.clone()).await["error"]["data"]["code"],
        "PERMISSION_DENIED"
    );
    let hello = client.hello().await;
    assert!(
        hello["result"]["methods"]
            .as_array()
            .unwrap()
            .contains(&json!("voice.setup"))
    );
    client.subscribe().await;
    assert_eq!(
        client
            .call(
                "voice.setup",
                json!({"action":"prepare","deviceId":"k1","extra":true})
            )
            .await["error"]["data"]["code"],
        "INVALID_PARAMS"
    );
    let plan = client.call("voice.setup", prepare).await["result"].clone();
    assert_eq!(plan["modes"].as_array().unwrap().len(), 4);
    let mut invalid = plan.clone();
    invalid["modes"][0]["unexpected"] = json!(true);
    assert_eq!(
        client
            .call("voice.setup", json!({"action":"apply","baseline":invalid}))
            .await["error"]["data"]["code"],
        "INVALID_PARAMS"
    );
    assert!(runtime.voice().await.routes.is_empty());
    assert_eq!(client.call("voice.setup", json!({"action":"activate","baseline":plan,"inputDeviceId":"missing-hid","autoInsert":true})).await["error"]["data"]["code"], "VOICE_SETUP_CHANGED");
    let result = client
        .call("voice.setup", json!({"action":"apply","baseline":plan}))
        .await;
    assert_eq!(result["result"]["preferences"]["enabled"], false);
    assert_eq!(
        result["result"]["routes"]["k1"].as_object().unwrap().len(),
        4
    );
    let latest = client.call("voice.get", json!({})).await;
    assert_eq!(latest["result"]["routes"], result["result"]["routes"]);
    assert!(
        client
            .events
            .iter()
            .any(|event| event["params"]["type"] == "voice.changed"
                && event["params"]["data"]["routes"] == result["result"]["routes"])
    );
    assert_eq!(client.call("voice.setup", json!({"action":"activate","baseline":plan,"inputDeviceId":"missing-hid","autoInsert":true})).await["error"]["data"]["code"], "VOICE_INPUT_REQUIRED");
    assert!(!runtime.voice().await.preferences.enabled);
    assert_eq!(runtime.voice().await.routes["k1"].len(), 4);
    assert!(memory.lock().unwrap().writes.is_empty());
    runtime
        .input_message(crate::input::InputMessage::State(
            crate::input::InputState {
                status: "listening".into(),
                permission: "granted".into(),
                devices: vec![crate::input::InputDevice {
                    input_device_id: "hid-42".into(),
                    name: "AhaKey".into(),
                    stable_id: Some("stable-keyboard".into()),
                    pressed_usages: vec![],
                }],
            },
        ))
        .await;
    let activation =
        json!({"action":"activate","baseline":plan,"inputDeviceId":"hid-42","autoInsert":false});
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../../contracts/runtime-v1/schema.json")).unwrap();
    let validator = jsonschema::validator_for(
        &json!({"$ref":"#/$defs/VoiceSetupRequest","$defs":schema["$defs"]}),
    )
    .unwrap();
    assert!(validator.is_valid(&activation));
    let enabled = client.call("voice.setup", activation).await;
    assert_eq!(enabled["result"]["preferences"]["enabled"], true);
    assert_eq!(enabled["result"]["preferences"]["inputDeviceId"], "hid-42");
    assert_eq!(enabled["result"]["preferences"]["trigger"], "combined");
    assert!(memory.lock().unwrap().writes.is_empty());
    drop(client);
    runtime.shutdown().await;
    server.abort();
}
#[tokio::test]
async fn first_use_conflicts_preserve_custom_keys_and_published_state() {
    {
        use crate::voice::{
            routes::{Preset, shortcut},
            setup::Request,
        };
        let (_dir, runtime, memory) = open().await;
        let old = setup_preview(&runtime).await;
        let mut edit = request(&runtime, "explicit-custom", shortcut(109)).await;
        edit.voice = Some(voice_edit(Preset::Custom, None));
        runtime.apply_keymap(edit).await.unwrap();
        assert_eq!(done(&runtime, "explicit-custom").await.status, "completed");
        assert_eq!(
            runtime
                .voice_setup(Request::Apply {
                    baseline: old.clone()
                })
                .await
                .unwrap_err()
                .0,
            "VOICE_SETUP_CHANGED"
        );
        let plan = setup_preview(&runtime).await;
        assert_eq!(
            plan.modes[2].route.as_ref().unwrap().settings.preset,
            Preset::Custom
        );
        let writes = memory.lock().unwrap().writes.len();
        runtime
            .voice_setup(Request::Apply { baseline: plan })
            .await
            .unwrap();
        let mut native = enable_voice(&runtime).await;
        tap(&runtime, 109).await;
        assert!(native.try_recv().is_err());
        assert_eq!(memory.lock().unwrap().writes.len(), writes);
        runtime.shutdown().await;
    }

    {
        use crate::voice::setup::Request;
        let (dir, runtime, memory) = open().await;
        let old = setup_preview(&runtime).await;
        runtime
            .voice_setup(Request::Apply {
                baseline: old.clone(),
            })
            .await
            .unwrap();
        runtime.connect("k1", false).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while runtime.subscribe().await.0["devices"][0]["connectionState"] != "disconnected" {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        runtime.connect("k1", true).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(value) = runtime
                    .voice_setup(Request::Prepare {
                        device_id: "k1".into(),
                    })
                    .await
                {
                    let fresh: crate::voice::setup::Preview =
                        serde_json::from_value(value).unwrap();
                    if fresh.connection_id != old.connection_id
                        && fresh.modes.iter().all(|m| m.route.is_some())
                    {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            runtime
                .voice_setup(Request::Apply {
                    baseline: old.clone()
                })
                .await
                .unwrap_err()
                .0,
            "VOICE_SETUP_CHANGED"
        );
        let old_activation = runtime
            .voice_setup(Request::Activate {
                baseline: old.clone(),
                input_device_id: "hid-42".into(),
                auto_insert: true,
            })
            .await;
        assert_eq!(old_activation.unwrap_err().0, "VOICE_SETUP_CHANGED");
        assert!(!runtime.voice().await.preferences.enabled);
        let fresh = setup_preview(&runtime).await;
        let routes_before_failure = runtime.voice().await.routes;
        let path = dir.path().join("state.json");
        let backup = dir.path().join("state-before-storage-failure.json");
        let existed = path.exists();
        if existed {
            std::fs::rename(&path, &backup).unwrap();
        }
        std::fs::create_dir(&path).unwrap();
        let error = runtime
            .voice_setup(Request::Apply { baseline: fresh })
            .await
            .unwrap_err();
        assert_eq!(error.0, "STORAGE_ERROR");
        assert_eq!(runtime.voice().await.routes, routes_before_failure);
        assert!(!runtime.voice().await.preferences.enabled);
        assert!(memory.lock().unwrap().writes.is_empty());
        std::fs::remove_dir(&path).unwrap();
        if existed {
            std::fs::rename(backup, path).unwrap();
        }
        runtime.shutdown().await;
    }
}

#[path = "../../../../tests/runtime/support/client.rs"]
mod setup_rpc;

#[path = "initialization_runtime_tests.rs"]
mod initialization_runtime_tests;

#[path = "handoff_runtime_tests.rs"]
mod handoff_runtime_tests;
