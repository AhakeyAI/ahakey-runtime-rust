//! Firmware identity is diagnostic data; typed queries establish protocol support.
use super::{
    commands::{frame, valid_frame},
    transport::CommandTransport,
};
use crate::error::{Error, Result};

pub(super) async fn observe(io: &mut impl CommandTransport) -> Result<()> {
    let response = io.query(&frame(0x9f, &[])).await?;
    if !valid_frame(&response) || response.len() < 6 || response[2..4] != [0x9f, 0] {
        return Err(Error("DEVICE_INVALID_RESPONSE"));
    }
    crate::debug::event(
        "ble.catalog",
        || serde_json::json!({"catalog": String::from_utf8_lossy(&response[4..response.len() - 2])}),
    );
    Ok(())
}
