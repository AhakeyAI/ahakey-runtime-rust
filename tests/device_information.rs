use ahakey_runtime_rust::{
    ahakey::{
        device::AhaKey,
        hardware::Hardware,
        information::{DeviceInformation, FirmwareIdentity, Observation, Signal},
        state::HardwareState,
    },
    configuration::Configuration,
    error::Result,
    runtime::Runtime,
};
use async_trait::async_trait;
use serde_json::Value;
use std::time::Duration;

struct IdentifiedDevice {
    id: String,
    generation: usize,
    information: Option<DeviceInformation>,
}
#[async_trait]
impl Hardware for IdentifiedDevice {
    fn information(&self) -> Option<DeviceInformation> {
        self.information.clone()
    }
    async fn refresh_information(&mut self) {
        if let Some(info) = &mut self.information {
            info.signal = Signal::observed(-47);
        }
    }
    fn configuration_commands(&self, _: &Configuration) -> Result<Vec<Vec<u8>>> {
        panic!("identity is read-only")
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.generation += 1;
        let mut info = DeviceInformation::new(format!("{}-{}", self.id, self.generation));
        let revision = if self.id == "a" && self.generation == 1 {
            "hw1"
        } else {
            "hw2"
        };
        info.firmware =
            FirmwareIdentity::reported(format!("x1-c582-{revision}-p1-1.0.1-r001").as_bytes());
        if self.generation == 1 {
            info.capabilities.k1_routes = Observation::Supported;
        }
        self.information = Some(info);
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.information = None;
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            work_mode: 0,
            light_mode: 0,
            battery: Some(80),
            brightness: Some(50),
            lever_position: Some(1),
        })
    }
    async fn write_confirmed(&mut self, _: &[u8]) -> Result<()> {
        panic!("identity observation must not write")
    }
}
async fn until(runtime: &Runtime, predicate: impl Fn(&Value) -> bool) -> Value {
    let (initial, mut events) = runtime.subscribe().await;
    if predicate(&initial) {
        return initial;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            events.recv().await.unwrap();
            let snapshot = runtime.subscribe().await.0;
            if predicate(&snapshot) {
                return snapshot;
            }
        }
    })
    .await
    .expect("device state transition")
}
fn device<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["deviceId"] == id)
        .unwrap()
}
#[tokio::test]
async fn identity_and_query_evidence_are_isolated_per_device_and_connection() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    for id in ["a", "b"] {
        runtime
            .register(
                AhaKey {
                    device_id: id.into(),
                    name: format!("Keyboard {id}"),
                    hardware: Box::new(IdentifiedDevice {
                        id: id.into(),
                        generation: 0,
                        information: None,
                    }),
                },
                None,
                false,
            )
            .await
            .unwrap();
    }
    let initial =
        until(&runtime, |s| {
            s["devices"].as_array().unwrap().iter().all(|d| {
                d["connectionState"] == "ready" && d["information"]["signal"]["dbm"] == -47
            })
        })
        .await;
    assert_eq!(
        device(&initial, "a")["information"]["firmware"]["hardwareRevision"],
        "HW1"
    );
    assert_eq!(
        device(&initial, "b")["information"]["firmware"]["hardwareRevision"],
        "HW2"
    );
    let b_connection = device(&initial, "b")["information"]["connectionId"].clone();
    runtime.connect("a", false).await.unwrap();
    let disconnected = until(&runtime, |s| {
        device(s, "a")["connectionState"] == "disconnected"
    })
    .await;
    assert!(device(&disconnected, "a")["information"].is_null());
    assert_eq!(
        device(&disconnected, "b")["information"]["connectionId"],
        b_connection
    );
    runtime.connect("a", true).await.unwrap();
    let reconnected = until(&runtime, |s| device(s, "a")["connectionState"] == "ready").await;
    let info = &device(&reconnected, "a")["information"];
    assert_eq!(info["connectionId"], "a-2");
    assert_eq!(info["firmware"]["hardwareRevision"], "HW2");
    assert_eq!(info["capabilities"]["k1Routes"], "unknown");
    assert_eq!(
        device(&reconnected, "b")["information"]["connectionId"],
        b_connection
    );
    runtime.shutdown().await;
    let stopped = runtime.subscribe().await.0;
    assert!(
        stopped["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["information"].is_null())
    );
}
