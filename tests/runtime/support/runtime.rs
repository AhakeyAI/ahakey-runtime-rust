use ahakey_runtime_rust::{
    ahakey::{device::AhaKey, hardware::Hardware},
    configuration::{Apply, Configuration},
    ipc,
    runtime::Runtime,
    wire::{ConfigurationDocument, Operation},
};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

pub(crate) async fn serve(runtime: &Arc<Runtime>) -> (String, JoinHandle<std::io::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(ipc::serve(listener, runtime.clone(), "test-token".into()));
    (endpoint, server)
}

// Snapshot and event subscription are atomic, so changes cannot slip between checks.
pub(crate) async fn until(runtime: &Runtime, matches: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (snapshot, mut events) = runtime.subscribe().await;
            if matches(&snapshot) {
                return snapshot;
            }
            events.recv().await.unwrap();
        }
    })
    .await
    .expect("device state transition")
}

pub(crate) async fn ready(runtime: &Runtime) {
    until(runtime, |s| s["devices"][0]["connectionState"] == "ready").await;
}

pub(crate) async fn first_operation_id(runtime: &Runtime) -> String {
    let snapshot = until(runtime, |s| s["operations"][0]["operationId"].is_string()).await;
    snapshot["operations"][0]["operationId"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub(crate) async fn wait_read(
    runtime: &Runtime,
    device: &str,
    request_id: &str,
) -> ConfigurationDocument {
    let (_, mut events) = runtime.subscribe().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let document = runtime.configuration(device).await.unwrap();
            if document
                .read
                .as_ref()
                .is_some_and(|read| read.request_id == request_id && read.status != "reading")
            {
                return document;
            }
            events.recv().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("configuration read {request_id} did not finish"))
}

async fn wait_operation(runtime: &Runtime, id: &str, include_paused: bool) -> Operation {
    let (_, mut events) = runtime.subscribe().await;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(op) = runtime.operation(id).await
                && (op.terminal() || (include_paused && op.status == "paused"))
            {
                return op;
            }
            events.recv().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("operation {id} did not settle"))
}

pub(crate) async fn terminal(runtime: &Runtime, id: &str) -> Operation {
    wait_operation(runtime, id, false).await
}

pub(crate) async fn settle(runtime: &Runtime, id: &str) -> Operation {
    wait_operation(runtime, id, true).await
}

pub(crate) async fn setup(
    hardware: Box<dyn Hardware>,
    simulated: bool,
    initial: Option<Configuration>,
) -> (TempDir, Arc<Runtime>) {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    runtime
        .register(
            AhaKey {
                device_id: "test-x1".into(),
                name: "Test X1".into(),
                hardware,
            },
            initial,
            simulated,
        )
        .await
        .unwrap();
    ready(&runtime).await;
    (directory, runtime)
}
pub(crate) fn apply(token: &str, id: &str) -> Apply {
    let mut request: Apply = serde_json::from_str(include_str!(
        "../../../contracts/runtime-v1/fixtures/apply.json"
    ))
    .unwrap();
    request.device_id = "test-x1".into();
    request.operation_id = id.into();
    request.base_token = token.into();
    request
}
