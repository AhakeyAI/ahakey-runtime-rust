//! X1 adapter: BLE session, protocol encoding, notifications and firmware resources.
mod adapter;
mod catalog;
pub mod commands;
mod connection;
mod controls;
mod handoff;
mod k1;
mod lever;
mod notifications;
pub mod oled;
mod readback;
mod restore;
pub mod state;
mod transport;
use btleplug::{
    api::Characteristic,
    platform::{Adapter, Peripheral},
};
use notifications::Notifications;
pub(crate) fn is_keyboard_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("ahakey") || lower.starts_with("vibe code")
}

/// X1 alone owns its GATT session and the notification stream used to confirm commands.
pub struct ModelX1 {
    // Peripheral uses a weak adapter reference on macOS. Keep its owner alive.
    _adapter: Adapter,
    peripheral: Peripheral,
    command_char: Option<Characteristic>,
    read_cancel: Option<tokio::sync::watch::Receiver<bool>>,
    notifications: Option<Notifications>,
    skip_readback_once: bool,
    k1_routes: Option<bool>,
    skip_k1_probe_once: bool,
    defer_k1_read: bool,
    information: Option<super::information::DeviceInformation>,
    multi_presentation: bool,
    k1_pending: Option<k1::Pending>,
}
impl ModelX1 {
    pub fn new(peripheral: Peripheral, adapter: Adapter) -> Self {
        Self {
            _adapter: adapter,
            peripheral,
            command_char: None,
            read_cancel: None,
            notifications: None,
            skip_readback_once: false,
            k1_routes: None,
            skip_k1_probe_once: false,
            defer_k1_read: false,
            information: None,
            multi_presentation: false,
            k1_pending: None,
        }
    }
}
