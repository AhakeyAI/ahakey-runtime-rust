pub(crate) mod bluetooth;
mod hooks;
use crate::runtime::Runtime;
pub use hooks::parent_host;
use std::{path::PathBuf, sync::Arc};
use tokio::task::JoinHandle;

pub(crate) fn runtime_directory() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/AhaKey/runtime"),
    )
}

/// Only the macOS distribution contains these signed helper processes.
pub fn start_native(
    runtime: Arc<Runtime>,
    input_monitor: bool,
) -> std::io::Result<Vec<JoinHandle<()>>> {
    let exe = std::env::current_exe()?;
    let speech = exe
        .with_file_name("AhaKey Speech.app")
        .join("Contents/MacOS/ahakey-speech");
    let mut tasks = Vec::new();
    if speech.is_file() {
        tasks.push(tokio::spawn(crate::voice::native::run(
            runtime.clone(),
            speech,
        )));
    }
    if input_monitor {
        tasks.push(tokio::spawn(crate::input::monitor(
            runtime,
            exe.with_file_name("ahakey-input-monitor"),
        )));
    } else if std::env::var("AHAKEY_STUDIO_PERMISSION_GUIDE").as_deref() == Ok("1") {
        tasks.push(tokio::spawn(observe_input_permission(runtime)));
    }
    Ok(tasks)
}

// A new installation can grant Input Monitoring before opting in to the
// keyboard listener. IOHIDCheckAccess never opens a device or requests access.
async fn observe_input_permission(runtime: Arc<Runtime>) {
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOHIDCheckAccess(request: u32) -> u32;
    }
    // IOKit/hidsystem/IOHIDLib.h — IOHIDRequestType and IOHIDAccessType.
    const LISTEN_EVENT: u32 = 1;
    let mut poll = tokio::time::interval(std::time::Duration::from_secs(1));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = None;
    loop {
        poll.tick().await;
        let permission = match unsafe { IOHIDCheckAccess(LISTEN_EVENT) } {
            0 => "granted",
            1 => "denied",
            2 => "notDetermined",
            _ => "unknown",
        };
        if last != Some(permission) {
            runtime.report_input_permission(permission).await;
            last = Some(permission);
        }
    }
}

#[tokio::test]
async fn passive_grants_never_enable_input_or_override_a_live_listener() {
    use crate::input::{InputMessage, InputState};
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(dir.path().join("state.json")).await.unwrap();
    let (_, mut events) = runtime.subscribe().await;
    for permission in ["granted", "denied"] {
        runtime.report_input_permission(permission).await;
        let event = events.try_recv().unwrap();
        assert_eq!(event.kind, "input.changed");
        assert_eq!(event.data["permission"], permission);
        assert_eq!(event.data["status"], "disabled");
        assert_eq!(event.data["devices"], serde_json::json!([]));
        runtime.report_input_permission(permission).await;
        assert!(events.try_recv().is_err());
    }
    runtime
        .input_message(InputMessage::State(InputState {
            status: "listening".into(),
            permission: "granted".into(),
            devices: vec![],
        }))
        .await;
    runtime.report_input_permission("denied").await;
    assert_eq!(
        runtime.subscribe().await.0["input"]["permission"],
        "granted"
    );
}
