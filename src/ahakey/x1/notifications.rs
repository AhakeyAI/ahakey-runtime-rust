use super::state::X1State;
use crate::ahakey::state::HardwareState;
use crate::{
    ahakey::x1::commands::valid_frame,
    error::{Error, Result},
};
use btleplug::api::{ValueNotification, bleuuid::uuid_from_u16};
use futures_util::{FutureExt, Stream, StreamExt};
use std::{future::Future, pin::Pin};

mod framing;
mod response;

/// One consumer routes both command replies and unsolicited X1 state updates.
/// The most recent state survives notifications interleaved with command ACKs.
pub(super) struct Notifications {
    pub frames: Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
    pub disconnects: Pin<Box<dyn Stream<Item = ()> + Send>>,
    decoder: framing::Frames,
    state: Option<HardwareState>,
    changed: bool,
    device_id: Option<String>,
    connection_id: uuid::Uuid,
    synchronized: bool,
    closed: bool,
}

impl Notifications {
    pub fn new(
        frames: Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
        disconnects: Pin<Box<dyn Stream<Item = ()> + Send>>,
    ) -> Self {
        Self {
            frames,
            disconnects,
            decoder: framing::Frames::default(),
            state: None,
            changed: false,
            device_id: None,
            connection_id: uuid::Uuid::new_v4(),
            synchronized: true,
            closed: false,
        }
    }

    pub fn connection_id(&self) -> String {
        self.connection_id.to_string()
    }

    pub fn with_device(mut self, device_id: String) -> Self {
        self.device_id = Some(device_id);
        self
    }

    async fn next_frame(&mut self) -> Result<Vec<u8>> {
        loop {
            // A disconnect takes precedence even over already-decoded replies.
            if self.closed || self.disconnects.next().now_or_never().is_some() {
                return Err(self.link_lost());
            }
            if let Some(frame) = self.decoder.next() {
                crate::debug::event("ble.frame", || {
                    serde_json::json!({
                        "deviceId":self.device_id, "connectionId":self.connection_id,
                        "frame":crate::debug::bytes(&frame),
                    })
                });
                return Ok(frame);
            }
            let notification = tokio::select! {
                biased;
                _ = self.disconnects.next() => {
                    return Err(self.link_lost());
                },
                frame = self.frames.next() => match frame {
                    Some(frame) => frame,
                    None => {
                        return Err(self.link_lost());
                    }
                },
            };
            crate::debug::event("ble.rx", || {
                serde_json::json!({
                    "deviceId":self.device_id, "connectionId":self.connection_id,
                    "service":notification.service_uuid.to_string(),
                    "characteristic":notification.uuid.to_string(),
                    "validFrame":valid_frame(&notification.value),
                    "frame":crate::debug::bytes(&notification.value),
                })
            });
            if notification.service_uuid == uuid_from_u16(0x7340)
                && notification.uuid == uuid_from_u16(0x7344)
                && let Err(error) = self.decoder.push(&notification.value)
            {
                self.decoder = framing::Frames::default();
                return Err(error);
            }
        }
    }

    fn link_lost(&mut self) -> Error {
        self.closed = true;
        self.synchronized = false;
        self.decoder = framing::Frames::default();
        self.state = None;
        self.changed = false;
        crate::debug::event("ble.linkLost", || {
            serde_json::json!({
                "deviceId":self.device_id, "connectionId":self.connection_id,
            })
        });
        Error("DEVICE_DISCONNECTED")
    }

    /// Called before the GATT write, while this worker exclusively owns the link.
    /// Keep unsolicited state, but discard replies that arrived without a request.
    async fn drain(&mut self) -> Result<()> {
        loop {
            let data = match self.next_frame().now_or_never() {
                Some(result) => result?,
                None if self.decoder.is_assembling() => self.next_frame().await?,
                None => return Ok(()),
            };
            self.observe(&data);
        }
    }

    pub async fn exchange(
        &mut self,
        request: &[u8],
        send: impl Future<Output = Result<()>>,
    ) -> Result<Vec<u8>> {
        if !self.synchronized || self.closed {
            return Err(Error("DEVICE_DISCONNECTED"));
        }
        if !valid_frame(request) {
            return Err(Error("INVALID_PARAMS"));
        }
        self.drain().await?;
        // This flag deliberately remains false if the future is cancelled during
        // the write or response wait. The next owner must open a fresh connection.
        self.synchronized = false;
        self.decoder.expect(request);
        send.await?;
        let result = self.response(request).await;
        self.synchronized = result.is_ok();
        result
    }

    fn observe(&mut self, data: &[u8]) {
        if let Some(state) = X1State::from_bytes(data) {
            self.changed |= self.state.as_ref() != Some(&state.0);
            self.state = Some(state.0);
        } else if data.len() == 9
            && data[2] == 0x9b
            && data[3] == 0
            && data[4] < 4
            && data[5] <= 2
            && let Some(state) = &mut self.state
        {
            // Sequence is one byte and wraps. BLE delivers notifications in order;
            // never compare it as an unbounded monotonically increasing counter.
            self.changed |= state.work_mode != data[4];
            state.work_mode = data[4];
        }
    }

    pub async fn response(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        if !valid_frame(request) {
            return Err(Error("INVALID_PARAMS"));
        }
        let opcode = request[2];
        self.decoder.expect(request);
        loop {
            let data = self.next_frame().await?;
            self.observe(&data);
            if !response::matches(request, &data) {
                crate::debug::event("ble.interleaved", || {
                    serde_json::json!({
                        "deviceId":self.device_id, "connectionId":self.connection_id,
                        "awaitingOpcode":opcode, "receivedOpcode":data[2],
                        "reason":"requestMismatch",
                    })
                });
                continue;
            }
            return if opcode == 0
                || data[3] == 0
                || (opcode == 0x87 && data.len() == 6 && matches!(data[3], 2 | 3))
                || (opcode == 0x9e && data[3] == 1 && matches!(request[4], 0x00 | 0x30 | 0x31))
            {
                Ok(data)
            } else {
                Err(Error("DEVICE_REJECTED"))
            };
        }
    }

    /// Cancellation-safe: no await between consuming a frame and recording its state.
    pub async fn next_state(&mut self) -> Result<HardwareState> {
        if !self.synchronized || self.closed {
            return Err(Error("DEVICE_DISCONNECTED"));
        }
        if self.disconnects.next().now_or_never().is_some() {
            return Err(self.link_lost());
        }
        loop {
            if self.changed {
                self.changed = false;
                if let Some(state) = &self.state {
                    return Ok(state.clone());
                }
            }
            let data = self.next_frame().await?;
            self.observe(&data);
        }
    }
}

#[cfg(test)]
mod tests;
