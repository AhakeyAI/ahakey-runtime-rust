use super::*;
use crate::{
    ahakey::{hardware::Hardware, mock::MockX1, state::HardwareState},
    hooks::Preferences,
};
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::mpsc;

#[test]
fn windows_connected_keyboard_without_advertisement() {
    assert_eq!(
        keyboard_name(None, Some("AhaKey 12AB".into())).as_deref(),
        Some("AhaKey 12AB"),
    );
    assert!(keyboard_name(None, Some("Other Keyboard".into())).is_none());
    assert_eq!(
        keyboard_name(Some("AhaKey".into()), Some("AhaKey 12AB".into())).as_deref(),
        Some("AhaKey 12AB"),
    );
    assert!(keyboard_name(None, None).is_none());
}

#[cfg(windows)]
#[test]
fn windows_scan_accepts_x1_firmware_packets() {
    use btleplug::api::bleuuid::uuid_from_u16;
    // X1 advertises its name separately from the HID and battery scan response.
    let filter = scan_filter();
    for packet in [vec![], vec![uuid_from_u16(0x1812), uuid_from_u16(0x180f)]] {
        assert!(filter.services.is_empty() || packet.iter().any(|u| filter.services.contains(u)));
    }
    assert_eq!(
        keyboard_name(Some("Vibe Code X1".into()), None).as_deref(),
        Some("Vibe Code X1")
    );
}

#[derive(Clone, Default)]
struct Counts {
    connections: usize,
    writes: usize,
}
type Metrics = Arc<Mutex<HashMap<String, Counts>>>;
struct Keyboard {
    id: String,
    metrics: Metrics,
    inner: MockX1,
}
#[async_trait::async_trait]
impl Hardware for Keyboard {
    fn configuration_commands(&self, config: &Configuration) -> Result<Vec<Vec<u8>>> {
        self.inner.configuration_commands(config)
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.metrics
            .lock()
            .unwrap()
            .entry(self.id.clone())
            .or_default()
            .connections += 1;
        if self.id == "lost" && self.metrics.lock().unwrap()[&self.id].connections == 1 {
            return Err(Error("BLE_PAIRING_LOST"));
        }
        self.inner.connect().await?;
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.inner.disconnect().await
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        let mut state = self.inner.refresh().await?;
        state.work_mode = if self.id == "b" { 2 } else { 0 };
        Ok(state)
    }
    async fn write_confirmed(&mut self, command: &[u8]) -> Result<()> {
        self.metrics
            .lock()
            .unwrap()
            .entry(self.id.clone())
            .or_default()
            .writes += 1;
        self.inner.write_confirmed(command).await
    }
}
enum ScanResult {
    Devices(Vec<&'static str>),
    Failure,
}
struct FakeScanner {
    receiver: mpsc::UnboundedReceiver<ScanResult>,
    metrics: Metrics,
    stops: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl Scanner for FakeScanner {
    async fn scan(&mut self, _runtime: &Runtime) -> Result<Vec<AhaKey>> {
        match self.receiver.recv().await.unwrap() {
            ScanResult::Failure => Err(Error("BLUETOOTH_UNAVAILABLE")),
            ScanResult::Devices(ids) => Ok(ids
                .into_iter()
                .map(|id| AhaKey {
                    device_id: id.into(),
                    name: "Same keyboard name".into(),
                    hardware: Box::new(Keyboard {
                        id: id.into(),
                        metrics: self.metrics.clone(),
                        inner: MockX1::default(),
                    }),
                })
                .collect()),
        }
    }
    async fn stop_scan(&mut self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
}
async fn wait(
    runtime: &Runtime,
    predicate: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let state = runtime.subscribe().await.0;
            if predicate(&state) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}
fn ready(state: &serde_json::Value, id: &str) -> bool {
    state["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["deviceId"] == id && d["connectionState"] == "ready")
}
async fn setup(
    selected: Option<&str>,
    initialize: Option<Configuration>,
    deadline: Duration,
) -> (
    tempfile::TempDir,
    Arc<Runtime>,
    mpsc::UnboundedSender<ScanResult>,
    Metrics,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(dir.path().join("state.json")).await.unwrap();
    let (sender, receiver) = mpsc::unbounded_channel();
    let metrics = Metrics::default();
    let stops = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn(run(
        runtime.clone(),
        FakeScanner {
            receiver,
            metrics: metrics.clone(),
            stops: stops.clone(),
        },
        selected.map(str::to_owned),
        initialize,
        Duration::from_secs(60),
        deadline,
    ));
    wait(&runtime, |s| s["discovery"]["status"] == "scanning").await;
    (dir, runtime, sender, metrics, stops, task)
}
async fn finish(runtime: Arc<Runtime>, task: tokio::task::JoinHandle<()>) {
    runtime.shutdown().await;
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn discovery_preserves_device_choices_across_scans_and_failures() {
    {
        let (_dir, runtime, sender, metrics, _, task) =
            setup(None, None, Duration::from_secs(2)).await;
        sender.send(ScanResult::Devices(vec!["b"])).unwrap();
        wait(&runtime, |s| ready(s, "b")).await;
        let original = runtime.configuration("b").await.unwrap().base_token;
        sender
            .send(ScanResult::Devices(vec!["a", "b", "a"]))
            .unwrap();
        runtime.request_device_scan().await.unwrap();
        let snapshot = wait(&runtime, |s| ready(s, "a") && ready(s, "b")).await;
        assert_eq!(snapshot["devices"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["devices"][0]["workMode"], 0);
        assert_eq!(snapshot["devices"][1]["workMode"], 2);
        assert_eq!(metrics.lock().unwrap()["b"].connections, 1);
        assert_eq!(
            runtime.configuration("b").await.unwrap().base_token,
            original
        );
        runtime.connect("b", false).await.unwrap();
        wait(&runtime, |s| {
            s["devices"][1]["connectionState"] == "disconnected"
        })
        .await;
        let stops = runtime.subscribe().await.0["discovery"]["lastScanAtMs"].clone();
        sender.send(ScanResult::Devices(vec!["b", "a"])).unwrap();
        runtime.request_device_scan().await.unwrap();
        let snapshot = wait(&runtime, |s| {
            s["discovery"]["status"] == "waiting" && s["discovery"]["lastScanAtMs"] != stops
        })
        .await;
        assert_eq!(snapshot["devices"][1]["connectionState"], "disconnected");
        assert_eq!(metrics.lock().unwrap()["b"].connections, 1);
        finish(runtime, task).await;
    }

    {
        let (_dir, runtime, sender, _, _, task) = setup(None, None, Duration::from_secs(2)).await;
        sender.send(ScanResult::Devices(vec!["b"])).unwrap();
        wait(&runtime, |s| ready(s, "b")).await;
        runtime
            .configure_hooks(Preferences {
                enabled: true,
                device_id: Some("b".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        sender.send(ScanResult::Failure).unwrap();
        runtime.request_device_scan().await.unwrap();
        let failed = wait(&runtime, |s| s["discovery"]["status"] == "error").await;
        assert!(ready(&failed, "b"));
        assert_eq!(failed["discovery"]["errorCode"], "BLUETOOTH_UNAVAILABLE");
        sender.send(ScanResult::Devices(vec!["a", "b"])).unwrap();
        runtime.request_device_scan().await.unwrap();
        let recovered = wait(&runtime, |s| {
            ready(s, "a") && s["discovery"]["status"] == "waiting"
        })
        .await;
        assert!(recovered["discovery"]["errorCode"].is_null());
        assert_eq!(recovered["hooks"]["preferences"]["deviceId"], "b");
        assert_eq!(recovered["hooks"]["preferences"]["enabled"], true);
        finish(runtime, task).await;
    }

    {
        let (_dir, runtime, sender, metrics, stops, task) = setup(
            Some("b"),
            Some(Configuration::mock_defaults()),
            Duration::from_secs(2),
        )
        .await;
        sender
            .send(ScanResult::Devices(vec!["a", "b", "b"]))
            .unwrap();
        let snapshot = wait(&runtime, |s| {
            s["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["status"] == "completed")
        })
        .await;
        assert_eq!(snapshot["devices"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["devices"][0]["deviceId"], "b");
        let writes = metrics.lock().unwrap()["b"].writes;
        assert!(writes > 0);
        assert!(!metrics.lock().unwrap().contains_key("a"));
        let previous_scan = stops.load(Ordering::SeqCst);
        sender.send(ScanResult::Devices(vec!["b", "a"])).unwrap();
        runtime.request_device_scan().await.unwrap();
        wait(&runtime, |s| {
            s["discovery"]["status"] == "waiting" && stops.load(Ordering::SeqCst) > previous_scan
        })
        .await;
        assert_eq!(metrics.lock().unwrap()["b"].writes, writes);
        finish(runtime, task).await;
    }
}

#[tokio::test]
async fn discovery_stops_on_timeout_and_shutdown() {
    let (_dir, runtime, sender, _, stops, task) =
        setup(None, None, Duration::from_millis(30)).await;
    let failed = wait(&runtime, |s| s["discovery"]["status"] == "error").await;
    assert_eq!(failed["discovery"]["errorCode"], "BLUETOOTH_SCAN_TIMEOUT");
    assert_eq!(stops.load(Ordering::SeqCst), 1);
    sender.send(ScanResult::Devices(vec!["a"])).unwrap();
    runtime.request_device_scan().await.unwrap();
    wait(&runtime, |s| ready(s, "a")).await;
    finish(runtime, task).await;

    let (_dir, runtime, _sender, _, stops, task) = setup(None, None, Duration::from_secs(60)).await;
    finish(runtime, task).await;
    assert_eq!(stops.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn pairing_loss_stops_retries_until_verified_manual_connect() {
    let (_dir, runtime, sender, metrics, _, task) = setup(None, None, Duration::from_secs(2)).await;
    sender
        .send(ScanResult::Devices(vec!["lost", "other"]))
        .unwrap();
    wait(&runtime, |s| ready(s, "other")).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(metrics.lock().unwrap()["lost"].connections, 1);
    let snapshot = runtime.subscribe().await.0;
    assert_eq!(snapshot["devices"][0]["manualConnectionRequired"], true);
    assert!(
        snapshot["devices"][1]
            .get("manualConnectionRequired")
            .is_none()
    );
    runtime.connect("lost", true).await.unwrap();
    wait(&runtime, |s| ready(s, "lost") && ready(s, "other")).await;
    finish(runtime, task).await;
}
