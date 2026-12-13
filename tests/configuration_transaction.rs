use ahakey_runtime_rust::{
    ahakey::{device::AhaKey, hardware::Hardware, state::HardwareState},
    configuration::{
        Action, Configuration, ConfigurationReadback, ReadbackDevice, ReadbackKey, ReadbackMode,
        keymap::{KeyBinding, KeymapApply},
        patch::{ConfigurationPatch, DescriptionPatch},
        transaction::Plan,
    },
    error::{Error, Result},
    operation::{Mutation, Operation},
    runtime::Runtime,
};
use async_trait::async_trait;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct Device {
    config: Arc<Mutex<Configuration>>,
    writes: Arc<Mutex<Vec<Vec<u8>>>>,
    block_at: Arc<AtomicUsize>,
    fail_at: Arc<AtomicUsize>,
    gate: Arc<Semaphore>,
    reads: Arc<AtomicUsize>,
    revert_voice_on_save: bool,
    revert_brightness_on_save: bool,
    readable: bool,
    legacy_key: bool,
    fail_full_reads: Arc<AtomicBool>,
    component_unavailable: Arc<AtomicBool>,
    selected_reads: Arc<Mutex<Vec<Vec<ahakey_runtime_rust::configuration::ReadTarget>>>>,
}
impl Device {
    fn capture(&self) -> Result<Option<ConfigurationReadback>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if !self.readable {
            return Ok(None);
        }
        let config = self.config.lock().unwrap().clone();
        Ok(Some(ConfigurationReadback {
            device: ReadbackDevice {
                brightness_percent: Some(config.device.brightness_percent),
                task_light_mode: None,
            },
            modes: config
                .modes
                .into_iter()
                .map(|m| ReadbackMode {
                    mode: m.mode,
                    lights: m.lights,
                    keys: m
                        .keys
                        .into_iter()
                        .filter(|k| !(self.legacy_key && m.mode == 0 && k.role == "approve"))
                        .map(|k| ReadbackKey {
                            role: k.role,
                            action: Some(k.action),
                            description: Some(k.description),
                            raw_binding: vec![],
                            voice_route: None,
                            legacy_voice_state: None,
                            raw_description: None,
                            read_status: Some(0),
                        })
                        .collect(),
                })
                .collect(),
        }))
    }

    fn new() -> Self {
        Self {
            config: Arc::new(Mutex::new(Configuration::mock_defaults())),
            writes: Default::default(),
            block_at: Arc::new(AtomicUsize::new(1)),
            fail_at: Arc::new(AtomicUsize::new(0)),
            gate: Arc::new(Semaphore::new(0)),
            reads: Arc::new(AtomicUsize::new(0)),
            revert_voice_on_save: false,
            revert_brightness_on_save: false,
            readable: true,
            legacy_key: false,
            fail_full_reads: Default::default(),
            component_unavailable: Default::default(),
            selected_reads: Default::default(),
        }
    }
    fn device(&self) -> AhaKey {
        AhaKey {
            device_id: "transaction-x1".into(),
            name: "X1".into(),
            hardware: Box::new(self.clone()),
        }
    }
}
#[async_trait]
impl Hardware for Device {
    fn information(&self) -> Option<ahakey_runtime_rust::ahakey::information::DeviceInformation> {
        if !self.legacy_key {
            return None;
        }
        let mut info = ahakey_runtime_rust::ahakey::information::DeviceInformation::new(
            "partial-device".into(),
        );
        info.capabilities.fields.insert(
            "key:0:1".into(),
            ahakey_runtime_rust::ahakey::information::Observation::Unsupported,
        );
        Some(info)
    }

    fn configuration_plan(&self, request: &Mutation) -> Result<Option<Plan>> {
        ahakey_runtime_rust::ahakey::x1::commands::transaction_plan(request).map(Some)
    }
    fn configuration_commands(&self, request: &Configuration) -> Result<Vec<Vec<u8>>> {
        ahakey_runtime_rust::protocol::x1::configuration_commands(request)
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            brightness: Some(self.config.lock().unwrap().device.brightness_percent),
            work_mode: 0,
            light_mode: 0,
            battery: Some(80),
            lever_position: Some(1),
        })
    }
    async fn read_configuration(&mut self) -> Result<Option<ConfigurationReadback>> {
        if self.fail_full_reads.load(Ordering::SeqCst) {
            return Err(Error("UNRELATED_QUERY_FAILED"));
        }
        self.capture()
    }
    async fn read_selected_configuration(
        &mut self,
        selection: &ahakey_runtime_rust::configuration::ReadSelection,
    ) -> Result<Option<ConfigurationReadback>> {
        self.selected_reads
            .lock()
            .unwrap()
            .push(selection.0.clone());
        if self.component_unavailable.load(Ordering::SeqCst) {
            return Ok(None);
        }
        Ok(self.capture()?.map(|read| selection.project(read)))
    }
    async fn write_confirmed(&mut self, command: &[u8]) -> Result<()> {
        let count = {
            let mut writes = self.writes.lock().unwrap();
            writes.push(command.to_vec());
            writes.len()
        };
        if count == self.block_at.load(Ordering::SeqCst) {
            self.gate.acquire().await.unwrap().forget();
        }
        {
            let mut config = self.config.lock().unwrap();
            match command[2] {
                0x85 => config.device.brightness_percent = command[3],
                0x73 => {
                    let key = &mut config.modes[command[4] as usize].keys[command[5] as usize];
                    let payload = &command[6..command.len() - 2];
                    match command[3] {
                        0x75 => key.description = String::from_utf8(payload.to_vec()).unwrap(),
                        0x73 if !payload.is_empty() => {
                            key.action = Action::Shortcut {
                                modifiers: vec![],
                                key_code: payload[0],
                            }
                        }
                        0x73 | 0x74 => key.action = Action::Disabled {},
                        _ => unreachable!(),
                    }
                }
                0x84 => {
                    for (index, light) in config.modes[command[3] as usize]
                        .lights
                        .iter_mut()
                        .enumerate()
                    {
                        light.effect = ahakey_runtime_rust::configuration::EFFECTS
                            [command[index + 4] as usize]
                            .into();
                    }
                }
                0x04 if self.revert_brightness_on_save => {
                    config.device.brightness_percent = 40;
                }
                0x04 if self.revert_voice_on_save => {
                    config.modes[0].keys[0].action = Action::Disabled {};
                }
                0x04 => {}
                _ => unreachable!(),
            }
        }
        if count == self.fail_at.load(Ordering::SeqCst) {
            Err(Error("DEVICE_TIMEOUT"))
        } else {
            Ok(())
        }
    }
}
async fn ready(runtime: &Runtime) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if runtime.subscribe().await.0["devices"][0]["connectionState"] == "ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn stopped(runtime: &Runtime, id: &str) -> Operation {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let op = runtime.operation(id).await.unwrap();
            if op.terminal() || op.status == "paused" {
                break op;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
async fn first_write(device: &Device) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !device.writes.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn open(path: std::path::PathBuf, device: &Device) -> Arc<Runtime> {
    let runtime = Runtime::open(path).await.unwrap();
    runtime
        .register(device.device(), None, false)
        .await
        .unwrap();
    ready(&runtime).await;
    runtime
}
async fn patch(runtime: &Runtime, id: &str) {
    let base = runtime
        .configuration("transaction-x1")
        .await
        .unwrap()
        .base_token;
    runtime
        .patch_configuration(ConfigurationPatch {
            operation_id: id.into(),
            device_id: "transaction-x1".into(),
            base_token: base,
            brightness_percent: Some(62),
            brightness_baseline: None,
            descriptions: vec![DescriptionPatch {
                mode: 0,
                index: 1,
                description: "Continue".into(),
            }],
        })
        .await
        .unwrap();
}

fn editor_key(device: &Device) -> serde_json::Value {
    let key = &device.config.lock().unwrap().modes[0].keys[1];
    serde_json::json!({"kind":"observed", "action":key.action, "description":key.description})
}

async fn editor_request(runtime: &Runtime, id: &str, baseline: serde_json::Value) -> KeymapApply {
    serde_json::from_value(serde_json::json!({
        "operationId":id, "deviceId":"transaction-x1",
        "baseToken":runtime.configuration("transaction-x1").await.unwrap().base_token,
        "mode":0, "keys":[{"index":1,
            "action":{"type":"shortcut","modifiers":[],"keyCode":5},
            "description":"Accept", "baseline":baseline}]
    }))
    .unwrap()
}

#[tokio::test]
async fn editor_baseline_survives_cache_refresh_and_returns_the_conflicting_key() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let baseline = editor_key(&device);
    device.config.lock().unwrap().modes[0].keys[1].description = "External".into();
    runtime.read_configuration("transaction-x1").await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let document = runtime.configuration("transaction-x1").await.unwrap();
            if document.read.is_some_and(|read| read.status == "completed") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime
        .apply_keymap(editor_request(&runtime, "editor-conflict", baseline).await)
        .await
        .unwrap();
    let result = stopped(&runtime, "editor-conflict").await;
    assert_eq!(result.error_code.as_deref(), Some("CONFIGURATION_CONFLICT"));
    assert_eq!(result.effect, "none");
    assert!(device.writes.lock().unwrap().is_empty());
    let result = serde_json::to_value(result).unwrap();
    assert_eq!(
        result["keymapConflict"]["current"]["description"],
        "External"
    );
    assert_eq!(result["keymapConflict"]["index"], 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn editor_saves_action_and_description_together_and_verifies_both() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let before = device.config.lock().unwrap().clone();
    runtime
        .apply_keymap(editor_request(&runtime, "editor-save", editor_key(&device)).await)
        .await
        .unwrap();
    let result = stopped(&runtime, "editor-save").await;
    assert_eq!(result.status, "completed");
    let progress = result.configuration_progress.unwrap();
    assert_eq!((progress.fields_total, progress.fields_verified), (2, 2));
    assert!(progress.save_acknowledged);
    let mut expected = before;
    expected.modes[0].keys[1].action = Action::Shortcut {
        modifiers: vec![],
        key_code: 5,
    };
    expected.modes[0].keys[1].description = "Accept".into();
    assert_eq!(*device.config.lock().unwrap(), expected);
    let writes = device.writes.lock().unwrap().clone();
    assert_eq!(writes.iter().filter(|w| w[2] == 0x04).count(), 1);
    assert!(
        writes
            .iter()
            .filter(|w| w[2] == 0x73)
            .all(|w| w[4..6] == [0, 1])
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn editor_overwrite_is_bound_to_the_reviewed_value_and_rechecks_again() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let reviewed = editor_key(&device);
    // Another app changes the description after the user's overwrite review.
    device.config.lock().unwrap().modes[0].keys[1].description = "Changed again".into();
    runtime
        .apply_keymap(editor_request(&runtime, "review-stale", reviewed).await)
        .await
        .unwrap();
    let conflict = stopped(&runtime, "review-stale").await;
    assert_eq!(
        conflict.error_code.as_deref(),
        Some("CONFIGURATION_CONFLICT")
    );
    assert!(device.writes.lock().unwrap().is_empty());
    // Reconfirm precisely that new value; the rejected operation invalidated the cache.
    runtime
        .apply_keymap(editor_request(&runtime, "review-current", editor_key(&device)).await)
        .await
        .unwrap();
    assert_eq!(
        stopped(&runtime, "review-current").await.status,
        "completed"
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn editor_unverified_confirmation_cannot_bypass_a_readable_key() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    runtime
        .apply_keymap(
            editor_request(
                &runtime,
                "no-baseline",
                serde_json::json!({"kind":"unverified"}),
            )
            .await,
        )
        .await
        .unwrap();
    let result = stopped(&runtime, "no-baseline").await;
    assert_eq!(
        result.error_code.as_deref(),
        Some("CONFIGURATION_UNVERIFIABLE")
    );
    assert_eq!(result.effect, "none");
    assert!(device.writes.lock().unwrap().is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn editor_legacy_confirmation_has_only_ack_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let mut device = Device::new();
    device.readable = false;
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    runtime
        .apply_keymap(
            editor_request(
                &runtime,
                "legacy-editor",
                serde_json::json!({"kind":"unverified"}),
            )
            .await,
        )
        .await
        .unwrap();
    let result = stopped(&runtime, "legacy-editor").await;
    assert_eq!(result.status, "completed");
    let progress = result.configuration_progress.unwrap();
    assert_eq!(
        (progress.fields_acknowledged, progress.fields_verified),
        (2, 0)
    );
    assert!(progress.save_acknowledged);
    assert!(
        runtime
            .configuration("transaction-x1")
            .await
            .unwrap()
            .readback
            .is_none()
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn editor_description_only_change_preserves_the_action_without_rewriting_it() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let mut request = editor_request(&runtime, "only-description", editor_key(&device)).await;
    request.keys[0].description = Some("Reviewed".into());
    request.keys[0].action = device.config.lock().unwrap().modes[0].keys[1]
        .action
        .clone();
    runtime.apply_keymap(request).await.unwrap();
    assert_eq!(
        stopped(&runtime, "only-description").await.status,
        "completed"
    );
    let writes = device.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0][2..6], [0x73, 0x75, 0, 1]);
    assert_eq!(writes[1][2], 0x04);
    runtime.shutdown().await;
}

#[tokio::test]
async fn websocket_editor_requires_baseline_and_delivers_the_typed_conflict_receipt() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let request = editor_request(&runtime, "wire-editor", editor_key(&device)).await;
    device.config.lock().unwrap().modes[0].keys[1].description = "External".into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(ahakey_runtime_rust::ipc::serve(
        listener,
        runtime.clone(),
        "token".into(),
    ));
    let (mut socket, _) = connect_async(endpoint).await.unwrap();
    let mut missing_baseline = json!(request);
    missing_baseline["keys"][0]
        .as_object_mut()
        .unwrap()
        .remove("baseline");
    for (id, method, params) in [
        (
            "hello",
            "runtime.hello",
            json!({"protocol":{"major":1,"minor":0},"client":{"name":"editor-test","version":"1","kind":"studio"},"token":"token"}),
        ),
        ("invalid", "keymap.edit", missing_baseline),
        ("apply", "keymap.edit", json!(request)),
        (
            "receipt",
            "operation.get",
            json!({"operationId":"wire-editor"}),
        ),
    ] {
        if id == "receipt" {
            stopped(&runtime, "wire-editor").await;
        }
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let Message::Text(text) = socket.next().await.unwrap().unwrap() else {
            panic!("response")
        };
        let reply: Value = serde_json::from_str(&text).unwrap();
        if id == "invalid" {
            assert!(reply.get("error").is_some());
        } else {
            assert!(reply.get("error").is_none(), "{reply}");
        }
        if id == "receipt" {
            assert_eq!(
                reply["result"]["keymapConflict"]["current"]["description"],
                "External"
            );
            assert_eq!(reply["result"]["effect"], "none");
        }
    }
    assert!(device.writes.lock().unwrap().is_empty());
    socket.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
    runtime.shutdown().await;
}

#[tokio::test]
async fn first_write_checks_the_device_before_overwriting_an_external_key_edit() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let baseline = runtime.configuration("transaction-x1").await.unwrap();
    let external = Action::Shortcut {
        modifiers: vec![],
        key_code: 20,
    };
    device.config.lock().unwrap().modes[0].keys[1].action = external.clone();
    runtime
        .apply_keymap(KeymapApply {
            voice: None,
            operation_id: "first-write-conflict".into(),
            device_id: "transaction-x1".into(),
            base_token: baseline.base_token,
            mode: 0,
            keys: vec![KeyBinding {
                description: None,
                baseline: None,
                index: 1,
                action: Action::Shortcut {
                    modifiers: vec![],
                    key_code: 21,
                },
            }],
        })
        .await
        .unwrap();
    let operation = stopped(&runtime, "first-write-conflict").await;
    assert_eq!(
        operation.error_code.as_deref(),
        Some("CONFIGURATION_CONFLICT")
    );
    assert_eq!(
        operation.effect, "none",
        "a rejected preflight has no write effects"
    );
    assert!(device.writes.lock().unwrap().is_empty());
    assert_eq!(
        device.config.lock().unwrap().modes[0].keys[1].action,
        external
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn first_write_checks_every_target_before_writing_the_first_field() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let brightness = device.config.lock().unwrap().device.brightness_percent;
    device.config.lock().unwrap().modes[0].keys[1].description = "External".into();
    patch(&runtime, "first-patch-conflict").await;
    let operation = stopped(&runtime, "first-patch-conflict").await;
    assert_eq!(
        operation.error_code.as_deref(),
        Some("CONFIGURATION_CONFLICT")
    );
    assert!(
        device.writes.lock().unwrap().is_empty(),
        "a later conflicting field must prevent an earlier brightness write"
    );
    assert_eq!(
        device.config.lock().unwrap().device.brightness_percent,
        brightness
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn first_write_preserves_external_edits_outside_the_target_fields() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    device.config.lock().unwrap().modes[3].keys[2].description = "Keep external".into();
    patch(&runtime, "unrelated-edit").await;
    assert_eq!(
        stopped(&runtime, "unrelated-edit").await.status,
        "completed"
    );
    let config = device.config.lock().unwrap().clone();
    assert_eq!(config.modes[3].keys[2].description, "Keep external");
    assert_eq!(config.modes[0].keys[1].description, "Continue");
    assert_eq!(config.device.brightness_percent, 62);
    runtime.shutdown().await;
}

#[tokio::test]
async fn successive_keymaps_keep_a_fresh_verified_readback_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    for mode in 0..2 {
        let before = runtime.configuration("transaction-x1").await.unwrap();
        assert!(before.readback.is_some());
        let id = format!("verified-keymap-{mode}");
        let action = Action::Shortcut {
            modifiers: vec![],
            key_code: 109,
        };
        runtime
            .apply_keymap(KeymapApply {
                voice: None,
                operation_id: id.clone(),
                device_id: "transaction-x1".into(),
                base_token: before.base_token,
                mode,
                keys: vec![KeyBinding {
                    description: None,
                    baseline: None,
                    index: 0,
                    action: action.clone(),
                }],
            })
            .await
            .unwrap();
        let operation = stopped(&runtime, &id).await;
        assert_eq!(operation.status, "completed");
        let progress = operation.configuration_progress.unwrap();
        assert!(progress.save_acknowledged);
        assert_eq!(progress.fields_verified, 1);
        let fresh = runtime.configuration("transaction-x1").await.unwrap();
        assert_eq!(
            fresh.readback.unwrap().modes[mode as usize].keys[0].action,
            Some(action)
        );
    }
    assert_eq!(
        device.reads.load(Ordering::SeqCst),
        7,
        "connect plus preflight, pre-save and post-save reads for both writes"
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn save_ack_cannot_complete_a_keymap_that_reverts_during_save() {
    let directory = tempfile::tempdir().unwrap();
    let mut device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    device.revert_voice_on_save = true;
    let runtime = open(directory.path().join("state.json"), &device).await;
    // Invalidating the failed baseline must not downgrade the next write to ACK-only.
    for attempt in 0..2 {
        if attempt > 0 {
            runtime.read_configuration("transaction-x1").await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if runtime
                        .configuration("transaction-x1")
                        .await
                        .unwrap()
                        .read
                        .is_some_and(|read| read.status == "completed")
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
        let base_token = runtime
            .configuration("transaction-x1")
            .await
            .unwrap()
            .base_token;
        runtime
            .apply_keymap(KeymapApply {
                voice: None,
                operation_id: format!("save-reverted-voice-{attempt}"),
                device_id: "transaction-x1".into(),
                base_token,
                mode: 0,
                keys: vec![KeyBinding {
                    description: None,
                    baseline: None,
                    index: 0,
                    action: Action::Shortcut {
                        modifiers: vec![],
                        key_code: 109,
                    },
                }],
            })
            .await
            .unwrap();
        let operation = stopped(&runtime, &format!("save-reverted-voice-{attempt}")).await;
        assert_eq!(operation.status, "paused");
        assert_eq!(
            operation.error_code.as_deref(),
            Some("CONFIGURATION_VERIFY_FAILED")
        );
        let progress = operation.configuration_progress.unwrap();
        assert!(progress.save_acknowledged);
        assert_eq!(progress.fields_verified, 0);
        assert!(
            runtime
                .configuration("transaction-x1")
                .await
                .unwrap()
                .configuration
                .is_none()
        );
        if attempt == 0 {
            let writes = device.writes.lock().unwrap().len();
            let base_token = runtime
                .configuration("transaction-x1")
                .await
                .unwrap()
                .base_token;
            runtime
                .apply_keymap(KeymapApply {
                    voice: None,
                    operation_id: "unreviewed-retry".into(),
                    device_id: "transaction-x1".into(),
                    base_token,
                    mode: 0,
                    keys: vec![KeyBinding {
                        description: None,
                        baseline: None,
                        index: 0,
                        action: Action::Shortcut {
                            modifiers: vec![],
                            key_code: 109,
                        },
                    }],
                })
                .await
                .unwrap();
            let retry = stopped(&runtime, "unreviewed-retry").await;
            assert_eq!(retry.status, "failed");
            assert_eq!(
                retry.error_code.as_deref(),
                Some("CONFIGURATION_UNVERIFIABLE")
            );
            assert_eq!(retry.effect, "none");
            assert_eq!(device.writes.lock().unwrap().len(), writes);
        }
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn pause_survives_restart_and_resume_skips_verified_field_then_saves() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let device = Device::new();
    let runtime = open(path.clone(), &device).await;
    let original = device.config.lock().unwrap().clone();
    patch(&runtime, "resume-fields").await;
    first_write(&device).await;
    runtime.pause_operation("resume-fields").await.unwrap();
    device.gate.add_permits(1);
    let paused = stopped(&runtime, "resume-fields").await;
    assert_eq!(paused.status, "paused");
    assert_eq!(
        paused.configuration_progress.unwrap().fields_acknowledged,
        1
    );
    assert_eq!(device.writes.lock().unwrap().len(), 1);
    runtime.shutdown().await;
    drop(runtime);
    let runtime = open(path, &device).await;
    assert_eq!(
        runtime.operation("resume-fields").await.unwrap().status,
        "paused"
    );
    assert_eq!(
        device.writes.lock().unwrap().len(),
        1,
        "no replay on startup"
    );
    runtime.resume_operation("resume-fields").await.unwrap();
    let complete = stopped(&runtime, "resume-fields").await;
    assert_eq!(complete.status, "completed");
    let progress = complete.configuration_progress.unwrap();
    assert_eq!(progress.fields_verified, 2);
    assert!(progress.save_acknowledged);
    let writes = device.writes.lock().unwrap().clone();
    assert_eq!(
        writes.iter().map(|c| c[2]).collect::<Vec<_>>(),
        [0x85, 0x73, 0x04]
    );
    let mut expected = original;
    expected.device.brightness_percent = 62;
    expected.modes[0].keys[1].description = "Continue".into();
    assert_eq!(*device.config.lock().unwrap(), expected);
    assert!(device.reads.load(Ordering::SeqCst) >= 4);
    runtime.shutdown().await;
}

#[tokio::test]
async fn pause_finishes_clear_set_pair_and_does_not_start_next_key() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    let runtime = open(directory.path().join("state.json"), &device).await;
    let base = runtime
        .configuration("transaction-x1")
        .await
        .unwrap()
        .base_token;
    runtime
        .apply_keymap(KeymapApply {
            voice: None,
            operation_id: "keys".into(),
            device_id: "transaction-x1".into(),
            base_token: base,
            mode: 0,
            keys: vec![
                KeyBinding {
                    description: None,
                    baseline: None,
                    index: 0,
                    action: Action::Shortcut {
                        modifiers: vec![],
                        key_code: 9,
                    },
                },
                KeyBinding {
                    description: None,
                    baseline: None,
                    index: 1,
                    action: Action::Shortcut {
                        modifiers: vec![],
                        key_code: 10,
                    },
                },
            ],
        })
        .await
        .unwrap();
    first_write(&device).await;
    runtime.pause_operation("keys").await.unwrap();
    device.gate.add_permits(1);
    assert_eq!(stopped(&runtime, "keys").await.status, "paused");
    assert_eq!(device.writes.lock().unwrap().len(), 2);
    runtime.resume_operation("keys").await.unwrap();
    assert_eq!(stopped(&runtime, "keys").await.status, "completed");
    assert_eq!(
        device.writes.lock().unwrap().len(),
        5,
        "two frames per key plus one save; first key not replayed"
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn external_change_pauses_before_any_resume_write_and_preserves_newer_value() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    let runtime = open(directory.path().join("state.json"), &device).await;
    patch(&runtime, "conflict").await;
    first_write(&device).await;
    runtime.pause_operation("conflict").await.unwrap();
    device.gate.add_permits(1);
    stopped(&runtime, "conflict").await;
    device.config.lock().unwrap().modes[0].keys[1].description = "External edit".into();
    runtime.resume_operation("conflict").await.unwrap();
    let conflict = stopped(&runtime, "conflict").await;
    assert_eq!(conflict.status, "paused");
    assert_eq!(
        conflict.error_code.as_deref(),
        Some("CONFIGURATION_CONFLICT")
    );
    assert_eq!(device.writes.lock().unwrap().len(), 1);
    assert_eq!(
        device.config.lock().unwrap().modes[0].keys[1].description,
        "External edit"
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn lost_ack_is_reconciled_from_device_without_replaying_successful_field() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    device.fail_at.store(1, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    patch(&runtime, "lost-ack").await;
    let paused = stopped(&runtime, "lost-ack").await;
    assert_eq!(paused.status, "paused");
    assert_eq!(paused.effect, "unknown");
    ready(&runtime).await;
    runtime.resume_operation("lost-ack").await.unwrap();
    assert_eq!(stopped(&runtime, "lost-ack").await.status, "completed");
    assert_eq!(
        device
            .writes
            .lock()
            .unwrap()
            .iter()
            .map(|c| c[2])
            .collect::<Vec<_>>(),
        [0x85, 0x73, 0x04]
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn in_flight_journal_recovers_as_paused_and_never_replays_without_resume() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let device = Device::new();
    let runtime = open(path.clone(), &device).await;
    patch(&runtime, "interrupted").await;
    first_write(&device).await;
    // This is the durable file at the crash boundary, before a field's ACK arrives.
    let crash_bytes = std::fs::read(&path).unwrap();
    let crash: serde_json::Value = serde_json::from_slice(&crash_bytes).unwrap();
    assert_eq!(
        crash["operations"]["interrupted"]["configuration_transaction"]["in_flight"],
        0
    );
    runtime.pause_operation("interrupted").await.unwrap();
    device.gate.add_permits(1);
    stopped(&runtime, "interrupted").await;
    runtime.shutdown().await;
    drop(runtime);
    std::fs::write(&path, crash_bytes).unwrap();
    let runtime = open(path, &device).await;
    let recovered = runtime.operation("interrupted").await.unwrap();
    assert_eq!(recovered.status, "paused");
    assert_eq!(recovered.effect, "unknown");
    assert_eq!(recovered.error_code.as_deref(), Some("RUNTIME_RESTARTED"));
    assert_eq!(device.writes.lock().unwrap().len(), 1);
    runtime.resume_operation("interrupted").await.unwrap();
    assert_eq!(stopped(&runtime, "interrupted").await.status, "completed");
    assert_eq!(
        device
            .writes
            .lock()
            .unwrap()
            .iter()
            .map(|c| c[2])
            .collect::<Vec<_>>(),
        [0x85, 0x73, 0x04]
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn lost_save_ack_retries_save_only_after_readback() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    device.fail_at.store(3, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    patch(&runtime, "save-ack").await;
    let paused = stopped(&runtime, "save-ack").await;
    assert_eq!(paused.status, "paused");
    assert!(!paused.configuration_progress.unwrap().save_acknowledged);
    ready(&runtime).await;
    runtime.resume_operation("save-ack").await.unwrap();
    let complete = stopped(&runtime, "save-ack").await;
    assert_eq!(complete.status, "completed");
    assert!(complete.configuration_progress.unwrap().save_acknowledged);
    assert_eq!(
        device
            .writes
            .lock()
            .unwrap()
            .iter()
            .map(|c| c[2])
            .collect::<Vec<_>>(),
        [0x85, 0x73, 0x04, 0x04]
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn websocket_can_pause_and_resume_configuration_under_the_original_id() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    let runtime = open(directory.path().join("state.json"), &device).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(ahakey_runtime_rust::ipc::serve(
        listener,
        runtime.clone(),
        "test-token".into(),
    ));
    let (mut socket, _) = connect_async(endpoint).await.unwrap();
    patch(&runtime, "wire-control").await;
    first_write(&device).await;
    for (method, params) in [
        (
            "runtime.hello",
            json!({"protocol":{"major":1,"minor":0},"client":{"name":"transaction-test","version":"1","kind":"studio"},"token":"test-token"}),
        ),
        ("operation.pause", json!({"operationId":"wire-control"})),
        ("operation.resume", json!({"operationId":"wire-control"})),
    ] {
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":method,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let Message::Text(text) = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        else {
            panic!("response")
        };
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert!(reply.get("error").is_none(), "{reply}");
        if method == "operation.pause" {
            assert_eq!(reply["result"]["configurationProgress"]["fieldsTotal"], 2);
            device.gate.add_permits(1);
            assert_eq!(stopped(&runtime, "wire-control").await.status, "paused");
        }
    }
    assert_eq!(stopped(&runtime, "wire-control").await.status, "completed");
    assert_eq!(device.writes.lock().unwrap().len(), 3);
    socket.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
    runtime.shutdown().await;
}

#[tokio::test]
async fn scoped_configuration_verifies_all_groups_and_keeps_other_modes_unchanged() {
    use ahakey_runtime_rust::configuration::{Apply, Scope};
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let mut expected = device.config.lock().unwrap().clone();
    expected.device.brightness_percent = 44;
    for (index, key) in expected.modes[2].keys.iter_mut().enumerate() {
        key.action = Action::Shortcut {
            modifiers: vec![],
            key_code: 10 + index as u8,
        };
        key.description = format!("key{index}");
    }
    expected.modes[2].lights[3].effect = "rainbowWave".into();
    let base = runtime
        .configuration("transaction-x1")
        .await
        .unwrap()
        .base_token;
    runtime
        .apply(Apply {
            operation_id: "whole-mode".into(),
            device_id: "transaction-x1".into(),
            base_token: base,
            scope: Scope {
                device_fields: vec!["brightnessPercent".into()],
                modes: vec![2],
            },
            changes: Configuration {
                device: expected.device.clone(),
                modes: vec![expected.modes[2].clone()],
            },
        })
        .await
        .unwrap();
    let complete = stopped(&runtime, "whole-mode").await;
    assert_eq!(complete.status, "completed");
    let progress = complete.configuration_progress.unwrap();
    assert_eq!(progress.fields_total, 10);
    assert_eq!(progress.fields_verified, 10);
    assert_eq!(*device.config.lock().unwrap(), expected);
    assert_eq!(
        device
            .writes
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c[2] == 0x04)
            .count(),
        1
    );
    runtime.shutdown().await;
}

async fn brightness_request(
    runtime: &Runtime,
    id: &str,
    baseline: serde_json::Value,
) -> ConfigurationPatch {
    serde_json::from_value(serde_json::json!({
        "operationId":id,"deviceId":"transaction-x1",
        "baseToken":runtime.configuration("transaction-x1").await.unwrap().base_token,
        "brightnessPercent":62,"brightnessBaseline":baseline
    }))
    .unwrap()
}

#[tokio::test]
async fn brightness_editor_freezes_baseline_and_rechecks_reviewed_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let initial = device.config.lock().unwrap().device.brightness_percent;
    device.config.lock().unwrap().device.brightness_percent = 41;
    let request = brightness_request(
        &runtime,
        "brightness-conflict",
        serde_json::json!({"kind":"observed","value":initial}),
    )
    .await;
    request.validate_brightness_editor().unwrap();
    runtime.patch_configuration(request).await.unwrap();
    let op = stopped(&runtime, "brightness-conflict").await;
    assert_eq!(op.error_code.as_deref(), Some("CONFIGURATION_CONFLICT"));
    assert_eq!(op.effect, "none");
    assert_eq!(op.brightness_conflict.unwrap().current, 41);
    assert!(device.writes.lock().unwrap().is_empty());
    device.config.lock().unwrap().device.brightness_percent = 42;
    runtime
        .patch_configuration(
            brightness_request(
                &runtime,
                "brightness-reviewed",
                serde_json::json!({"kind":"observed","value":41}),
            )
            .await,
        )
        .await
        .unwrap();
    let op = stopped(&runtime, "brightness-reviewed").await;
    assert_eq!(op.brightness_conflict.unwrap().current, 42);
    assert!(device.writes.lock().unwrap().is_empty());
    let before = device.config.lock().unwrap().clone();
    runtime
        .patch_configuration(
            brightness_request(
                &runtime,
                "brightness-confirmed",
                serde_json::json!({"kind":"observed","value":42}),
            )
            .await,
        )
        .await
        .unwrap();
    let op = stopped(&runtime, "brightness-confirmed").await;
    assert_eq!(op.status, "completed");
    let progress = op.configuration_progress.unwrap();
    assert!(progress.save_acknowledged);
    assert_eq!((progress.fields_total, progress.fields_verified), (1, 1));
    let mut expected = before;
    expected.device.brightness_percent = 62;
    assert_eq!(*device.config.lock().unwrap(), expected);
    assert_eq!(
        device
            .writes
            .lock()
            .unwrap()
            .iter()
            .map(|c| c[2])
            .collect::<Vec<_>>(),
        vec![0x85, 0x04]
    );
    runtime.shutdown().await;
    let reopened = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    assert_eq!(
        reopened
            .operation("brightness-conflict")
            .await
            .unwrap()
            .brightness_conflict
            .unwrap()
            .current,
        41
    );
    reopened.shutdown().await;
}

#[tokio::test]
async fn brightness_unverified_requires_review_when_firmware_is_readable() {
    for readable in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut device = Device::new();
        device.readable = readable;
        device.block_at.store(0, Ordering::SeqCst);
        let runtime = open(directory.path().join("state.json"), &device).await;
        let request = brightness_request(
            &runtime,
            "brightness-legacy",
            serde_json::json!({"kind":"unverified"}),
        )
        .await;
        runtime.patch_configuration(request).await.unwrap();
        let op = stopped(&runtime, "brightness-legacy").await;
        if readable {
            assert_eq!(op.error_code.as_deref(), Some("CONFIGURATION_CONFLICT"));
            assert!(op.brightness_conflict.is_some());
            assert!(device.writes.lock().unwrap().is_empty());
        } else {
            assert_eq!(op.status, "completed");
            let progress = op.configuration_progress.unwrap();
            assert_eq!(progress.fields_verified, 0);
            assert!(progress.save_acknowledged);
        }
        runtime.shutdown().await;
    }
}

#[tokio::test]
async fn brightness_save_ack_cannot_substitute_for_post_save_verification() {
    let directory = tempfile::tempdir().unwrap();
    let mut device = Device::new();
    device.revert_brightness_on_save = true;
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let initial = device.config.lock().unwrap().device.brightness_percent;
    runtime
        .patch_configuration(
            brightness_request(
                &runtime,
                "reverted-brightness",
                serde_json::json!({"kind":"observed","value":initial}),
            )
            .await,
        )
        .await
        .unwrap();
    let op = stopped(&runtime, "reverted-brightness").await;
    assert_eq!(
        op.error_code.as_deref(),
        Some("CONFIGURATION_VERIFY_FAILED")
    );
    assert_eq!(op.effect, "unknown");
    let progress = op.configuration_progress.unwrap();
    assert!(progress.save_acknowledged);
    assert_eq!(progress.fields_verified, 0);
    assert_eq!(device.config.lock().unwrap().device.brightness_percent, 40);
    runtime.shutdown().await;
}
#[test]
fn brightness_editor_rejects_missing_invalid_and_mixed_baselines() {
    use serde_json::json;
    let base = json!({"operationId":"brightness","deviceId":"x1","baseToken":"base","brightnessPercent":57});
    let request: ConfigurationPatch = serde_json::from_value(base.clone()).unwrap();
    assert!(request.validate_brightness_editor().is_err());
    for baseline in [
        json!({"kind":"observed","value":0}),
        json!({"kind":"observed","value":101}),
    ] {
        let mut bad = base.clone();
        bad["brightnessBaseline"] = baseline;
        assert!(
            serde_json::from_value::<ConfigurationPatch>(bad)
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let mut mixed = base;
    mixed["brightnessBaseline"] = json!({"kind":"observed","value":75});
    mixed["descriptions"] = json!([{"mode":0,"index":0,"description":"Voice"}]);
    assert!(
        serde_json::from_value::<ConfigurationPatch>(mixed)
            .unwrap()
            .validate()
            .is_err()
    );
}

#[tokio::test]
async fn brightness_edit_ipc_enforces_baseline_and_returns_conflict_without_writing() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let initial = device.config.lock().unwrap().device.brightness_percent;
    let request = brightness_request(
        &runtime,
        "wire-brightness",
        json!({"kind":"observed","value":initial}),
    )
    .await;
    device.config.lock().unwrap().device.brightness_percent = 42;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(ahakey_runtime_rust::ipc::serve(
        listener,
        runtime.clone(),
        "token".into(),
    ));
    let (mut socket, _) = connect_async(endpoint).await.unwrap();
    let mut missing = json!(request);
    missing
        .as_object_mut()
        .unwrap()
        .remove("brightnessBaseline");
    for (id, method, params) in [
        (
            "hello",
            "runtime.hello",
            json!({"protocol":{"major":1,"minor":0},"client":{"name":"brightness-test","version":"1","kind":"studio"},"token":"token"}),
        ),
        ("invalid", "brightness.edit", missing),
        ("edit", "brightness.edit", json!(request)),
        (
            "receipt",
            "operation.get",
            json!({"operationId":"wire-brightness"}),
        ),
    ] {
        if id == "receipt" {
            stopped(&runtime, "wire-brightness").await;
        }
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let Message::Text(text) = socket.next().await.unwrap().unwrap() else {
            panic!("response")
        };
        let reply: Value = serde_json::from_str(&text).unwrap();
        if id == "invalid" {
            assert!(reply.get("error").is_some());
        } else {
            assert!(reply.get("error").is_none(), "{reply}");
        }
        if id == "receipt" {
            assert_eq!(reply["result"]["brightnessConflict"]["current"], 42);
            assert_eq!(reply["result"]["effect"], "none");
        }
    }
    assert!(device.writes.lock().unwrap().is_empty());
    socket.close(None).await.unwrap();
    server.abort();
    runtime.shutdown().await;
}

#[tokio::test]
async fn single_key_save_preflight_and_both_verifications_use_only_that_key() {
    use ahakey_runtime_rust::configuration::ReadTarget;
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    let before = runtime
        .configuration("transaction-x1")
        .await
        .unwrap()
        .readback
        .unwrap();
    device.fail_full_reads.store(true, Ordering::SeqCst);
    let request = editor_request(&runtime, "selected-key", editor_key(&device)).await;
    runtime.apply_keymap(request).await.unwrap();
    let operation = stopped(&runtime, "selected-key").await;
    assert_eq!(operation.status, "completed", "{:?}", operation.error_code);
    assert_eq!(
        *device.selected_reads.lock().unwrap(),
        vec![vec![ReadTarget::Key { mode: 0, index: 1 }]; 3]
    );
    let after = runtime
        .configuration("transaction-x1")
        .await
        .unwrap()
        .readback
        .unwrap();
    assert_eq!(after.device, before.device);
    assert_eq!(after.modes[1..], before.modes[1..]);
    assert_eq!(after.modes[0].lights, before.modes[0].lights);
    assert_eq!(
        after.modes[0].keys[1].description.as_deref(),
        Some("Accept")
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn mixed_patch_reads_only_brightness_and_its_description_target() {
    use ahakey_runtime_rust::configuration::ReadTarget;
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    device.block_at.store(0, Ordering::SeqCst);
    let runtime = open(directory.path().join("state.json"), &device).await;
    device.fail_full_reads.store(true, Ordering::SeqCst);
    patch(&runtime, "selected-patch").await;
    assert_eq!(
        stopped(&runtime, "selected-patch").await.status,
        "completed"
    );
    assert_eq!(
        *device.selected_reads.lock().unwrap(),
        vec![
            vec![
                ReadTarget::Brightness {},
                ReadTarget::Key { mode: 0, index: 1 }
            ];
            3
        ]
    );
    runtime.shutdown().await;
}

async fn completed_read(
    runtime: &Runtime,
    request_id: &str,
) -> ahakey_runtime_rust::wire::ConfigurationDocument {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let document = runtime.configuration("transaction-x1").await.unwrap();
            if document
                .read
                .as_ref()
                .is_some_and(|read| read.request_id == request_id && read.status != "reading")
            {
                return document;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn component_refresh_preserves_other_observations_and_clears_only_a_failed_target() {
    use ahakey_runtime_rust::configuration::ReadTarget;
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    let runtime = open(directory.path().join("state.json"), &device).await;
    let before = runtime
        .configuration("transaction-x1")
        .await
        .unwrap()
        .readback
        .unwrap();
    device.fail_full_reads.store(true, Ordering::SeqCst);
    device.config.lock().unwrap().modes[0].keys[1].description = "External".into();
    let target = ReadTarget::Key { mode: 0, index: 1 };
    let read = runtime
        .read_component("transaction-x1", target.clone())
        .await
        .unwrap();
    assert_eq!(read.max_attempts, 1);
    assert_eq!(read.target, Some(target.clone()));
    uuid::Uuid::parse_str(&read.request_id).unwrap();
    let observed = completed_read(&runtime, &read.request_id).await;
    assert_eq!(observed.read.as_ref().unwrap().status, "completed");
    let observed = observed.readback.unwrap();
    assert_eq!(observed.device, before.device);
    assert_eq!(observed.modes[1..], before.modes[1..]);
    assert_eq!(observed.modes[0].lights, before.modes[0].lights);
    assert_eq!(
        observed.modes[0].keys[1].description.as_deref(),
        Some("External")
    );
    device.component_unavailable.store(true, Ordering::SeqCst);
    let failed = runtime
        .read_component("transaction-x1", target)
        .await
        .unwrap();
    assert_ne!(failed.request_id, read.request_id);
    let document = completed_read(&runtime, &failed.request_id).await;
    assert_eq!(
        document.read.as_ref().unwrap().error_code.as_deref(),
        Some("UNSUPPORTED_CONFIGURATION")
    );
    assert_eq!(document.read.as_ref().unwrap().attempt, 1);
    assert!(document.configuration.is_none());
    let partial = document.readback.unwrap();
    assert_eq!(partial.device, before.device);
    assert_eq!(partial.modes[1..], before.modes[1..]);
    assert!(
        !partial.modes[0]
            .keys
            .iter()
            .any(|key| key.role == "approve")
    );
    assert!(device.writes.lock().unwrap().is_empty());
    runtime.shutdown().await;
}

#[path = "runtime/support/client.rs"]
mod component_rpc;
#[tokio::test]
async fn authenticated_component_read_validates_target_and_returns_correlated_observations() {
    use serde_json::json;
    let directory = tempfile::tempdir().unwrap();
    let device = Device::new();
    let runtime = open(directory.path().join("state.json"), &device).await;
    device.fail_full_reads.store(true, Ordering::SeqCst);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(ahakey_runtime_rust::ipc::serve(
        listener,
        runtime.clone(),
        "test-token".into(),
    ));
    let mut client = component_rpc::Client::open(&endpoint).await;
    let params = json!({"deviceId":"transaction-x1","target":{"type":"key","mode":2,"index":3}});
    assert_eq!(
        client
            .call("configuration.readComponent", params.clone())
            .await["error"]["data"]["code"],
        "PERMISSION_DENIED"
    );
    let hello = client.hello().await;
    assert!(
        hello["result"]["methods"]
            .as_array()
            .unwrap()
            .contains(&json!("configuration.readComponent"))
    );
    for target in [
        json!({"type":"key","mode":4,"index":0}),
        json!({"type":"key","mode":0,"index":4}),
        json!({"type":"brightness","mode":0}),
        json!({"type":"key","mode":0}),
        json!({"type":"all"}),
    ] {
        assert_eq!(
            client
                .call(
                    "configuration.readComponent",
                    json!({"deviceId":"transaction-x1","target":target})
                )
                .await["error"]["data"]["code"],
            "INVALID_PARAMS"
        );
    }
    client.subscribe().await;
    let response = client
        .call("configuration.readComponent", params.clone())
        .await;
    let request_id = response["result"]["requestId"].as_str().unwrap();
    completed_read(&runtime, request_id).await;
    let document = client
        .call("configuration.get", json!({"deviceId":"transaction-x1"}))
        .await;
    assert_eq!(document["result"]["read"]["requestId"], request_id);
    assert_eq!(document["result"]["read"]["target"], params["target"]);
    assert_eq!(document["result"]["read"]["status"], "completed");
    assert!(
        client
            .events
            .iter()
            .any(|e| e["params"]["type"] == "configuration.changed")
    );
    assert!(device.writes.lock().unwrap().is_empty());
    client.socket.close(None).await.unwrap();
    server.abort();
    runtime.shutdown().await;
}

#[tokio::test]
async fn explicit_initialization_of_partially_readable_firmware_verifies_known_fields() {
    for revert in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut device = Device::new();
        device.legacy_key = true;
        device.revert_brightness_on_save = revert;
        device.block_at.store(0, Ordering::SeqCst);
        let mut desired = Configuration::mock_defaults();
        desired.device.brightness_percent = 62;
        desired.modes[0].keys[1].description = "Initialize legacy".into();
        let runtime = Runtime::open(directory.path().join("state.json"))
            .await
            .unwrap();
        runtime
            .register(device.device(), Some(desired.clone()), false)
            .await
            .unwrap();
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = runtime.subscribe().await.0;
                if let Some(id) = snapshot["operations"][0]["operationId"].as_str() {
                    return id.to_owned();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let operation = stopped(&runtime, &id).await;
        if revert {
            assert_eq!(operation.status, "paused");
            assert_eq!(
                operation.error_code.as_deref(),
                Some("CONFIGURATION_VERIFY_FAILED")
            );
        } else {
            assert_eq!(operation.status, "completed", "{:?}", operation.error_code);
            assert_eq!(*device.config.lock().unwrap(), desired);
            let progress = operation.configuration_progress.unwrap();
            assert_eq!(progress.fields_verified, progress.fields_total - 2);
            assert_eq!(progress.fields_acknowledged, progress.fields_total);
            assert!(progress.save_acknowledged);
        }
        assert!(device.selected_reads.lock().unwrap().iter().all(|targets| {
            !targets.contains(&ahakey_runtime_rust::configuration::ReadTarget::Key {
                mode: 0,
                index: 1,
            })
        }));
        runtime.shutdown().await;
    }
}
