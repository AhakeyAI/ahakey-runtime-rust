use super::Runtime;
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

/// Discovery reports observations only; connection facts belong to each worker.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceScan {
    pub status: String,
    pub last_scan_at_ms: Option<u64>,
    pub error_code: Option<String>,
    pub selected_device_id: Option<String>,
}

impl Default for DeviceScan {
    fn default() -> Self {
        Self {
            status: "inactive".into(),
            last_scan_at_ms: None,
            error_code: None,
            selected_device_id: None,
        }
    }
}
impl Runtime {
    pub async fn request_device_scan(&self) -> Result<DeviceScan> {
        let state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if state.device_scan.status == "inactive" {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        self.scan_wakeup.notify_one();
        Ok(state.device_scan.clone())
    }
    pub(crate) async fn discovery_stopping(&self) -> bool {
        self.state.lock().await.stopping
    }
    pub(crate) async fn wait_for_scan(&self) {
        self.scan_wakeup.notified().await;
    }
    pub(crate) async fn publish_scan(
        &self,
        status: &str,
        error: Option<&str>,
        selected: Option<&str>,
    ) {
        let mut state = self.state.lock().await;
        if state.stopping {
            return;
        }
        let previous = &state.device_scan;
        let next = DeviceScan {
            status: status.into(),
            error_code: error.map(str::to_owned),
            selected_device_id: selected.map(str::to_owned),
            last_scan_at_ms: if status == "scanning" {
                previous.last_scan_at_ms
            } else {
                Some(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64,
                )
            },
        };
        if next == *previous {
            return;
        }
        state.device_scan = next;
        let event = serde_json::json!(state.device_scan);
        state.emit("discovery.changed", event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

    type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
    async fn receive(socket: &mut Socket) -> Value {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(text) = message {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }
    async fn call(socket: &mut Socket, method: &str, params: Value) -> Value {
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":method,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let value = receive(socket).await;
        assert_eq!(value["id"], method);
        value
    }

    #[tokio::test]
    async fn authenticated_scan_contract_reports_state_without_changing_device_bindings() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::open(directory.path().join("state.json"))
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(crate::ipc::serve(
            listener,
            runtime.clone(),
            "scan-token".into(),
        ));
        let mut socket = connect_async(endpoint).await.unwrap().0;
        assert_eq!(
            call(&mut socket, "device.scan", json!({})).await["error"]["data"]["code"],
            "PERMISSION_DENIED"
        );
        let hello = call(&mut socket,"runtime.hello",json!({"protocol":{"major":1,"minor":0},"client":{"name":"scan-test","version":"1","kind":"studio"},"token":"scan-token"})).await;
        assert!(
            hello["result"]["methods"]
                .as_array()
                .unwrap()
                .contains(&json!("device.scan"))
        );
        assert_eq!(
            call(&mut socket, "device.scan", json!({})).await["error"]["data"]["code"],
            "UNSUPPORTED_CAPABILITY"
        );
        for invalid in [
            json!({"deviceId":"different-keyboard"}),
            json!(null),
            json!([]),
        ] {
            assert_eq!(
                call(&mut socket, "device.scan", invalid).await["error"]["data"]["code"],
                "INVALID_PARAMS"
            );
        }
        let subscription = call(
            &mut socket,
            "runtime.subscribe",
            json!({"topics":["state"],"cursor":null}),
        )
        .await;
        assert_eq!(
            subscription["result"]["snapshot"]["discovery"]["status"],
            "inactive"
        );
        runtime
            .publish_scan("scanning", None, Some("specific-keyboard"))
            .await;
        let event = receive(&mut socket).await;
        assert_eq!(event["params"]["type"], "discovery.changed");
        assert_eq!(
            event["params"]["subscriptionId"],
            subscription["result"]["subscriptionId"]
        );
        assert_eq!(
            event["params"]["data"]["selectedDeviceId"],
            "specific-keyboard"
        );
        assert!(event["params"]["data"]["lastScanAtMs"].is_null());
        runtime
            .publish_scan(
                "error",
                Some("BLUETOOTH_SCAN_TIMEOUT"),
                Some("specific-keyboard"),
            )
            .await;
        let failure = receive(&mut socket).await;
        assert_eq!(
            failure["params"]["data"]["errorCode"],
            "BLUETOOTH_SCAN_TIMEOUT"
        );
        assert!(failure["params"]["data"]["lastScanAtMs"].as_u64().unwrap() > 0);
        let before = runtime.subscribe().await.0;
        for _ in 0..2 {
            let accepted = call(&mut socket, "device.scan", json!({})).await;
            assert_eq!(accepted["result"], before["discovery"]);
        }
        // Repeated requests coalesce; they neither queue writes nor alter bindings.
        tokio::time::timeout(Duration::from_millis(100), runtime.wait_for_scan())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), runtime.wait_for_scan())
                .await
                .is_err()
        );
        assert_eq!(runtime.subscribe().await.0, before);
        socket.close(None).await.unwrap();
        server.abort();
        runtime.shutdown().await;
        assert_eq!(
            runtime.request_device_scan().await.unwrap_err().0,
            "RUNTIME_STOPPING"
        );
    }
}
