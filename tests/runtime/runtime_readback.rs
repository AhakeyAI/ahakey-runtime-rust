use super::support::wait_read;
use ahakey_runtime_rust::{
    ahakey::{device::AhaKey, hardware::Hardware, state::HardwareState},
    configuration::{
        Action, Configuration, ConfigurationReadback, ReadbackDevice, ReadbackKey, ReadbackMode,
    },
    error::Result,
    keymap::{KeyBinding, KeymapApply},
    runtime::Runtime,
};
use async_trait::async_trait;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct ReadableDevice {
    cooperative: bool,
    config: Arc<Mutex<Configuration>>,
    writes: Arc<AtomicUsize>,
    gate: Arc<Semaphore>,
    reads: Arc<AtomicUsize>,
    failures: Arc<Mutex<std::collections::VecDeque<&'static str>>>,
}
#[async_trait]
impl Hardware for ReadableDevice {
    fn set_read_cancellation(&mut self, _: Option<tokio::sync::watch::Receiver<bool>>) -> bool {
        // A cooperative device finishes the current single exchange before returning.
        self.cooperative
    }
    fn configuration_commands(&self, config: &Configuration) -> Result<Vec<Vec<u8>>> {
        ahakey_runtime_rust::protocol::x1::configuration_commands(config)
    }
    fn keymap_commands(&self, request: &KeymapApply) -> Result<Vec<Vec<u8>>> {
        ahakey_runtime_rust::protocol::x1::keymap_commands(request)
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            work_mode: 0,
            light_mode: 0,
            battery: Some(82),
            lever_position: Some(1),
            brightness: Some(self.config.lock().unwrap().device.brightness_percent),
        })
    }
    async fn read_configuration(&mut self) -> Result<Option<ConfigurationReadback>> {
        let _permit = self.gate.acquire().await.unwrap();
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(code) = self.failures.lock().unwrap().pop_front() {
            return Err(ahakey_runtime_rust::error::Error(code));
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
                .map(|mode| ReadbackMode {
                    mode: mode.mode,
                    lights: mode.lights,
                    keys: mode
                        .keys
                        .into_iter()
                        .map(|key| ReadbackKey {
                            role: key.role,
                            action: Some(key.action),
                            description: None,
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
    async fn write_confirmed(&mut self, _: &[u8]) -> Result<()> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
impl ReadableDevice {
    fn new() -> Self {
        Self {
            cooperative: false,
            config: Arc::new(Mutex::new(Configuration::mock_defaults())),
            writes: Arc::new(AtomicUsize::new(0)),
            gate: Arc::new(Semaphore::new(0)),
            reads: Arc::new(AtomicUsize::new(0)),
            failures: Default::default(),
        }
    }
    fn clone_device(&self) -> AhaKey {
        AhaKey {
            device_id: "readable-x1".into(),
            name: "Readback X1".into(),
            hardware: Box::new(self.clone()),
        }
    }
}
async fn state(runtime: &Runtime, wanted: &str) {
    super::support::until(runtime, |s| s["devices"][0]["connectionState"] == wanted).await;
}

#[tokio::test]
async fn atomic_readback_reservations_reconnect_and_release_on_cancel() {
    disconnect_during_automatic_readback_never_publishes_ready().await;
    readback_is_atomic_and_refreshes_after_reconnect_and_restart().await;

    explicit_read_reserves_device_keeps_drafts_out_of_runtime_and_replaces_only_after_success()
        .await;

    cancellation_releases_a_blocked_read_for_the_next_write().await;
}

async fn disconnect_during_automatic_readback_never_publishes_ready() {
    let directory = tempfile::tempdir().unwrap();
    let device = ReadableDevice::new();
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    runtime
        .register(device.clone_device(), None, false)
        .await
        .unwrap();
    state(&runtime, "connecting").await;
    let (_, mut events) = runtime.subscribe().await;
    let id = "readable-x1";
    runtime.connect(id, false).await.unwrap();
    device.gate.add_permits(1);
    state(&runtime, "disconnected").await;
    while let Ok(event) = events.try_recv() {
        assert_ne!(
            event.data["connectionState"], "ready",
            "a withdrawn connection must not be advertised"
        );
        assert_ne!(
            event.kind, "configuration.changed",
            "a withdrawn connection must not publish a baseline"
        );
    }
    assert!(runtime.configuration(id).await.unwrap().readback.is_none());
    runtime.connect(id, true).await.unwrap();
    state(&runtime, "ready").await;
    assert!(runtime.configuration(id).await.unwrap().readback.is_some());
    assert_eq!(device.writes.load(Ordering::SeqCst), 0);
    runtime.shutdown().await;
}

async fn readback_is_atomic_and_refreshes_after_reconnect_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let device = ReadableDevice::new();
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    runtime
        .register(device.clone_device(), None, false)
        .await
        .unwrap();
    state(&runtime, "connecting").await;
    let document = runtime.configuration("readable-x1").await.unwrap();
    assert!(document.readback.is_none());
    let error = runtime
        .apply_keymap(KeymapApply {
            voice: None,
            operation_id: "during-readback".into(),
            device_id: "readable-x1".into(),
            base_token: document.base_token.clone(),
            mode: 0,
            keys: vec![KeyBinding {
                description: None,
                baseline: None,
                index: 0,
                action: Action::Disabled {},
            }],
        })
        .await
        .unwrap_err();
    assert_eq!(error.0, "DEVICE_NOT_READY");
    device.gate.add_permits(1);
    state(&runtime, "ready").await;
    assert_ne!(
        runtime
            .configuration("readable-x1")
            .await
            .unwrap()
            .base_token,
        document.base_token
    );
    let initial = runtime.configuration("readable-x1").await.unwrap();
    assert!(initial.configuration.is_none());
    let wire = serde_json::to_value(&initial).unwrap();
    assert!(wire["configuration"].is_null());
    assert_eq!(
        wire["readback"]["modes"][0]["keys"][0].get("description"),
        Some(&serde_json::Value::Null)
    );

    runtime.connect("readable-x1", false).await.unwrap();
    state(&runtime, "disconnected").await;
    assert!(
        runtime
            .configuration("readable-x1")
            .await
            .unwrap()
            .readback
            .is_none()
    );
    device.config.lock().unwrap().device.brightness_percent = 61;
    runtime.connect("readable-x1", true).await.unwrap();
    state(&runtime, "ready").await;
    let current = runtime.configuration("readable-x1").await.unwrap();
    assert!(current.configuration.is_none());
    assert_eq!(
        current.readback.as_ref().unwrap().device.brightness_percent,
        Some(61)
    );
    assert_ne!(current.base_token, initial.base_token);

    let mut full_save: ahakey_runtime_rust::configuration::Apply = serde_json::from_str(
        include_str!("../../contracts/runtime-v1/fixtures/apply.json"),
    )
    .unwrap();
    full_save.operation_id = "unknown-descriptions".into();
    full_save.device_id = "readable-x1".into();
    full_save.base_token = current.base_token.clone();
    assert_eq!(
        runtime.apply(full_save).await.unwrap_err().0,
        "INCOMPLETE_WRITE_GROUP"
    );
    assert_eq!(device.writes.load(Ordering::SeqCst), 0);

    // A write invalidates the last observed raw snapshot; it is not passed off
    // as device readback of the newly written bytes.
    runtime
        .apply_keymap(KeymapApply {
            voice: None,
            operation_id: "after-readback".into(),
            device_id: "readable-x1".into(),
            base_token: current.base_token,
            mode: 0,
            keys: vec![KeyBinding {
                description: None,
                baseline: None,
                index: 0,
                action: Action::Disabled {},
            }],
        })
        .await
        .unwrap();
    assert_eq!(
        super::support::terminal(&runtime, "after-readback")
            .await
            .status,
        "completed"
    );
    let after_write = runtime.configuration("readable-x1").await.unwrap();
    assert!(after_write.readback.is_none());
    assert!(after_write.configuration.is_none());
    runtime.shutdown().await;

    device.config.lock().unwrap().device.brightness_percent = 72;
    let restarted = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    restarted
        .register(device.clone_device(), None, false)
        .await
        .unwrap();
    state(&restarted, "ready").await;
    let restored = restarted.configuration("readable-x1").await.unwrap();
    assert!(restored.configuration.is_none());
    assert_eq!(
        restored.readback.unwrap().device.brightness_percent,
        Some(72)
    );
    assert_ne!(restored.base_token, after_write.base_token);
    restarted.shutdown().await;
}

async fn explicit_read_reserves_device_keeps_drafts_out_of_runtime_and_replaces_only_after_success()
{
    let directory = tempfile::tempdir().unwrap();
    let device = ReadableDevice::new();
    device.gate.add_permits(1);
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    runtime
        .register(device.clone_device(), None, false)
        .await
        .unwrap();
    state(&runtime, "ready").await;
    let initial = runtime.configuration("readable-x1").await.unwrap();
    device.gate.forget_permits(1);
    device.config.lock().unwrap().device.brightness_percent = 63;
    let accepted = runtime.read_configuration("readable-x1").await.unwrap();
    assert_eq!(accepted.status, "reading");
    let reading = runtime.configuration("readable-x1").await.unwrap();
    assert!(reading.readback.is_none());
    assert!(reading.configuration.is_none());
    assert_ne!(reading.base_token, initial.base_token);
    assert_eq!(
        runtime
            .read_configuration("readable-x1")
            .await
            .unwrap_err()
            .0,
        "BUSY"
    );
    assert_eq!(
        runtime.connect("readable-x1", false).await.unwrap_err().0,
        "BUSY"
    );
    assert_eq!(
        runtime
            .apply_keymap(KeymapApply {
                voice: None,
                operation_id: "during-explicit-read".into(),
                device_id: "readable-x1".into(),
                base_token: reading.base_token,
                mode: 0,
                keys: vec![KeyBinding {
                    description: None,
                    baseline: None,
                    index: 0,
                    action: Action::Disabled {}
                }],
            })
            .await
            .unwrap_err()
            .0,
        "BUSY"
    );
    device.gate.add_permits(1);
    let complete = wait_read(&runtime, "readable-x1", &accepted.request_id).await;
    assert_eq!(complete.read.as_ref().unwrap().status, "completed");
    assert_eq!(complete.read.as_ref().unwrap().attempt, 1);
    assert_eq!(
        complete.readback.unwrap().device.brightness_percent,
        Some(63)
    );
    assert!(
        complete.configuration.is_none(),
        "unknown descriptions cannot become a full baseline"
    );
    assert_eq!(device.reads.load(Ordering::SeqCst), 2);
    assert_eq!(device.writes.load(Ordering::SeqCst), 0);
    runtime.shutdown().await;
}

async fn cancellation_releases_a_blocked_read_for_the_next_write() {
    let directory = tempfile::tempdir().unwrap();
    let device = ReadableDevice::new();
    device.gate.add_permits(1);
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    runtime
        .register(device.clone_device(), None, false)
        .await
        .unwrap();
    state(&runtime, "ready").await;
    device.gate.forget_permits(1);
    let id = "readable-x1";
    runtime
        .configure_hooks(ahakey_runtime_rust::hooks::Preferences {
            enabled: true,
            device_id: Some(id.into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut previous = "stale".to_string();
    for component in [false, true] {
        let accepted = if component {
            runtime
                .read_component(
                    id,
                    ahakey_runtime_rust::configuration::ReadTarget::Brightness {},
                )
                .await
                .unwrap()
        } else {
            runtime.read_configuration(id).await.unwrap()
        };
        tokio::task::yield_now().await;
        assert!(!runtime.cancel_read(id, &previous).await.unwrap());
        let cancelled = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            runtime.cancel_read(id, &accepted.request_id),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(cancelled);
        let document = runtime.configuration(id).await.unwrap();
        assert_eq!(document.read.unwrap().status, "cancelled");
        assert_eq!(runtime.hooks().await["preferences"]["enabled"], true);
        previous = accepted.request_id;
    }
    let document = runtime.configuration(id).await.unwrap();
    runtime
        .apply_keymap(KeymapApply {
            voice: None,
            operation_id: "write-after-cancel".into(),
            device_id: id.into(),
            base_token: document.base_token,
            mode: 0,
            keys: vec![KeyBinding {
                description: None,
                baseline: None,
                index: 0,
                action: Action::Disabled {},
            }],
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while device.writes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    device.gate.add_permits(1);
    runtime.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn readback_retry_limits_and_cancellation_drain() {
    {
        let directory = tempfile::tempdir().unwrap();
        let device = ReadableDevice::new();
        device.gate.add_permits(1);
        let runtime = Runtime::open(directory.path().join("state.json"))
            .await
            .unwrap();
        runtime
            .register(device.clone_device(), None, false)
            .await
            .unwrap();
        state(&runtime, "ready").await;
        device
            .failures
            .lock()
            .unwrap()
            .extend(["CONFIGURATION_CHANGED"; 3]);
        let request = runtime.read_configuration("readable-x1").await.unwrap();
        let failed = wait_read(&runtime, "readable-x1", &request.request_id).await;
        assert_eq!(failed.read.as_ref().unwrap().status, "failed");
        assert_eq!(failed.read.unwrap().attempt, 3);
        assert!(failed.readback.is_none());
        assert_eq!(device.reads.load(Ordering::SeqCst), 4);
        // Explicit retry after failure; a transport error causes reconnection before another read.
        device.failures.lock().unwrap().push_back("DEVICE_TIMEOUT");
        let request = runtime.read_configuration("readable-x1").await.unwrap();
        let succeeded = wait_read(&runtime, "readable-x1", &request.request_id).await;
        assert_eq!(succeeded.read.as_ref().unwrap().status, "completed");
        assert_eq!(succeeded.read.unwrap().attempt, 2);
        device
            .failures
            .lock()
            .unwrap()
            .push_back("UNSUPPORTED_CONFIGURATION");
        let request = runtime.read_configuration("readable-x1").await.unwrap();
        let unsupported = wait_read(&runtime, "readable-x1", &request.request_id).await;
        assert_eq!(unsupported.read.as_ref().unwrap().status, "failed");
        assert_eq!(unsupported.read.unwrap().attempt, 1);

        // A successful new device session supersedes the previous session's failed read.
        let id = "readable-x1";
        runtime.connect(id, false).await.unwrap();
        state(&runtime, "disconnected").await;
        device.config.lock().unwrap().device.brightness_percent = 57;
        runtime.connect(id, true).await.unwrap();
        state(&runtime, "ready").await;
        let fresh = runtime.configuration(id).await.unwrap();
        assert_eq!(fresh.readback.unwrap().device.brightness_percent, Some(57));
        assert_ne!(fresh.base_token, unsupported.base_token);
        assert!(
            fresh.read.is_none(),
            "a failed read cannot shadow fresh data"
        );
        assert_eq!(device.writes.load(Ordering::SeqCst), 0);
        runtime.shutdown().await;
    }

    {
        use tokio::time::{Duration, timeout};
        let directory = tempfile::tempdir().unwrap();
        let mut device = ReadableDevice::new();
        device.cooperative = true;
        device.gate.add_permits(1);
        let runtime = Runtime::open(directory.path().join("state.json"))
            .await
            .unwrap();
        runtime
            .register(device.clone_device(), None, false)
            .await
            .unwrap();
        state(&runtime, "ready").await;
        let id = "readable-x1";
        device.gate.forget_permits(1);
        let request = runtime.read_configuration(id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let before = runtime.configuration(id).await.unwrap();
        assert_eq!(before.read.unwrap().attempt, 1);
        let cancel = runtime.cancel_read(id, &request.request_id);
        tokio::pin!(cancel);
        assert!(
            timeout(Duration::from_millis(5), &mut cancel)
                .await
                .is_err()
        );
        assert_eq!(runtime.read_configuration(id).await.unwrap_err().0, "BUSY");
        device.gate.add_permits(1);
        assert!(
            timeout(Duration::from_secs(1), cancel)
                .await
                .unwrap()
                .unwrap()
        );
        let after = runtime.configuration(id).await.unwrap();
        assert_eq!(after.read.unwrap().status, "cancelled");
        assert_eq!(after.base_token, before.base_token);
        assert!(after.readback.is_none() && after.configuration.is_none());
        assert_eq!(device.reads.load(Ordering::SeqCst), 2);
        runtime.connect(id, false).await.unwrap();
        state(&runtime, "disconnected").await;
        runtime.connect(id, true).await.unwrap();
        state(&runtime, "ready").await;
        let fresh = runtime.configuration(id).await.unwrap();
        assert!(fresh.read.is_none() && fresh.readback.is_some());
        let next = runtime.read_configuration(id).await.unwrap();
        assert_eq!(
            wait_read(&runtime, id, &next.request_id)
                .await
                .read
                .unwrap()
                .status,
            "completed"
        );
        runtime.shutdown().await;
    }
}
