//! Translate the same commands/events as the macOS voice helper. Session ownership,
//! press timing, result retention and optional AhaType processing stay in Controller.
use super::{
    audio::{self, Capture},
    model::{self, Model},
    paste::Target,
};
use crate::runtime::Runtime;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, mpsc},
    task::JoinSet,
    time::{Instant, sleep_until},
};

struct Recording {
    id: String,
    locale: String,
    source: Capture,
    deadline: Instant,
}

async fn report(runtime: &Arc<Runtime>, microphone: &str, speech: &str) {
    runtime
        .voice_event(json!({"type":"permissions","microphone":microphone,
        "speech":speech,"accessibility":false,"supportsProcessedText":true,
        "useConfiguredTrigger":true}))
        .await;
}

async fn error(runtime: &Arc<Runtime>, id: &str, code: &str) {
    runtime
        .voice_event(json!({"type":"error","sessionId":id,"code":code}))
        .await;
}

async fn transcribe(
    model: Arc<Mutex<Model>>,
    id: String,
    locale: String,
    samples: Vec<f32>,
    cancel: Arc<AtomicBool>,
) -> Value {
    let model = model.lock_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        if cancel.load(Ordering::Relaxed) {
            return Err("VOICE_CANCELLED");
        }
        model.transcribe(samples, &locale, &cancel)
    })
    .await
    .unwrap_or(Err("VOICE_RECOGNITION_FAILED"));
    match result {
        Ok(text) => json!({"type":"final","sessionId":id,"text":text}),
        Err(code) => json!({"type":"error","sessionId":id,"code":code}),
    }
}

// Abort a running inference on cancellation or shutdown, including when the async task is dropped.
#[derive(Default)]
struct Jobs {
    tasks: JoinSet<Value>,
    flags: std::collections::HashMap<String, Arc<AtomicBool>>,
}
impl Drop for Jobs {
    fn drop(&mut self) {
        for flag in self.flags.values() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl Jobs {
    async fn finish(
        &mut self,
        runtime: &Arc<Runtime>,
        model: &Arc<Mutex<Model>>,
        recording: Recording,
    ) {
        let Recording {
            id, locale, source, ..
        } = recording;
        match source.finish() {
            Ok(samples) => {
                let flag = Arc::new(AtomicBool::new(false));
                self.flags.insert(id.clone(), flag.clone());
                self.tasks
                    .spawn(transcribe(model.clone(), id, locale, samples, flag));
            }
            Err(code) => error(runtime, &id, code).await,
        }
    }
}

async fn output(runtime: &Arc<Runtime>, command: &Value, id: &str, target: &mut Option<Target>) {
    let result = match command["command"].as_str() {
        Some("copyText") => {
            let copied = command["text"]
                .as_str()
                .is_some_and(|text| clipboard_win::set_clipboard_string(text).is_ok());
            runtime
                .voice_event(
                    json!({"type":"copyReceipt","requestId":command["requestId"],"copied":copied}),
                )
                .await;
            return;
        }
        Some("copy") => {
            let view = runtime.voice().await;
            if view.session_id.as_deref() != Some(id) || view.requires_review {
                return;
            }
            if clipboard_win::set_clipboard_string(&view.text).is_ok() {
                "copied"
            } else {
                "copyFailed"
            }
        }
        Some("insert" | "resolve") => {
            if command["command"] == "resolve" && command["autoInsert"] != true {
                return;
            }
            if let Some(destination) = target.take_if(|t| t.matches(id))
                && destination.send()
            {
                return;
            }
            "targetChanged"
        }
        _ => return,
    };
    runtime
        .voice_event(json!({"type":"output","sessionId":id,"result":result}))
        .await;
}

async fn prepare(download: bool) -> Result<Model, &'static str> {
    // The local Windows preview includes a model next to Runtime. Treat the install
    // directory as read-only, retaining the separate per-user cache for slim builds.
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin) = exe.parent()
        && let Ok(model) = Model::prepare(bin.join("models").join(model::FILE), false).await
    {
        return Ok(model);
    }
    let path = super::runtime_directory()
        .ok_or("storageError")?
        .join("models")
        .join(model::FILE);
    Model::prepare(path, download).await
}

pub(super) async fn run(runtime: Arc<Runtime>) {
    let (sender, mut commands) = mpsc::channel(32);
    runtime.attach_voice(sender).await;
    let mut model = None;
    let mut loading = JoinSet::new();
    let mut jobs = Jobs::default();
    let mut recording: Option<Recording> = None;
    let mut target: Option<Target> = None;
    report(&runtime, audio::microphone(), "loading").await;
    loading.spawn(prepare(false));
    loop {
        let command = tokio::select! {
            Some(result) = loading.join_next(), if !loading.is_empty() => {
                let status = match result.unwrap_or(Err("loadFailed")) {
                    Ok(loaded) => {
                        model = Some(Arc::new(Mutex::new(loaded)));
                        "granted"
                    }
                    Err(status) => status,
                };
                report(&runtime, audio::microphone(), status).await;
                continue;
            }
            Some(result) = jobs.tasks.join_next(), if !jobs.tasks.is_empty() => {
                if let Ok(event) = result {
                    if let Some(id) = event["sessionId"].as_str() {
                        jobs.flags.remove(id);
                        if event["type"] == "error" {target.take_if(|t| t.matches(id));}
                    }
                    runtime.voice_event(event).await;
                }
                continue;
            }
            failed = async {
                let current = recording.as_mut().unwrap();
                tokio::select! {
                    _ = &mut current.source.failed => true,
                    _ = sleep_until(current.deadline) => false,
                }
            }, if recording.is_some() => {
                let current = recording.take().unwrap();
                if failed {
                    target = None;
                    error(&runtime, &current.id, "VOICE_RECORDING_FAILED").await;
                } else if let Some(model) = &model {
                    runtime.voice_event(json!({"type":"finalizing","sessionId":current.id})).await;
                    jobs.finish(&runtime, model, current).await;
                }
                continue;
            }
            Some(cmd) = commands.recv() => cmd,
            else => break,
        };
        let id = command["sessionId"].as_str().unwrap_or_default();
        let owns_capture = recording.as_ref().is_some_and(|r| r.id == id);
        match command["command"].as_str() {
            Some("permissions" | "refresh") if loading.is_empty() && recording.is_none() => {
                if model.is_some() {
                    report(&runtime, audio::microphone(), "granted").await;
                } else {
                    let download = command["command"] == "permissions";
                    report(
                        &runtime,
                        audio::microphone(),
                        if download { "downloading" } else { "loading" },
                    )
                    .await;
                    loading.spawn(prepare(download));
                }
            }
            Some("start") => {
                target = None;
                if model.is_none() {
                    error(&runtime, id, "VOICE_OFFLINE_UNAVAILABLE").await;
                } else if recording.is_some() || jobs.tasks.len() >= 2 {
                    error(&runtime, id, "VOICE_BUSY").await;
                } else {
                    // Manual trial recordings have no gesture and never acquire a paste target.
                    let view = runtime.voice().await;
                    if view.session_id.as_deref() != Some(id) {
                        continue;
                    }
                    if !command["gesture"].is_null() && view.preferences.auto_insert {
                        target = Target::begin(&runtime, id);
                    }
                    match Capture::start() {
                        Ok(source) => {
                            recording = Some(Recording {
                                id: id.into(),
                                locale: command["locale"].as_str().unwrap_or("zh-CN").into(),
                                source,
                                deadline: Instant::now() + Duration::from_secs(audio::MAX_SECONDS),
                            });
                            runtime
                                .voice_event(json!({"type":"started","sessionId":id}))
                                .await;
                        }
                        Err(code) => {
                            target = None;
                            error(&runtime, id, code).await;
                            if code == "VOICE_MICROPHONE_DENIED" {
                                report(&runtime, "denied", "granted").await;
                            }
                        }
                    }
                }
            }
            Some("stop") if owns_capture => {
                if let Some(model) = &model {
                    jobs.finish(&runtime, model, recording.take().unwrap())
                        .await;
                }
            }
            Some("cancel") => {
                target.take_if(|t| t.matches(id));
                if owns_capture {
                    recording = None;
                }
                if let Some(flag) = jobs.flags.get(id) {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            _ => output(&runtime, &command, id, &mut target).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        input::{InputDevice, InputMessage, InputState, KeyEvent},
        voice::{Preferences, Trigger},
    };

    #[tokio::test]
    async fn preparation_without_consent_only_checks_local_files() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(model::FILE);
        assert!(matches!(
            Model::prepare(path.clone(), false).await,
            Err("missing")
        ));
        std::fs::write(&path, b"corrupt").unwrap();
        assert!(matches!(Model::prepare(path, false).await, Err("invalid")));
    }

    #[tokio::test]
    #[ignore = "requires AHAKEY_TEST_VOICE_DIR with the verified model and zh.f32"]
    async fn held_f18_transcribes_local_pcm_through_runtime() {
        let dir = std::path::PathBuf::from(std::env::var_os("AHAKEY_TEST_VOICE_DIR").unwrap());
        let model = Model::prepare(dir.join(model::FILE), false).await.unwrap();
        assert_eq!(
            model.transcribe(vec![0.; audio::RATE], "zh-CN", &AtomicBool::new(false)),
            Err("VOICE_NO_SPEECH")
        );
        let samples = std::fs::read(dir.join("zh.f32"))
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        let folder = tempfile::tempdir().unwrap();
        let runtime = Runtime::open(folder.path().join("state.json"))
            .await
            .unwrap();
        let (sender, mut commands) = mpsc::channel(32);
        runtime.attach_voice(sender).await;
        report(&runtime, "granted", "granted").await;
        runtime
            .input_message(InputMessage::State(InputState {
                status: "listening".into(),
                permission: "granted".into(),
                devices: vec![InputDevice {
                    input_device_id: "win-test".into(),
                    name: "AhaKey".into(),
                    ..Default::default()
                }],
            }))
            .await;
        runtime
            .configure_voice(Preferences {
                enabled: true,
                input_device_id: Some("win-test".into()),
                trigger: Trigger::Hold,
                on_device_only: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let f18 = |pressed| {
            InputMessage::Key(KeyEvent {
                input_device_id: "win-test".into(),
                name: "AhaKey".into(),
                usage: 109,
                pressed,
                timestamp_ms: if pressed { "1000" } else { "7000" }.into(),
                held_ms: None,
            })
        };
        runtime.input_message(f18(true)).await;
        let start = commands.try_recv().unwrap();
        assert_eq!(start["command"], "start");
        assert_eq!(runtime.voice().await.status, "recording");
        runtime.input_message(f18(false)).await;
        let stop = commands.try_recv().unwrap();
        assert_eq!(stop["command"], "stop");
        assert_eq!(stop["sessionId"], start["sessionId"]);
        assert_eq!(runtime.voice().await.status, "finalizing");
        let event = transcribe(
            Arc::new(Mutex::new(model)),
            stop["sessionId"].as_str().unwrap().into(),
            start["locale"].as_str().unwrap().into(),
            samples,
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        runtime.voice_event(event).await;
        let view = runtime.voice().await;
        assert_eq!(view.status, "completed", "{:?}", view.error);
        assert!(
            view.text.contains("今天") && view.text.contains("中文"),
            "{}",
            view.text
        );
        assert_eq!(view.deferred_transcripts.len(), 1);
    }
}
