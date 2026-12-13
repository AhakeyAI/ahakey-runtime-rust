use ahakey_runtime_rust::{
    input::{InputDevice, InputMessage, InputState, KeyEvent},
    runtime::Runtime,
    voice::{Gesture, Preferences, Trigger},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

fn source() -> InputMessage {
    InputMessage::State(InputState {
        status: "listening".into(),
        permission: "granted".into(),
        devices: vec![InputDevice {
            input_device_id: "hid-a".into(),
            name: "AhaKey".into(),
            stable_id: Some("physical-a".into()),
            pressed_usages: vec![],
        }],
    })
}
fn key(usage: u32, pressed: bool) -> InputMessage {
    InputMessage::Key(KeyEvent {
        input_device_id: "hid-a".into(),
        name: "AhaKey".into(),
        usage,
        pressed,
        timestamp_ms: "0".into(),
        held_ms: None,
    })
}
async fn ready() -> (tempfile::TempDir, Arc<Runtime>, mpsc::Receiver<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(dir.path().join("state.json")).await.unwrap();
    let (tx, rx) = mpsc::channel(32);
    runtime.attach_voice(tx).await;
    runtime.voice_event(json!({"type":"permissions","microphone":"granted","speech":"granted","accessibility":true})).await;
    runtime.input_message(source()).await;
    runtime
        .configure_voice(Preferences {
            enabled: true,
            input_device_id: Some("hid-a".into()),
            auto_insert: true,
            ..Default::default()
        })
        .await
        .unwrap();
    (dir, runtime, rx)
}
async fn advance(ms: u64) {
    tokio::time::advance(Duration::from_millis(ms)).await;
    tokio::task::yield_now().await;
}
#[tokio::test(start_paused = true)]
async fn combined_short_and_long_gestures_work_without_studio_and_output_once() {
    let (_dir, runtime, mut rx) = ready().await;
    runtime.input_message(key(109, true)).await;
    assert!(runtime.voice().await.press_pending);
    assert!(rx.try_recv().is_err());
    assert_eq!(
        runtime
            .configure_voice(Preferences::default())
            .await
            .unwrap_err()
            .0,
        "VOICE_BUSY"
    );
    assert_eq!(
        runtime.control_voice("start", None).await.unwrap_err().0,
        "VOICE_BUSY"
    );
    advance(150).await;
    runtime.input_message(key(109, false)).await;
    let start = rx.try_recv().unwrap();
    assert_eq!(start["command"], "start");
    assert_eq!(runtime.voice().await.gesture, Some(Gesture::ShortPress));
    runtime.input_message(key(109, true)).await;
    assert!(rx.try_recv().is_err());
    runtime.input_message(key(109, false)).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    let final_event = json!({"type":"final","sessionId":start["sessionId"],"text":"short"});
    runtime.voice_event(final_event.clone()).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "insert");
    runtime.voice_event(final_event).await;
    assert!(rx.try_recv().is_err());
    runtime
        .voice_event(json!({"type":"output","sessionId":start["sessionId"],"result":"pasteSent"}))
        .await;
    advance(600).await;
    assert!(
        rx.try_recv().is_err(),
        "old tap timer must not restart audio"
    );
    runtime.input_message(key(109, true)).await;
    runtime.input_message(key(109, true)).await;
    advance(499).await;
    assert!(rx.try_recv().is_err());
    advance(1).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "start");
    assert_eq!(runtime.voice().await.gesture, Some(Gesture::LongPress));
    runtime.input_message(key(110, false)).await;
    assert!(rx.try_recv().is_err());
    runtime.input_message(key(109, false)).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    runtime.shutdown().await;
}
#[tokio::test(start_paused = true)]
async fn modifiers_cannot_start_a_route_but_release_keeps_the_original_owner() {
    let (_dir, runtime, mut rx) = ready().await;
    runtime.input_message(key(225, true)).await;
    runtime.input_message(key(109, true)).await;
    runtime.input_message(key(225, false)).await;
    runtime.input_message(key(109, false)).await;
    advance(600).await;
    assert!(rx.try_recv().is_err());
    runtime.input_message(key(109, true)).await;
    runtime.input_message(key(225, true)).await;
    advance(500).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "start");
    runtime.input_message(key(109, false)).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    runtime.shutdown().await;
}
#[tokio::test(start_paused = true)]
async fn permission_loss_disconnect_helper_exit_and_shutdown_invalidate_pending_timers() {
    for loss in ["permission", "input", "helper", "shutdown"] {
        let (_dir, runtime, mut rx) = ready().await;
        runtime.input_message(key(109, true)).await;
        match loss {
            "permission" => {
                runtime
                    .voice_event(
                        json!({"type":"permissions","microphone":"denied","speech":"granted"}),
                    )
                    .await
            }
            "input" => {
                runtime
                    .input_message(InputMessage::State(InputState::default()))
                    .await
            }
            "helper" => runtime.detach_voice().await,
            _ => runtime.shutdown().await,
        }
        advance(1_000).await;
        assert!(!runtime.voice().await.press_pending);
        while let Ok(command) = rx.try_recv() {
            assert_ne!(command["command"], "start", "{loss}");
        }
        runtime.shutdown().await;
    }
}
#[tokio::test(start_paused = true)]
async fn a_new_press_cannot_be_started_by_an_old_timer_or_stop_manual_preview() {
    let (_dir, runtime, mut rx) = ready().await;
    runtime.input_message(key(109, true)).await;
    advance(250).await;
    runtime.input_message(key(109, false)).await;
    let id = runtime.voice().await.session_id;
    rx.try_recv().unwrap();
    runtime
        .control_voice("cancel", id.as_deref())
        .await
        .unwrap();
    rx.try_recv().unwrap();
    runtime.input_message(key(109, true)).await;
    advance(250).await;
    assert!(rx.try_recv().is_err());
    advance(250).await;
    let start = rx.try_recv().unwrap();
    runtime
        .voice_event(json!({"type":"final","sessionId":start["sessionId"],"text":"auto stop"}))
        .await;
    rx.try_recv().unwrap();
    runtime
        .voice_event(json!({"type":"output","sessionId":start["sessionId"],"result":"copied"}))
        .await;
    runtime.control_voice("start", None).await.unwrap();
    rx.try_recv().unwrap();
    runtime.input_message(key(109, false)).await;
    assert!(
        rx.try_recv().is_err(),
        "release of finished recording must not stop preview"
    );
    assert_eq!(runtime.voice().await.status, "recording");
    runtime.shutdown().await;
}
#[test]
fn legacy_preferences_keep_their_trigger_and_new_thresholds_are_validated() {
    let legacy: Preferences = serde_json::from_value(json!({"enabled":false,"inputDeviceId":null,"trigger":"hold","locale":"en-US","autoInsert":false,"onDeviceOnly":false})).unwrap();
    assert_eq!(legacy.trigger, Trigger::Hold);
    assert_eq!(legacy.long_press_threshold_ms, 500);
    assert_eq!(Preferences::default().trigger, Trigger::Combined);
    for (threshold, valid) in [
        (199, false),
        (200, true),
        (500, true),
        (2000, true),
        (2001, false),
    ] {
        assert_eq!(
            Preferences {
                long_press_threshold_ms: threshold,
                ..Default::default()
            }
            .validate()
            .is_ok(),
            valid
        );
    }
}

use ahakey_runtime_rust::{
    ahakey::{
        device::AhaKey, hardware::Hardware, information::DeviceInformation, state::HardwareState,
    },
    configuration::Configuration,
    error::Result,
};
use async_trait::async_trait;
use std::sync::atomic::{AtomicU8, Ordering};
struct Keyboard {
    mode: Arc<AtomicU8>,
    connection: String,
}
#[async_trait]
impl Hardware for Keyboard {
    fn information(&self) -> Option<DeviceInformation> {
        Some(DeviceInformation::new(self.connection.clone()))
    }
    fn configuration_commands(&self, _: &Configuration) -> Result<Vec<Vec<u8>>> {
        panic!("voice gesture never writes BLE")
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.connection = uuid::Uuid::new_v4().to_string();
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        Ok(HardwareState {
            work_mode: self.mode.load(Ordering::SeqCst),
            light_mode: 0,
            battery: Some(80),
            lever_position: None,
            brightness: None,
        })
    }
    async fn write_confirmed(&mut self, _: &[u8]) -> Result<()> {
        panic!("voice gesture never writes BLE")
    }
}
async fn keyboard(runtime: &Arc<Runtime>, id: &str) -> Arc<AtomicU8> {
    let mode = Arc::new(AtomicU8::new(0));
    runtime
        .register(
            AhaKey {
                device_id: id.into(),
                name: "Same keyboard name".into(),
                hardware: Box::new(Keyboard {
                    mode: mode.clone(),
                    connection: String::new(),
                }),
            },
            None,
            false,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if runtime.subscribe().await.0["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["deviceId"] == id && d["connectionState"] == "ready")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    mode
}
async fn route_mode(runtime: &Arc<Runtime>, expected: u8) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if runtime
                .voice()
                .await
                .route_context
                .is_some_and(|c| c.mode == expected)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn bound_keyboard_mode_and_connection_own_gestures_and_recovery() {
    let (dir, runtime, mut rx) = ready().await;
    let first = keyboard(&runtime, "ble-a").await;
    let other = keyboard(&runtime, "ble-b").await;
    let mut prefs = runtime.voice().await.preferences;
    prefs.device_id = Some("missing".into());
    assert_eq!(
        runtime.configure_voice(prefs.clone()).await.unwrap_err().0,
        "VOICE_DEVICE_NOT_READY"
    );
    prefs.device_id = Some("ble-a".into());
    runtime.configure_voice(prefs).await.unwrap();
    let initial_connection = runtime.voice().await.route_context.unwrap().connection_id;
    runtime.input_message(key(109, true)).await;
    first.store(1, Ordering::SeqCst);
    route_mode(&runtime, 1).await;
    assert!(!runtime.voice().await.press_pending);
    runtime.input_message(key(109, false)).await;
    tokio::time::sleep(Duration::from_millis(510)).await;
    assert!(
        rx.try_recv().is_err(),
        "old mode threshold and release must not begin recording"
    );
    runtime.input_message(key(109, true)).await;
    other.store(2, Ordering::SeqCst);
    let start = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(start["command"], "start");
    assert_eq!(runtime.voice().await.gesture, Some(Gesture::LongPress));
    first.store(2, Ordering::SeqCst);
    route_mode(&runtime, 2).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    runtime.input_message(key(109, false)).await;
    assert!(rx.try_recv().is_err());
    runtime
        .voice_event(
            json!({"type":"final","sessionId":start["sessionId"],"text":"keep held speech"}),
        )
        .await;
    assert_eq!(runtime.voice().await.text, "keep held speech");
    rx.try_recv().unwrap();
    runtime
        .voice_event(json!({"type":"output","sessionId":start["sessionId"],"result":"copied"}))
        .await;
    runtime.input_message(key(109, true)).await;
    runtime.input_message(key(109, false)).await;
    let tap = rx.try_recv().unwrap();
    assert_eq!(tap["command"], "start");
    first.store(3, Ordering::SeqCst);
    route_mode(&runtime, 3).await;
    assert_eq!(runtime.voice().await.status, "recording");
    assert_eq!(runtime.voice().await.gesture, Some(Gesture::ShortPress));
    assert!(
        rx.try_recv().is_err(),
        "mode change retains a tap-started session"
    );
    runtime.input_message(key(109, true)).await;
    runtime.input_message(key(109, false)).await;
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    runtime
        .voice_event(json!({"type":"final","sessionId":tap["sessionId"],"text":"keep tap policy"}))
        .await;
    assert_eq!(rx.try_recv().unwrap()["command"], "insert");
    runtime
        .voice_event(json!({"type":"output","sessionId":tap["sessionId"],"result":"copied"}))
        .await;
    runtime.input_message(key(109, true)).await;
    runtime.connect("ble-a", false).await.unwrap();
    assert!(!runtime.voice().await.route_ready);
    runtime.input_message(key(109, false)).await;
    tokio::time::sleep(Duration::from_millis(510)).await;
    assert!(rx.try_recv().is_err());
    runtime.shutdown().await;
    drop(runtime);
    let restarted = Runtime::open(dir.path().join("state.json")).await.unwrap();
    let (tx, mut recovered) = mpsc::channel(32);
    restarted.attach_voice(tx).await;
    restarted.input_message(source()).await;
    restarted
        .voice_event(json!({"type":"permissions","microphone":"granted","speech":"granted"}))
        .await;
    assert_eq!(
        restarted.voice().await.preferences.device_id.as_deref(),
        Some("ble-a")
    );
    assert!(!restarted.voice().await.route_ready);
    keyboard(&restarted, "ble-a").await;
    route_mode(&restarted, 0).await;
    assert_ne!(
        restarted.voice().await.route_context.unwrap().connection_id,
        initial_connection
    );
    assert!(
        recovered.try_recv().is_err(),
        "reconnection must never start audio"
    );
    restarted.shutdown().await;
}

#[path = "runtime/support/client.rs"]
mod rpc;
#[tokio::test]
async fn authenticated_voice_contract_preserves_gesture_capabilities_and_validates_settings() {
    let (_dir, runtime, _rx) = ready().await;
    runtime
        .configure_voice(Preferences {
            enabled: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(ahakey_runtime_rust::ipc::serve(
        listener,
        runtime.clone(),
        "test-token".into(),
    ));
    let mut client = rpc::Client::open(&endpoint).await;
    assert_eq!(
        client.call("voice.get", json!({})).await["error"]["data"]["code"],
        "PERMISSION_DENIED"
    );
    assert_eq!(
        client
            .call("voice.routes", json!({"deviceId":"unknown"}))
            .await["error"]["data"]["code"],
        "PERMISSION_DENIED"
    );
    client.hello().await;
    client.subscribe().await;
    assert_eq!(
        client
            .call("voice.routes", json!({"deviceId":"unknown"}))
            .await["error"]["data"]["code"],
        "DEVICE_NOT_FOUND"
    );
    assert_eq!(
        client
            .call("voice.routes", json!({"deviceId":"unknown", "extra":true}))
            .await["error"]["data"]["code"],
        "INVALID_PARAMS"
    );
    let prefs = json!({"enabled":true,"inputDeviceId":"hid-a","deviceId":null,"trigger":"combined","longPressThresholdMs":250,"locale":"zh-CN","autoInsert":true,"onDeviceOnly":false});
    let accepted = client.call("voice.configure", prefs.clone()).await;
    assert_eq!(
        accepted["result"]["preferences"]["longPressThresholdMs"],
        250
    );
    assert!(
        accepted["result"]["supportedTriggers"]
            .as_array()
            .unwrap()
            .contains(&json!("combined"))
    );
    for patch in [
        json!({"longPressThresholdMs":199}),
        json!({"longPressThresholdMs":2001}),
        json!({"longPressThresholdMs":500.1}),
        json!({"unexpected":true}),
        json!({"trigger":"unknown"}),
    ] {
        let mut invalid = prefs.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            client
                .call("voice.configure", invalid)
                .await
                .get("error")
                .is_some()
        );
    }
    runtime.input_message(key(109, true)).await;
    let pending = client.call("voice.get", json!({})).await;
    assert_eq!(pending["result"]["pressPending"], true);
    runtime.input_message(key(109, false)).await;
    let recording = client.call("voice.get", json!({})).await;
    assert_eq!(recording["result"]["gesture"], "shortPress");
    assert!(
        client
            .events
            .iter()
            .any(|v| v["params"]["type"] == "voice.changed"
                && v["params"]["data"]["pressPending"] == true)
    );
    runtime.shutdown().await;
    drop(client);
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn an_input_snapshot_without_the_owner_cannot_synthesize_a_short_tap() {
    let (_dir, runtime, mut rx) = ready().await;
    runtime.input_message(key(109, true)).await;
    runtime.input_message(source()).await;
    assert!(!runtime.voice().await.press_pending);
    advance(600).await;
    runtime.input_message(key(109, false)).await;
    assert!(rx.try_recv().is_err());
    runtime.shutdown().await;
}
