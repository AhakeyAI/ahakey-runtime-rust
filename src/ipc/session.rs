//! One socket reader/writer, timeouts, decoding and ordered event delivery.
use super::{
    MAX_MESSAGE_BYTES,
    client::ClientSession,
    protocol::{Request, failure, request_valid},
    server::validate_upgrade,
};
use crate::{runtime::Runtime, wire::METHODS};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
pub(super) async fn session(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    runtime: Arc<Runtime>,
    token: String,
) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES))
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_MESSAGE_BYTES * 2);
    let mut socket = tokio::time::timeout(
        Duration::from_secs(10),
        accept_hdr_async_with_config(stream, validate_upgrade, Some(config)),
    )
    .await??;
    // Long hardware observations must not block WebSocket pings or runtime events.
    // Keep them socket-local and bounded. All writes stay on the ordered request path.
    let mut observations = futures_util::stream::FuturesUnordered::new();
    let mut client = ClientSession::default();
    let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let outgoing = tokio::select! {
            // Poll newly enqueued reads before accepting a following cancellation.
            biased;
            Some(reply) = observations.next(), if !observations.is_empty() => reply,
            _ = tokio::time::sleep_until(auth_deadline), if !client.authenticated => break,
            event = async {
                match &mut client.subscription {
                    Some((_, receiver)) => receiver.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                // A slow reader reconnects with a new snapshot; never silently drop events.
                let Ok(event) = event else { break; };
                json!({"jsonrpc": "2.0", "method": "runtime.event", "params": {
                    "subscriptionId": client.subscription.as_ref().unwrap().0, "instanceId": runtime.instance_id,
                    "sequence": event.sequence.to_string(), "type": event.kind, "data": event.data }})
            }
            message = socket.next() => {
                let Some(message) = message else { break; };
                let text = match message? {
                    Message::Text(text) => text,
                    Message::Binary(bytes) => {
                        let reply = client.binary(&bytes);
                        tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Text(reply.to_string().into()))).await??;
                        continue;
                    },
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => { socket.flush().await?; continue; },
                    _ => break,
                };
                let value: Value = match serde_json::from_str(&text) {
                    Ok(value) => value,
                    Err(_) => {
                        tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Text(failure(Value::Null, -32700, "PARSE_ERROR").to_string().into()))).await??;
                        continue;
                    }
                };
                // v1 only accepts requests; valid notifications receive no response or side effects.
                if value.is_object() && value.get("id").is_none() && value["jsonrpc"] == "2.0" && value["method"].is_string() { continue; }
                let request: Request = match serde_json::from_value(value) {
                    Ok(request) if request_valid(&request) => request,
                    _ => {
                        tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Text(failure(Value::Null, -32600, "INVALID_REQUEST").to_string().into()))).await??;
                        continue;
                    }
                };
                let started = std::time::Instant::now();
                // Reserve one extra slot for cancellation even with four blocked reads.
                let capacity=if request.method=="configuration.cancelRead" {5} else {4};
                if client.authenticated && observation(&request) && observations.len() < capacity {
                    observations.push(observe(runtime.clone(),request));
                    continue;
                }
                let outcome = if client.authenticated && observation(&request) {
                    Err(crate::error::Error("BUSY"))
                } else {
                    client.request(&runtime,&token,&request.method,request.params).await
                };
                response(started,request.method,request.id,outcome)
            }
        };
        // One writer per connection, always send client.subscription response before queued events.
        tokio::time::timeout(
            Duration::from_secs(5),
            socket.send(Message::Text(outgoing.to_string().into())),
        )
        .await??;
    }
    Ok(())
}

fn observation(request: &Request) -> bool {
    match request.method.as_str() {
        "voice.handoff" | "voice.initialize" => matches!(
            request.params["action"].as_str(),
            Some("prepare" | "verify")
        ),
        "configuration.cancelRead" => true,
        "voice.setup" => request.params["action"] == "prepare",
        "lever.get" | "oled.get" => request.params.get("readId").is_some(),
        "device.control" => matches!(
            request.params["control"]["action"].as_str(),
            Some("readLights" | "readRestore" | "readStandby" | "verifyRestore")
        ),
        _ => false,
    }
}
async fn observe(runtime: Arc<Runtime>, request: Request) -> Value {
    let started = std::time::Instant::now();
    let result = super::dispatch::dispatch(&runtime, &request.method, request.params).await;
    response(started, request.method, request.id, result)
}
fn response(
    started: std::time::Instant,
    method: String,
    id: String,
    outcome: crate::error::Result<Value>,
) -> Value {
    crate::debug::event("ipc.request", || {
        json!({
            "method":if method == "runtime.hello" || METHODS.contains(&method.as_str()) { method.as_str() } else { "unknown" },
            "durationMs":started.elapsed().as_secs_f64() * 1000.0,
            "error":outcome.as_ref().err().map(|error| error.0),
        })
    });
    match outcome {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => failure(
            json!(id),
            match error.0 {
                "INVALID_PARAMS" => -32602,
                "UNSUPPORTED_CAPABILITY" => -32601,
                _ => -32000,
            },
            error.0,
        ),
    }
}

#[cfg(test)]
mod cancellation;
