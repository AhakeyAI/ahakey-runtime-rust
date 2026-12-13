use ahakey_runtime_rust::{
    ahakey::{
        device::AhaKey,
        hardware::Hardware,
        information::{DeviceInformation, Observation},
        lever::{BindingSource, Bindings, Edit, Position, Reading},
        state::HardwareState,
    },
    configuration::Configuration,
    error::Result,
    runtime::Runtime,
};
use async_trait::async_trait;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
struct State {
    positions: [Position; 2],
    writes: usize,
    ignore_write: bool,
    legacy: bool,
    stall_write: bool,
    disconnects: usize,
}
struct Keyboard {
    shared: Arc<Mutex<State>>,
    info: DeviceInformation,
    journal: std::path::PathBuf,
}
fn pos(kind: u8) -> Position {
    Position {
        bind_type: kind,
        action: vec![],
    }
}
fn defaults() -> [Position; 2] {
    [pos(0), pos(1)]
}
#[async_trait]
impl Hardware for Keyboard {
    fn information(&self) -> Option<DeviceInformation> {
        Some(self.info.clone())
    }
    fn configuration_commands(&self, _: &Configuration) -> Result<Vec<Vec<u8>>> {
        panic!("must not replace unrelated configuration")
    }
    fn lever_command(&self, positions: &[Position; 2]) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(positions).unwrap())
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.shared.lock().unwrap().disconnects += 1;
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            work_mode: 2,
            light_mode: 0,
            battery: Some(80),
            lever_position: Some(1),
            brightness: Some(50),
        })
    }
    async fn refresh_lever(&mut self) -> Result<Reading> {
        let hardware = self.refresh().await?;
        let state = self.shared.lock().unwrap();
        let bindings = Bindings {
            source: if state.legacy {
                BindingSource::Legacy
            } else {
                BindingSource::Readback
            },
            physical_position: Some(1),
            positions: state.positions.clone(),
        };
        self.info.lever = Some(bindings.clone());
        self.info.capabilities.lever_bindings = Observation::Supported;
        Ok(Reading {
            hardware,
            connection_id: Some(self.info.connection_id.clone()),
            bindings: Some(bindings),
        })
    }
    async fn write_confirmed(&mut self, command: &[u8]) -> Result<()> {
        let journal: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.journal).unwrap()).unwrap();
        assert!(journal["operations"].as_object().unwrap().values().any(
            |r| r["operation"]["status"] == "running" && r["operation"]["effect"] == "unknown"
        ));
        let stalled = {
            let mut s = self.shared.lock().unwrap();
            s.writes += 1;
            s.stall_write
        };
        if stalled {
            return std::future::pending().await;
        }
        let mut s = self.shared.lock().unwrap();
        if !s.ignore_write {
            s.positions = serde_json::from_slice(command).unwrap();
        }
        Ok(())
    }
}
async fn setup() -> (tempfile::TempDir, Arc<Runtime>, Arc<Mutex<State>>) {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("state.json");
    let runtime = Runtime::open(journal.clone()).await.unwrap();
    let shared = Arc::new(Mutex::new(State {
        positions: defaults(),
        writes: 0,
        ignore_write: false,
        legacy: false,
        stall_write: false,
        disconnects: 0,
    }));
    runtime
        .register(
            AhaKey {
                device_id: "x1".into(),
                name: "X1".into(),
                hardware: Box::new(Keyboard {
                    shared: shared.clone(),
                    info: DeviceInformation::new("connection-a".into()),
                    journal,
                }),
            },
            None,
            false,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while runtime.subscribe().await.0["devices"][0]["connectionState"] != "ready" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (dir, runtime, shared)
}
fn request(baseline: [Position; 2], positions: [Position; 2]) -> Edit {
    Edit {
        operation_id: uuid::Uuid::new_v4().to_string(),
        device_id: "x1".into(),
        connection_id: "connection-a".into(),
        baseline,
        positions,
    }
}
async fn finish(runtime: &Runtime, request: Edit) -> ahakey_runtime_rust::operation::Operation {
    let id = request.operation_id.clone();
    runtime.edit_lever(request).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let op = runtime.operation(&id).await.unwrap();
            if op.terminal() {
                return op;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn confirmed_write_is_scoped_durable_and_deduplicated() {
    let (dir, runtime, shared) = setup().await;
    let before = runtime.configuration("x1").await.unwrap().base_token;
    let req = request(defaults(), [pos(2), pos(0)]);
    let op = finish(&runtime, req.clone()).await;
    assert_eq!(op.status, "completed");
    assert_eq!(op.effect, "complete");
    assert!(op.lever_receipt.unwrap().wrote);
    assert_eq!(shared.lock().unwrap().positions, req.positions);
    assert_eq!(shared.lock().unwrap().writes, 1);
    assert_eq!(
        runtime.configuration("x1").await.unwrap().base_token,
        before
    );
    assert_eq!(
        runtime.edit_lever(req.clone()).await.unwrap().status,
        "completed"
    );
    assert_eq!(shared.lock().unwrap().writes, 1);
    runtime.shutdown().await;
    drop(runtime);
    let reopened = Runtime::open(dir.path().join("state.json")).await.unwrap();
    assert_eq!(
        reopened
            .operation(&req.operation_id)
            .await
            .unwrap()
            .lever_receipt
            .unwrap()
            .positions,
        req.positions
    );
    reopened.shutdown().await;
}
#[tokio::test]
async fn external_changes_require_review_and_review_is_checked_again() {
    let (_dir, runtime, shared) = setup().await;
    shared.lock().unwrap().positions = [pos(2), pos(1)];
    let first = finish(&runtime, request(defaults(), [pos(1), pos(0)])).await;
    assert_eq!(first.error_code.as_deref(), Some("LEVER_CONFLICT"));
    assert_eq!(first.effect, "none");
    let reviewed = first.lever_conflict.unwrap().current;
    shared.lock().unwrap().positions = [pos(2), pos(2)];
    let again = finish(&runtime, request(reviewed, [pos(1), pos(0)])).await;
    assert_eq!(again.error_code.as_deref(), Some("LEVER_CONFLICT"));
    assert_eq!(shared.lock().unwrap().writes, 0);
    let final_op = finish(
        &runtime,
        request(again.lever_conflict.unwrap().current, [pos(1), pos(0)]),
    )
    .await;
    assert_eq!(final_op.status, "completed");
    runtime.shutdown().await;
}
#[tokio::test]
async fn ack_without_matching_readback_retains_unknown_effect() {
    let (_dir, runtime, shared) = setup().await;
    shared.lock().unwrap().ignore_write = true;
    let op = finish(&runtime, request(defaults(), [pos(2), pos(0)])).await;
    assert_eq!(op.error_code.as_deref(), Some("LEVER_READBACK_MISMATCH"));
    assert_eq!(op.effect, "unknown");
    assert!(op.lever_receipt.is_none());
    assert_eq!(
        runtime.subscribe().await.0["devices"][0]["information"]["lever"]["positions"][0]["bindType"],
        0
    );
    runtime.shutdown().await;
}
#[tokio::test]
async fn no_op_and_legacy_and_other_connection_do_not_write() {
    let (_dir, runtime, shared) = setup().await;
    let mut old = request(defaults(), [pos(2), pos(0)]);
    old.connection_id = "old-connection".into();
    assert_eq!(
        runtime.edit_lever(old).await.unwrap_err().0,
        "CONNECTION_CHANGED"
    );
    let op = finish(&runtime, request(defaults(), defaults())).await;
    assert!(!op.lever_receipt.unwrap().wrote);
    shared.lock().unwrap().legacy = true;
    let op = finish(&runtime, request(defaults(), [pos(2), pos(0)])).await;
    assert_eq!(op.error_code.as_deref(), Some("UNSUPPORTED_CAPABILITY"));
    assert_eq!(op.effect, "none");
    assert_eq!(shared.lock().unwrap().writes, 0);
    runtime.shutdown().await;
}
#[test]
fn invalid_target_cannot_enter_the_journal() {
    let mut req = request(defaults(), [pos(2), pos(0)]);
    req.positions[0] = Position {
        bind_type: 3,
        action: vec![0x74, 2, 1, 4],
    };
    assert!(req.validate().is_err());
    let value = serde_json::to_value(request(defaults(), defaults())).unwrap();
    let mut extra = value.clone();
    extra["force"] = serde_json::json!(true);
    assert!(serde_json::from_value::<Edit>(extra).is_err());
    let mut missing = value;
    missing.as_object_mut().unwrap().remove("baseline");
    assert!(serde_json::from_value::<Edit>(missing).is_err());
}

#[tokio::test]
async fn an_unanswered_write_times_out_and_invalidates_the_connection() {
    let (_dir, runtime, shared) = setup().await;
    shared.lock().unwrap().stall_write = true;
    let req = request(defaults(), [pos(2), pos(0)]);
    let id = req.operation_id.clone();
    runtime.edit_lever(req).await.unwrap();
    let op = tokio::time::timeout(Duration::from_secs(7), async {
        loop {
            let op = runtime.operation(&id).await.unwrap();
            if op.terminal() {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(op.error_code.as_deref(), Some("DEVICE_TIMEOUT"));
    assert_eq!(op.effect, "unknown");
    assert!(op.lever_receipt.is_none());
    assert!(shared.lock().unwrap().disconnects > 0);
    runtime.shutdown().await;
}
