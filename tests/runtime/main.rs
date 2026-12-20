use ahakey_runtime_rust::{
    ahakey::{device::AhaKey, hardware::Hardware, mock::MockX1, state::HardwareState},
    configuration::Configuration,
    error::{Error, Result},
    runtime::Runtime,
};
use async_trait::async_trait;
use futures_util::SinkExt;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

mod support;
use support::*;

mod configuration;
mod configuration_transaction;
mod controls;
mod debug_mode;
mod device_information;
mod device_state;
mod discovery;
mod events;
mod hooks;
mod input;
mod keymap;
mod lever_edit;
mod oled;
mod oled_edit;
mod patch;
mod protocol;
mod runtime_readback;
mod storage;
mod voice;
mod voice_gestures;
mod voice_transcripts;
#[path = "ipc.rs"]
mod websocket;
