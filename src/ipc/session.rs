//! One socket reader/writer, timeouts, decoding and ordered event delivery.
use super::{
    MAX_MESSAGE_BYTES,
    client::ClientSession,
    method::Method,
    protocol::{Request, failure, parse_request},
    server::validate_upgrade,
};
use crate::runtime::Runtime;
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
                match message? {
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {
                        socket.flush().await?;
                        continue;
                    }
                    Message::Binary(bytes) => client.binary(&bytes),
                    Message::Text(text) => match parse_request(&text) {
                        Err(error) => error,
                        Ok(None) => continue,
                        Ok(Some(request)) => {
                            let started = std::time::Instant::now();
                            let outcome = if client.authenticated
                                && let Some(limit) = request.method.observation_limit(&request.params)
                            {
                                if observations.len() < limit {
                                    observations.push(observe(runtime.clone(), request));
                                    continue;
                                }
                                Err(crate::error::Error("BUSY"))
                            } else {
                                client.request(&runtime, &token, request.method, request.params).await
                            };
                            response(started, request.method, request.id, outcome)
                        }
                    },
                    _ => break,
                }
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

async fn observe(runtime: Arc<Runtime>, request: Request) -> Value {
    let started = std::time::Instant::now();
    let result = super::dispatch::dispatch(&runtime, request.method, request.params).await;
    response(started, request.method, request.id, result)
}

fn response(
    started: std::time::Instant,
    method: Method,
    id: String,
    outcome: crate::error::Result<Value>,
) -> Value {
    crate::debug::event("ipc.request", || {
        json!({
            "method":method.name(),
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
