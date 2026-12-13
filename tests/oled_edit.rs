use ahakey_runtime_rust::{
    ahakey::{device::AhaKey, hardware::Hardware, state::HardwareState},
    configuration::Configuration,
    error::{Error, Result},
    oled::{Baseline, Edit, EditItem, Entry, Prepared, Resource, ScreenState, State, Target},
    operation::Operation,
    runtime::Runtime,
};
use async_trait::async_trait;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, watch};

struct DeviceState {
    entries: Vec<Entry>,
    writes: Vec<u8>,
    fail: Option<u8>,
    commit_before_failure: bool,
    race: Option<u8>,
    wrong_receipt: bool,
}
struct Keyboard {
    state: Arc<Mutex<DeviceState>>,
    journal: std::path::PathBuf,
}
fn target(index: u8) -> Target {
    Target::ModeState {
        mode: 2,
        state: match index {
            0 => ScreenState::Working,
            1 => ScreenState::Waiting,
            _ => ScreenState::Done,
        },
    }
}
fn empty(target: Target) -> Entry {
    Entry {
        max_frames: target.max_frames(),
        target,
        valid: false,
        write_state: "empty".into(),
        frame_count: 0,
        byte_length: 0,
        crc32: 0,
    }
}
fn stored(entry: &Entry, resource: &Resource) -> Entry {
    Entry {
        valid: true,
        write_state: "valid".into(),
        frame_count: resource.frame_count,
        byte_length: resource.byte_length as u32,
        crc32: resource.crc32,
        ..entry.clone()
    }
}
#[async_trait]
impl Hardware for Keyboard {
    fn configuration_commands(&self, _: &Configuration) -> Result<Vec<Vec<u8>>> {
        panic!("LCD must not write configuration")
    }
    async fn write_confirmed(&mut self, _: &[u8]) -> Result<()> {
        panic!("LCD must use guarded transport")
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            work_mode: 2,
            light_mode: 0,
            battery: Some(90),
            lever_position: Some(0),
            brightness: Some(50),
        })
    }
    async fn oled_state(&mut self) -> Result<State> {
        Ok(State {
            profile: "x1-cp2-resource-v1".into(),
            width: 160,
            height: 80,
            interval_ms: 100,
            entries: self.state.lock().unwrap().entries.clone(),
        })
    }
    async fn upload_oled_checked(
        &mut self,
        baseline: &Baseline,
        asset: &Prepared,
        _: watch::Receiver<bool>,
        _: mpsc::Sender<f64>,
    ) -> Result<Entry> {
        let mut s = self.state.lock().unwrap();
        let id = baseline.entry.target.entry()?;
        let index = s
            .entries
            .iter()
            .position(|e| e.target == baseline.entry.target)
            .unwrap();
        if s.race == Some(id) {
            s.entries[index] = stored(&s.entries[index], &asset.info);
            s.entries[index].crc32 ^= 1;
            s.race = None;
        }
        if s.entries[index] != baseline.entry {
            return Err(Error("OLED_CONFLICT"));
        }
        if s.entries[index].matches_resource(&asset.info) {
            return Ok(s.entries[index].clone());
        }
        let journal: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.journal).unwrap()).unwrap();
        let record = journal["operations"]
            .as_object()
            .unwrap()
            .values()
            .find(|r| r["operation"]["status"] == "running")
            .unwrap();
        assert_eq!(
            record["oled_transaction"], true,
            "persist possible effects before writing"
        );
        if !s.writes.is_empty() && s.fail.is_some() {
            assert!(
                !record["operation"]["oledReceipts"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "persist earlier receipt before next slot"
            );
        }
        s.writes.push(id);
        let fail = s.fail == Some(id);
        if !fail || s.commit_before_failure {
            s.entries[index] = stored(&s.entries[index], &asset.info);
        }
        if fail {
            s.fail = None;
            return Err(Error("DEVICE_TIMEOUT"));
        }
        let mut actual = s.entries[index].clone();
        if s.wrong_receipt {
            actual.crc32 ^= 1;
        }
        Ok(actual)
    }
}
async fn ready(runtime: &Runtime) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while runtime.subscribe().await.0["devices"][0]["connectionState"] != "ready" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn settle(runtime: &Runtime, id: &str) -> Operation {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let op = runtime.operation(id).await.unwrap();
            if op.terminal() || op.status == "paused" {
                return op;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
async fn setup() -> (
    tempfile::TempDir,
    Arc<Runtime>,
    Arc<Mutex<DeviceState>>,
    Edit,
) {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("state.json");
    let runtime = Runtime::open(journal.clone()).await.unwrap();
    let entries: Vec<_> = (0..3).map(|i| empty(target(i))).collect();
    let state = Arc::new(Mutex::new(DeviceState {
        entries: entries.clone(),
        writes: vec![],
        fail: None,
        commit_before_failure: false,
        race: None,
        wrong_receipt: false,
    }));
    runtime
        .register(
            AhaKey {
                device_id: "screen".into(),
                name: "X1".into(),
                hardware: Box::new(Keyboard {
                    state: state.clone(),
                    journal,
                }),
            },
            None,
            true,
        )
        .await
        .unwrap();
    ready(&runtime).await;
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbaImage::from_pixel(160, 80, image::Rgba([255, 0, 0, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let bytes = png.into_inner();
    let resource = runtime
        .resources
        .finish(bytes.clone(), ahakey_runtime_rust::oled::sha256(&bytes))
        .await
        .unwrap();
    let request = Edit {
        operation_id: "screen-edit".into(),
        device_id: "screen".into(),
        base_token: runtime.configuration("screen").await.unwrap().base_token,
        items: entries
            .into_iter()
            .map(|entry| EditItem {
                target: entry.target.clone(),
                resource_id: resource.resource_id.clone(),
                baseline: Baseline {
                    profile: "x1-cp2-resource-v1".into(),
                    entry,
                },
            })
            .collect(),
    };
    (dir, runtime, state, request)
}
async fn submit(runtime: &Runtime, request: &Edit) -> Operation {
    runtime.edit_oled(request.clone()).await.unwrap();
    settle(runtime, &request.operation_id).await
}
#[tokio::test]
async fn batch_receipts_are_durable_and_deduplicated() {
    let (dir, runtime, state, request) = setup().await;
    let op = submit(&runtime, &request).await;
    assert_eq!(op.status, "completed");
    assert_eq!(op.oled_receipts.len(), 3);
    assert_eq!(state.lock().unwrap().writes, vec![9, 10, 11]);
    assert_eq!(
        runtime.edit_oled(request.clone()).await.unwrap().status,
        "completed"
    );
    assert_eq!(state.lock().unwrap().writes.len(), 3);
    runtime.shutdown().await;
    drop(runtime);
    let reopened = Runtime::open(dir.path().join("state.json")).await.unwrap();
    assert_eq!(
        reopened
            .operation(&request.operation_id)
            .await
            .unwrap()
            .oled_receipts
            .len(),
        3
    );
    reopened.shutdown().await;
}
#[tokio::test]
async fn all_targets_are_checked_before_first_write_and_review_is_rechecked() {
    let (_dir, runtime, state, mut request) = setup().await;
    {
        let mut s = state.lock().unwrap();
        s.entries[2].write_state = "invalid".into();
    }
    let op = submit(&runtime, &request).await;
    assert_eq!(op.error_code.as_deref(), Some("OLED_CONFLICT"));
    assert_eq!(op.effect, "none");
    assert!(state.lock().unwrap().writes.is_empty());
    request.operation_id = "reviewed".into();
    request.items[2].baseline = op.oled_conflict.unwrap().current[0].clone();
    state.lock().unwrap().entries[2].write_state = "empty".into();
    assert_eq!(
        submit(&runtime, &request).await.error_code.as_deref(),
        Some("OLED_CONFLICT")
    );
    assert!(state.lock().unwrap().writes.is_empty());
    runtime.shutdown().await;
}
#[tokio::test]
async fn transport_rechecks_target_after_batch_preflight() {
    let (_dir, runtime, state, request) = setup().await;
    state.lock().unwrap().race = Some(9);
    let op = submit(&runtime, &request).await;
    assert_eq!(op.error_code.as_deref(), Some("OLED_CONFLICT"));
    assert_eq!(op.effect, "none");
    assert!(op.oled_conflict.is_some());
    assert!(state.lock().unwrap().writes.is_empty());
    runtime.shutdown().await;
}
#[tokio::test]
async fn partial_failure_preserves_receipts_and_resume_skips_confirmed_slots() {
    let (_dir, runtime, state, request) = setup().await;
    state.lock().unwrap().fail = Some(10);
    let op = submit(&runtime, &request).await;
    assert_eq!(op.status, "paused");
    assert_eq!(op.oled_receipts.len(), 1);
    ready(&runtime).await;
    runtime
        .resume_operation(&request.operation_id)
        .await
        .unwrap();
    let done = settle(&runtime, &request.operation_id).await;
    assert_eq!(done.status, "completed");
    assert_eq!(done.oled_receipts.len(), 3);
    assert_eq!(state.lock().unwrap().writes, vec![9, 10, 10, 11]);
    runtime.shutdown().await;
}
#[tokio::test]
async fn lost_commit_ack_is_verified_without_rewriting_on_resume() {
    let (_dir, runtime, state, request) = setup().await;
    {
        let mut s = state.lock().unwrap();
        s.fail = Some(10);
        s.commit_before_failure = true;
    }
    assert_eq!(submit(&runtime, &request).await.status, "paused");
    ready(&runtime).await;
    runtime
        .resume_operation(&request.operation_id)
        .await
        .unwrap();
    assert_eq!(
        settle(&runtime, &request.operation_id).await.status,
        "completed"
    );
    assert_eq!(state.lock().unwrap().writes, vec![9, 10, 11]);
    runtime.shutdown().await;
}
#[tokio::test]
async fn externally_changed_confirmed_slot_blocks_resume_before_any_more_writes() {
    let (_dir, runtime, state, request) = setup().await;
    state.lock().unwrap().fail = Some(10);
    assert_eq!(submit(&runtime, &request).await.oled_receipts.len(), 1);
    state.lock().unwrap().entries[0].crc32 ^= 1;
    ready(&runtime).await;
    runtime
        .resume_operation(&request.operation_id)
        .await
        .unwrap();
    let op = settle(&runtime, &request.operation_id).await;
    assert_eq!(op.error_code.as_deref(), Some("OLED_CONFLICT"));
    assert_eq!(op.oled_receipts.len(), 1);
    assert_eq!(state.lock().unwrap().writes, vec![9, 10]);
    runtime.shutdown().await;
}
#[tokio::test]
async fn mismatched_readback_never_produces_a_receipt() {
    let (_dir, runtime, state, request) = setup().await;
    state.lock().unwrap().wrong_receipt = true;
    let op = submit(&runtime, &request).await;
    assert_eq!(op.error_code.as_deref(), Some("RESOURCE_VERIFY_FAILED"));
    assert!(op.oled_receipts.is_empty());
    assert_eq!(op.effect, "unknown");
    runtime.shutdown().await;
}

#[tokio::test]
async fn confirmed_resume_targets_are_rechecked_before_receipting_noop() {
    let (_dir, runtime, state, request) = setup().await;
    state.lock().unwrap().fail = Some(10);
    assert_eq!(submit(&runtime, &request).await.oled_receipts.len(), 1);
    ready(&runtime).await;
    state.lock().unwrap().race = Some(9);
    runtime
        .resume_operation(&request.operation_id)
        .await
        .unwrap();
    let op = settle(&runtime, &request.operation_id).await;
    assert_eq!(op.error_code.as_deref(), Some("OLED_CONFLICT"));
    assert_eq!(state.lock().unwrap().writes, vec![9, 10]);
    runtime.shutdown().await;
}

#[tokio::test]
async fn invalid_scope_duplicates_and_mismatched_baselines_never_start_hardware() {
    let (_dir, runtime, state, request) = setup().await;
    let mut empty = request.clone();
    empty.items.clear();
    let mut duplicate = request.clone();
    duplicate.items.push(duplicate.items[0].clone());
    let mut mixed = request.clone();
    mixed.items[1].target = Target::ModeState {
        mode: 3,
        state: ScreenState::Waiting,
    };
    mixed.items[1].baseline.entry.target = mixed.items[1].target.clone();
    let mut wrong = request.clone();
    wrong.items[0].baseline.entry.target = target(1);
    let mut profile = request.clone();
    profile.items[0].baseline.profile.clear();
    for req in [empty, duplicate, mixed, wrong, profile] {
        assert_eq!(
            runtime.edit_oled(req).await.unwrap_err().0,
            "INVALID_PARAMS"
        );
    }
    assert!(state.lock().unwrap().writes.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn restart_preserves_partial_receipts_and_resumes_only_unconfirmed_slots() {
    let (dir, runtime, state, request) = setup().await;
    state.lock().unwrap().fail = Some(10);
    assert_eq!(submit(&runtime, &request).await.oled_receipts.len(), 1);
    runtime.shutdown().await;
    drop(runtime);
    let journal = dir.path().join("state.json");
    let reopened = Runtime::open(journal.clone()).await.unwrap();
    assert_eq!(
        reopened
            .operation(&request.operation_id)
            .await
            .unwrap()
            .oled_receipts
            .len(),
        1
    );
    reopened
        .register(
            AhaKey {
                device_id: "screen".into(),
                name: "X1".into(),
                hardware: Box::new(Keyboard {
                    state: state.clone(),
                    journal,
                }),
            },
            None,
            true,
        )
        .await
        .unwrap();
    ready(&reopened).await;
    assert_eq!(
        state.lock().unwrap().writes,
        vec![9, 10],
        "restart must not replay writes"
    );
    reopened
        .resume_operation(&request.operation_id)
        .await
        .unwrap();
    assert_eq!(
        settle(&reopened, &request.operation_id).await.status,
        "completed"
    );
    assert_eq!(state.lock().unwrap().writes, vec![9, 10, 10, 11]);
    reopened.shutdown().await;
}
