//! Runtime ownership, startup, registration and shutdown.
mod configuration;
mod configuration_transaction;
mod connection;
mod controls;
mod device;
mod hooks;
mod lever;
mod observation;
mod oled;
mod oled_edit;
mod operations;
pub(crate) mod pairing;
mod readback;
mod recovery;
mod scan;
pub use scan::DeviceScan;
mod cloud;
mod state;
mod voice;
mod voice_handoff;
mod voice_initialization;
mod voice_setup;
mod worker;
use crate::{
    ahakey::device::AhaKey,
    configuration::Configuration,
    error::{Error, Result},
    storage::Storage,
    wire::{ConfigurationDocument, Device},
};
use serde_json::json;
pub use state::Event;
use state::{Entry, Job, State};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{Mutex, broadcast, mpsc};
use uuid::Uuid;

pub struct Runtime {
    pub instance_id: String,
    state: Arc<Mutex<State>>,
    storage: Storage,
    pub(crate) pairing: pairing::Directory,
    workers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub resources: crate::oled::Resources,
    voice_preferences_path: std::path::PathBuf,
    pub(crate) fn_journal_path: std::path::PathBuf,
    scan_wakeup: tokio::sync::Notify,
    pub(crate) cloud: Arc<crate::cloud::Service>,
}
impl Runtime {
    pub async fn open(path: std::path::PathBuf) -> Result<Arc<Self>> {
        let cloud = crate::cloud::Service::open(path.with_extension("ahatype.json"))?;
        Self::open_with_cloud(path, cloud).await
    }
    pub async fn open_with_cloud(
        path: std::path::PathBuf,
        cloud: Arc<crate::cloud::Service>,
    ) -> Result<Arc<Self>> {
        let ahatype = cloud.view().await;
        let pairing = pairing::Directory::open(path.with_extension("pairing.json"));
        let resources = crate::oled::Resources::new(path.with_extension("resources"))?;
        let fn_journal_path = path.with_extension("fn-mapping.json");
        let voice_preferences_path = path.with_extension("voice.json");
        let mut voice_preferences: crate::voice::Preferences =
            match std::fs::read(&voice_preferences_path) {
                Ok(bytes) => serde_json::from_slice(&bytes)
                    .map_err(|_| Error("INVALID_VOICE_PREFERENCES"))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Default::default(),
                Err(_) => return Err(Error("STORAGE_ERROR")),
            };
        voice_preferences.validate()?;
        voice_preferences.enabled = false;
        voice_preferences.input_device_id = None;
        let recovery_path = path.with_extension("recovery.json");
        let recovery = recovery::Recovery::load(&recovery_path)?;
        let (storage, journal) = Storage::open(path).await?;
        let (events, _) = broadcast::channel(256);
        let mut voice = crate::voice::Controller::new(voice_preferences);
        voice.view.routes = journal.voice_routes.clone();
        voice.cloud_enabled = ahatype.enabled;
        let runtime = Arc::new(Self {
            instance_id: Uuid::new_v4().to_string(),
            storage,
            state: Arc::new(Mutex::new(State {
                recovery,
                recovery_path,
                resume_voice: true,
                resume_hooks: true,
                input: crate::input::InputState::default(),
                fn_commands: tokio::sync::watch::channel(crate::voice::function::Command::new(
                    None,
                ))
                .0,
                voice,
                ahatype,
                hooks: crate::hooks::Controller::default(),
                devices: BTreeMap::new(),
                journal,
                sequence: 0,
                events,
                storage_healthy: true,
                stopping: false,
                device_scan: DeviceScan::default(),
            })),
            pairing,
            workers: Mutex::new(vec![]),
            resources,
            voice_preferences_path,
            fn_journal_path,
            scan_wakeup: tokio::sync::Notify::new(),
            cloud,
        });
        runtime.watch_cloud().await;
        Ok(runtime)
    }
    pub async fn register(
        self: &Arc<Self>,
        device: AhaKey,
        initialize: Option<Configuration>,
        simulated: bool,
    ) -> Result<()> {
        let id = device.device_id.clone();
        let (sender, receiver) = mpsc::channel(1);
        let mut state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if state.devices.contains_key(&id) {
            return Err(Error("DEVICE_ALREADY_REGISTERED"));
        }
        let projection = Device::disconnected(id.clone(), device.name);
        state.devices.insert(
            id.clone(),
            Entry {
                device: projection.clone(),
                document: ConfigurationDocument {
                    device_id: id.clone(),
                    base_token: Uuid::new_v4().to_string(),
                    configuration: None,
                    readback: None,
                    read: None,
                },
                sender,
                busy: false,
                active_read: None,
                desired_connected: true,
                pending_ide: None,
                lighting_supported: false,
                readback_supported: false,
                upload_pause: None,
            },
        );
        state.emit("device.changed", json!(projection));
        let runtime = self.clone();
        let handle = tokio::spawn(async move {
            runtime
                .worker(id, device.hardware, receiver, initialize, simulated)
                .await;
        });
        self.workers.lock().await.push(handle);
        Ok(())
    }
    pub async fn shutdown(&self) {
        let senders = {
            let mut state = self.state.lock().await;
            state.stopping = true;
            state
                .fn_commands
                .send_replace(crate::voice::function::Command::shutdown());
            self.scan_wakeup.notify_one();
            let _ = state.voice.cancel();
            state.hooks.deactivate();
            for entry in state.devices.values() {
                if let Some(read) = &entry.active_read {
                    read.cancel();
                }
                if let Some((_, pause)) = &entry.upload_pause {
                    pause.send_replace(true);
                }
            }
            state
                .devices
                .values()
                .map(|e| e.sender.clone())
                .collect::<Vec<_>>()
        };
        self.cloud.shutdown();
        for sender in senders {
            let _ = sender.send(Job::Shutdown).await;
        }
        for worker in self.workers.lock().await.drain(..) {
            let _ = worker.await;
        }
        // Let the native helper restore its mapping before lifecycle code aborts
        // helper tasks. A crash/failed restore retains the native ownership journal.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                {
                    let state = self.state.lock().await;
                    let command = state.fn_commands.borrow();
                    if state.fn_commands.receiver_count() == 0
                        || (state.voice.view.fn_mapping.request_id == command.request_id
                            && state.voice.view.fn_mapping.status != "pending")
                    {
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
    }
}
