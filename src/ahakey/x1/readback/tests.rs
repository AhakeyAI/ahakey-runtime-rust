use super::*;
use crate::{
    ahakey::{
        device::AhaKey,
        hardware::Hardware,
        state::{HardwareState, X1State},
    },
    runtime::Runtime,
};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

fn unhex(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../../tests/fixtures/x1-readback.json")).unwrap()
}
fn hw2_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/x1-hw2-readback.json"
    ))
    .unwrap()
}
fn case(name: &str) -> Vec<u8> {
    unhex(fixture()["cases"][name]["response"].as_str().unwrap())
}
struct Cancelled(Arc<AtomicBool>);
impl Drop for Cancelled {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
struct Device {
    responses: Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>,
    fragment_size: Option<usize>,
    queries: usize,
    observations: BTreeMap<String, crate::ahakey::information::Observation>,
    round: usize,
    stall: bool,
    cancelled: Arc<AtomicBool>,
    writes: Arc<AtomicUsize>,
    connects: Arc<AtomicUsize>,
}
impl Device {
    fn new() -> Self {
        Self::from_capture(&fixture())
    }
    fn from_capture(capture: &Value) -> Self {
        Self {
            responses: Arc::new(Mutex::new(
                capture["responses"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(q, r)| (unhex(q), unhex(r.as_str().unwrap())))
                    .collect(),
            )),
            fragment_size: None,
            queries: 0,
            observations: BTreeMap::new(),
            round: 0,
            stall: false,
            cancelled: Arc::new(AtomicBool::new(false)),
            writes: Arc::new(AtomicUsize::new(0)),
            connects: Arc::new(AtomicUsize::new(0)),
        }
    }
    fn response(&mut self, request: Vec<u8>, response: Vec<u8>) {
        self.responses.lock().unwrap().insert(request, response);
    }
    fn into_device(self) -> AhaKey {
        AhaKey {
            device_id: "readable-x1".into(),
            name: "X1".into(),
            hardware: Box::new(self),
        }
    }
}
#[async_trait]
impl CommandTransport for Device {
    fn observe_readback(
        &mut self,
        target: &crate::configuration::ReadTarget,
        support: crate::ahakey::information::Observation,
    ) {
        self.observations.insert(target.capability_key(), support);
    }

    async fn query(&mut self, command: &[u8]) -> Result<Vec<u8>> {
        self.queries += 1;
        assert!(
            matches!(command[2], 0 | 0x9f | 0x87 | 0x88),
            "readback must not write or use 0x9D"
        );
        if command == frame(0x88, &[0]) {
            self.round += 1;
            if std::mem::take(&mut self.stall) {
                let _cancel = Cancelled(self.cancelled.clone());
                std::future::pending::<()>().await;
            }
        }
        let response = self
            .responses
            .lock()
            .unwrap()
            .get(command)
            .expect("query must exist in production C capture")
            .clone();
        if let Some(size) = self.fragment_size {
            use btleplug::api::{ValueNotification, bleuuid::uuid_from_u16};
            let fragments: Vec<_> = response
                .chunks(size)
                .map(|value| ValueNotification {
                    service_uuid: uuid_from_u16(0x7340),
                    uuid: uuid_from_u16(0x7344),
                    value: value.to_vec(),
                })
                .collect();
            let mut notifications = super::super::notifications::Notifications::new(
                Box::pin(
                    futures_util::stream::iter(fragments).chain(futures_util::stream::pending()),
                ),
                Box::pin(futures_util::stream::pending()),
            );
            notifications.response(command).await
        } else {
            Ok(response)
        }
    }
}
#[async_trait]
impl Hardware for Device {
    fn configuration_commands(
        &self,
        config: &crate::configuration::Configuration,
    ) -> Result<Vec<Vec<u8>>> {
        super::super::commands::configuration_commands(config)
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(X1State::from_bytes(&self.query(&frame(0, &[])).await?)
            .unwrap()
            .0)
    }
    async fn read_configuration(&mut self) -> Result<Option<ConfigurationReadback>> {
        let budget = if self.stall {
            Duration::from_millis(20)
        } else {
            Duration::from_secs(5)
        };
        read_bounded(self, budget).await
    }
    async fn write_confirmed(&mut self, _: &[u8]) -> Result<()> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn catalog_identity_legacy_fields_and_fragmented_capture() {
    {
        let mut device = Device::new();
        let observed = read(&mut device).await.unwrap().unwrap();
        assert_eq!(device.round, 1, "collect each field once");
        assert_eq!(device.queries, 54, "one catalog plus 53 field queries");
        assert_eq!(observed.device.brightness_percent, Some(35));
        assert!(observed.device.task_light_mode.is_none());
        for mode in &observed.modes {
            for (index, key) in mode.keys.iter().enumerate() {
                assert_eq!(
                    key.action,
                    Some(Action::Shortcut {
                        modifiers: vec![],
                        key_code: 7 + mode.mode * 4 + index as u8
                    })
                );
                assert_eq!(key.description, Some(format!("M{}K{}", mode.mode, index)));
                assert_eq!(key.raw_binding.len(), 100);
            }
            for (index, light) in mode.lights.iter().enumerate() {
                assert_eq!(light.effect, EFFECTS[(mode.mode as usize + index) % 17]);
            }
        }
        assert!(observed.complete_configuration().is_some());
        for name in [
            "empty",
            "macro",
            "chord",
            "nonAscii",
            "maximum",
            "tooLarge",
            "unsupportedType",
        ] {
            let decoded = key(&case(name), 0, 0).unwrap();
            match name {
                "empty" => {
                    assert_eq!(decoded.action, Some(Action::Disabled {}));
                    assert_eq!(decoded.description.as_deref(), Some(""));
                }
                "macro" => assert!(matches!(decoded.action, Some(Action::Macro { .. }))),
                "nonAscii" => {
                    assert!(decoded.description.is_none());
                    assert_eq!(decoded.raw_description, Some(vec![255]));
                }
                "tooLarge" | "unsupportedType" => {
                    assert!(decoded.action.is_none());
                    assert!(decoded.raw_binding.is_empty());
                    assert_eq!(
                        decoded.read_status,
                        Some(if name == "tooLarge" { 3 } else { 2 })
                    );
                }
                _ => {
                    assert!(decoded.action.is_none());
                    assert_eq!(decoded.raw_binding.len(), 100);
                }
            }
        }
    }

    for identity in [
        frame(0x9f, b"\0x1-c582-hw2-p1-1.0.1-r001"),
        frame(0x9f, b"\0future-x1-firmware"),
        frame(0x9f, &[0]),
    ] {
        let mut device = Device::new();
        device.response(frame(0x9f, &[]), identity);
        assert!(
            read(&mut device)
                .await
                .unwrap()
                .unwrap()
                .complete_configuration()
                .is_some()
        );
        assert_eq!(device.queries, 54);
    }

    {
        let mut device = Device::from_capture(&hw2_fixture());
        device.fragment_size = Some(20);
        let observed = read(&mut device).await.unwrap().unwrap();
        assert_eq!(device.queries, 54);
        assert_eq!(observed.device.brightness_percent, Some(35));
        assert_eq!(observed.modes.len(), 4);
        for mode in &observed.modes {
            assert_eq!(mode.keys.len(), 4);
            assert_eq!(mode.lights.len(), 9);
        }
        assert_eq!(
            observed.modes[0].keys[0].description.as_deref(),
            Some("Voice")
        );
        assert!(matches!(
            observed.modes[0].keys[2].action,
            Some(Action::Macro { .. })
        ));
        assert!(observed.complete_configuration().is_some());
    }

    for response in [
        frame(0x9f, &[]),
        frame(0x9f, &[1]),
        frame(0x88, &[0]),
        vec![0xaa, 0xbb, 0x9f, 0, 0],
    ] {
        let mut device = Device::new();
        device.response(frame(0x9f, &[]), response);
        assert_eq!(
            read(&mut device).await.unwrap_err().0,
            "DEVICE_INVALID_RESPONSE"
        );
        assert_eq!(device.queries, 1);
    }

    {
        use crate::{
            ahakey::information::Observation,
            configuration::{ReadSelection, ReadTarget},
        };
        for (command, target) in [
            (frame(0x88, &[0]), ReadTarget::Brightness {}),
            (frame(0x87, &[0, 0]), ReadTarget::Key { mode: 0, index: 0 }),
        ] {
            let mut device = Device::new();
            device.response(command.clone(), frame(command[2], &[0]));
            let observed = read(&mut device).await.unwrap().unwrap();
            assert!(observed.complete_configuration().is_none());
            assert!(
                observed
                    .modes
                    .iter()
                    .find(|m| m.mode == 3)
                    .unwrap()
                    .keys
                    .iter()
                    .all(|k| k.action.is_some())
            );
            assert_eq!(
                device.observations[&target.capability_key()],
                Observation::Unsupported
            );
            assert_eq!(device.observations["key:3:3"], Observation::Supported);
            assert!(
                read_selected(&mut device, &ReadSelection(vec![target]))
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn selected_reads_distinguish_unknown_fields_from_invalid_frames() {
    {
        use crate::configuration::{ReadSelection, ReadTarget};
        for target in [
            ReadTarget::Brightness {},
            ReadTarget::Key { mode: 2, index: 3 },
            ReadTarget::Lights { mode: 1 },
        ] {
            let mut device = Device::new();
            device.responses.lock().unwrap().retain(|request, _| {
                *request == frame(0x9f, &[])
                    || match target {
                        ReadTarget::Brightness {} => *request == frame(0x88, &[0]),
                        ReadTarget::Key { mode, index } => *request == frame(0x87, &[mode, index]),
                        ReadTarget::Lights { mode } => {
                            (0..9).any(|state| *request == frame(0x88, &[1, mode, state]))
                        }
                    }
            });
            let read = read_selected(&mut device, &ReadSelection(vec![target.clone()]))
                .await
                .unwrap()
                .unwrap();
            assert!(read.complete_configuration().is_none());
            assert_eq!(
                device.queries,
                if matches!(target, ReadTarget::Lights { .. }) {
                    10
                } else {
                    2
                }
            );
            assert_eq!(
                read.device.brightness_percent,
                if matches!(target, ReadTarget::Brightness {}) {
                    Some(35)
                } else {
                    None
                }
            );
            assert_eq!(device.observations.len(), 1);
            if let ReadTarget::Key { mode, index } = target {
                assert_eq!(read.modes.len(), 1);
                assert_eq!(read.modes[0].mode, mode);
                assert_eq!(read.modes[0].keys.len(), 1);
                assert_eq!(read.modes[0].keys[0].role, ROLES[index as usize]);
            }
        }
        let mut device = Device::new();
        assert_eq!(
            read_selected(
                &mut device,
                &ReadSelection(vec![ReadTarget::Key { mode: 4, index: 0 }])
            )
            .await
            .unwrap_err()
            .0,
            "INVALID_PARAMS"
        );
        assert_eq!(device.queries, 0);
    }

    {
        use crate::{
            ahakey::information::Observation,
            configuration::{ReadSelection, ReadTarget},
        };
        let mut device = Device::new();
        device.response(frame(0x87, &[1, 2]), frame(0x87, &[0, 3, 2, 0, 0, 0]));
        assert_eq!(
            read_selected(
                &mut device,
                &ReadSelection(vec![ReadTarget::Key { mode: 1, index: 2 }])
            )
            .await
            .unwrap_err()
            .0,
            "DEVICE_INVALID_RESPONSE"
        );
        assert_eq!(device.observations["key:1:2"], Observation::Unknown);
        assert_eq!(device.queries, 2);
    }

    for name in ["chord", "nonAscii", "tooLarge", "unsupportedType"] {
        let response = case(name);
        let expected = key(&response, 0, 0).unwrap();
        let mut device = Device::new();
        device.response(frame(0x87, &[0, 0]), response);
        let result = read(&mut device).await.unwrap().unwrap();
        assert_eq!(device.round, 1);
        assert_eq!(device.queries, 54);
        assert_eq!(result.modes[0].keys[0], expected);
        assert!(result.complete_configuration().is_none());
    }

    {
        let base = unhex(fixture()["responses"]["aabb870000ccdd"].as_str().unwrap());
        for field in [4, 5, 6, 7, 9] {
            let mut invalid_key = base.clone();
            invalid_key[field] ^= 0x80;
            assert_eq!(
                key(&invalid_key, 0, 0).unwrap_err().0,
                "DEVICE_INVALID_RESPONSE"
            );
        }
        for command in [frame(0x88, &[0]), frame(0x88, &[1, 1, 0])] {
            let response = Device::new().responses.lock().unwrap()[&command].clone();
            let changes = if command.len() == 6 {
                vec![(4, 1), (5, 101)]
            } else {
                vec![(4, 0), (5, 0), (6, 1), (7, 17)]
            };
            let mut invalid_responses = vec![
                response[..response.len() - 1].to_vec(),
                [response.clone(), vec![0]].concat(),
            ];
            for (field, value) in changes {
                let mut malformed = response.clone();
                malformed[field] = value;
                invalid_responses.push(malformed);
            }
            for malformed in invalid_responses {
                let mut device = Device::new();
                device.response(command.clone(), malformed);
                assert_eq!(
                    read(&mut device).await.unwrap_err().0,
                    "DEVICE_INVALID_RESPONSE"
                );
            }
        }
        let mut zero = Device::new();
        zero.response(frame(0x88, &[0]), frame(0x88, &[0, 0, 0]));
        let result = read(&mut zero).await.unwrap().unwrap();
        assert_eq!(result.device.brightness_percent, Some(0));
        assert!(result.complete_configuration().is_none());
    }
}

#[tokio::test]
async fn read_deadline_and_authenticated_reconnection() {
    {
        let mut device = Device::new();
        device.stall = true;
        assert_eq!(
            read_bounded(&mut device, Duration::from_millis(5))
                .await
                .unwrap_err()
                .0,
            "DEVICE_TIMEOUT"
        );
        assert!(device.cancelled.load(Ordering::SeqCst));
        assert!(
            read(&mut device)
                .await
                .unwrap()
                .unwrap()
                .complete_configuration()
                .is_some()
        );
    }

    worker_and_authenticated_websocket_read_real_protocol_and_reconnect_without_writes().await;
}

async fn worker_and_authenticated_websocket_read_real_protocol_and_reconnect_without_writes() {
    for scenario in ["complete", "hw2", "tooLarge", "timeout"] {
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::open(directory.path().join("state.json"))
            .await
            .unwrap();
        let mut device = if scenario == "hw2" {
            Device::from_capture(&hw2_fixture())
        } else {
            Device::new()
        };
        device.fragment_size = Some(20);
        if scenario == "tooLarge" {
            device.response(frame(0x87, &[0, 0]), case("tooLarge"));
        }
        device.stall = scenario == "timeout";
        let responses = device.responses.clone();
        let connects = device.connects.clone();
        let writes = device.writes.clone();
        runtime
            .register(device.into_device(), None, false)
            .await
            .unwrap();
        ready(&runtime, "ready").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(crate::ipc::serve(
            listener,
            runtime.clone(),
            "test-token".into(),
        ));
        let (mut socket, _) = connect_async(endpoint).await.unwrap();
        for (method, params) in [
            (
                "runtime.hello",
                json!({"protocol":{"major":1,"minor":0},"client":{"name":"readback-test","version":"1","kind":"cli"},"token":"test-token"}),
            ),
            ("configuration.get", json!({"deviceId":"readable-x1"})),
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
                panic!("expected response");
            };
            let reply: Value = serde_json::from_str(&text).unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            if method == "configuration.get" {
                assert_eq!(
                    reply["result"]["configuration"].is_null(),
                    scenario == "tooLarge"
                );
                if scenario == "tooLarge" {
                    assert_eq!(
                        reply["result"]["readback"]["modes"][0]["keys"][0]["readStatus"],
                        3
                    );
                }
            }
        }
        assert_eq!(
            connects.load(Ordering::SeqCst),
            if scenario == "timeout" { 2 } else { 1 }
        );
        if scenario == "complete" {
            let before_read = runtime.configuration("readable-x1").await.unwrap();
            responses
                .lock()
                .unwrap()
                .get_mut(&frame(0x87, &[0, 0]))
                .unwrap()[11] = b'8';
            let mut method = "configuration.read";
            for _ in 0..100 {
                socket.send(Message::Text(json!({"jsonrpc":"2.0","id":"explicit-read","method":method,"params":{"deviceId":"readable-x1"}}).to_string().into())).await.unwrap();
                let Message::Text(text) =
                    tokio::time::timeout(Duration::from_secs(5), socket.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap()
                else {
                    panic!("response");
                };
                let reply: Value = serde_json::from_str(&text).unwrap();
                assert!(reply.get("error").is_none(), "{reply}");
                if method == "configuration.read" {
                    assert_eq!(reply["result"]["status"], "reading");
                }
                if reply["result"]["read"]["status"] == "completed" {
                    break;
                }
                method = "configuration.get";
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let read = runtime.configuration("readable-x1").await.unwrap();
            assert_eq!(read.read.as_ref().unwrap().status, "completed");
            assert_eq!(
                read.configuration.as_ref().unwrap().modes[0].keys[0].description,
                "M8K0"
            );
            assert_ne!(before_read.base_token, read.base_token);
            assert_eq!(
                connects.load(Ordering::SeqCst),
                1,
                "explicit read does not reconnect a healthy device"
            );
            let initial = runtime.configuration("readable-x1").await.unwrap();
            runtime.connect("readable-x1", false).await.unwrap();
            ready(&runtime, "disconnected").await;
            responses
                .lock()
                .unwrap()
                .get_mut(&frame(0x87, &[0, 0]))
                .unwrap()[11] = b'9';
            runtime.connect("readable-x1", true).await.unwrap();
            ready(&runtime, "ready").await;
            let fresh = runtime.configuration("readable-x1").await.unwrap();
            assert_ne!(initial.base_token, fresh.base_token);
            assert_eq!(
                fresh.configuration.as_ref().unwrap().modes[0].keys[0].description,
                "M9K0"
            );
        }
        socket.close(None).await.unwrap();
        server.abort();
        let _ = server.await;
        let previous = runtime
            .configuration("readable-x1")
            .await
            .unwrap()
            .base_token;
        runtime.shutdown().await;
        drop(runtime);
        if scenario == "complete" {
            let restarted = Runtime::open(directory.path().join("state.json"))
                .await
                .unwrap();
            let mut hardware = Device::new();
            hardware.responses = responses;
            hardware.writes = writes.clone();
            restarted
                .register(hardware.into_device(), None, false)
                .await
                .unwrap();
            ready(&restarted, "ready").await;
            let document = restarted.configuration("readable-x1").await.unwrap();
            assert_ne!(document.base_token, previous);
            assert_eq!(
                document.configuration.unwrap().modes[0].keys[0].description,
                "M9K0"
            );
            restarted.shutdown().await;
        }
        assert_eq!(writes.load(Ordering::SeqCst), 0);
    }
}

async fn ready(runtime: &Runtime, wanted: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if runtime.subscribe().await.0["devices"][0]["connectionState"] == wanted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn voice_ownership_requires_verified_route_or_typed_legacy_state() {
    struct Unverified(Device);
    #[async_trait]
    impl CommandTransport for Unverified {
        async fn query(&mut self, request: &[u8]) -> Result<Vec<u8>> {
            self.0.query(request).await
        }
        async fn read_voice_route(&mut self, _: u8) -> Result<Option<super::super::k1::Route>> {
            Err(Error("CAPABILITY_UNVERIFIED"))
        }
    }
    let mut io = Unverified(Device::new());
    let read = read_selected(
        &mut io,
        &crate::configuration::ReadSelection(vec![crate::configuration::ReadTarget::Key {
            mode: 0,
            index: 0,
        }]),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(read.modes[0].keys[0].action.is_none());
    assert!(read.modes[0].keys[0].voice_route.is_none());
    assert!(read.modes[0].keys[0].description.is_some());
    assert!(!read.modes[0].keys[0].raw_binding.is_empty());

    struct Probe(Vec<u8>);
    #[async_trait]
    impl CommandTransport for Probe {
        async fn query(&mut self, q: &[u8]) -> Result<Vec<u8>> {
            assert_eq!(q, frame(0x96, &[]));
            Ok(self.0.clone())
        }
    }
    for state in 0..=4 {
        assert_eq!(
            legacy_voice_state(&mut Probe(frame(0x96, &[0, state])))
                .await
                .unwrap(),
            Some(state)
        );
    }
    for status in 0..=1 {
        assert_eq!(
            legacy_voice_state(&mut Probe(frame(0x96, &[status])))
                .await
                .unwrap(),
            None
        );
    }
    assert_eq!(
        legacy_voice_state(&mut Probe(frame(0x96, &[0, 5])))
            .await
            .unwrap_err()
            .0,
        "DEVICE_INVALID_RESPONSE"
    );
}
