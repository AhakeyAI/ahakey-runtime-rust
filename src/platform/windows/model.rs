//! Multilingual Whisper Base Q5_1. Only explicit preparation can use the network.
use super::audio::RATE;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext};

pub(super) const FILE: &str = "ggml-base-q5_1.bin";
const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin";
const SIZE: usize = 59_707_625;
const SHA256: &str = "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898";
const STORAGE: &str = "storageError";
const DOWNLOAD: &str = "downloadFailed";
const INVALID: &str = "invalid";
const FAILED: &str = "VOICE_RECOGNITION_FAILED";
const SILENCE: &str = "VOICE_NO_SPEECH";

pub(super) struct Model(WhisperContext);

fn verified(bytes: &[u8]) -> bool {
    bytes.len() == SIZE && format!("{:x}", Sha256::digest(bytes)) == SHA256
}

async fn download() -> Result<Vec<u8>, &'static str> {
    let mut response = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|_| DOWNLOAD)?
        .get(URL)
        .send()
        .await
        .map_err(|_| DOWNLOAD)?
        .error_for_status()
        .map_err(|_| DOWNLOAD)?;
    let mut bytes = Vec::with_capacity(SIZE);
    while let Some(chunk) = response.chunk().await.map_err(|_| DOWNLOAD)? {
        if bytes.len() + chunk.len() > SIZE {
            return Err(INVALID);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn read(path: &std::path::Path) -> Result<Vec<u8>, &'static str> {
    let file = std::fs::File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            STORAGE
        }
    })?;
    let mut bytes = Vec::with_capacity(SIZE);
    file.take(SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| STORAGE)?;
    if verified(&bytes) {
        Ok(bytes)
    } else {
        Err(INVALID)
    }
}

impl Model {
    pub async fn prepare(path: PathBuf, allow_download: bool) -> Result<Self, &'static str> {
        let local = path.clone();
        let bytes = match tokio::task::spawn_blocking(move || read(&local))
            .await
            .map_err(|_| STORAGE)?
        {
            Ok(bytes) => bytes,
            Err("missing" | INVALID) if allow_download => {
                let bytes = download().await?;
                tokio::task::spawn_blocking(move || {
                    if !verified(&bytes) {
                        return Err(INVALID);
                    }
                    std::fs::create_dir_all(path.parent().ok_or(STORAGE)?).map_err(|_| STORAGE)?;
                    crate::storage::atomic_write(&path, &bytes).map_err(|_| STORAGE)?;
                    Ok(bytes)
                })
                .await
                .map_err(|_| STORAGE)??
            }
            Err(status) => return Err(status),
        };
        tokio::task::spawn_blocking(move || {
            // Debug builds of whisper.cpp can otherwise write individual tokens to stderr.
            whisper_rs::install_logging_hooks();
            WhisperContext::new_from_buffer_with_params(&bytes, Default::default())
                .map(Self)
                .map_err(|_| "loadFailed")
        })
        .await
        .map_err(|_| "loadFailed")?
    }

    pub fn transcribe(
        &self,
        mut samples: Vec<f32>,
        locale: &str,
        cancel: &AtomicBool,
    ) -> Result<String, &'static str> {
        // Reject short accidental taps and digital silence before padding a short utterance.
        if samples.len() < RATE / 5
            || !samples.as_chunks::<{ RATE / 50 }>().0.iter().any(|frame| {
                frame.iter().map(|v| v * v).sum::<f32>() > 0.001_f32.powi(2) * frame.len() as f32
            })
        {
            return Err(SILENCE);
        }
        if samples.len() < RATE {
            samples.resize(RATE, 0.0);
        }
        let language = match locale.split('-').next() {
            Some("zh") => "zh",
            Some("en") => "en",
            Some("ja") => "ja",
            _ => return Err("VOICE_OFFLINE_UNAVAILABLE"),
        };
        let mut state = self.0.create_state().map_err(|_| FAILED)?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some(language));
        params.set_n_threads(
            std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as i32,
        );
        params.set_translate(false);
        params.set_no_context(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        // whisper_full calls this only synchronously during full(), which borrows cancel.
        unsafe extern "C" fn aborted(data: *mut std::ffi::c_void) -> bool {
            unsafe { &*data.cast::<AtomicBool>() }.load(Ordering::Relaxed)
        }
        unsafe {
            params.set_abort_callback(Some(aborted));
            params.set_abort_callback_user_data(std::ptr::from_ref(cancel).cast_mut().cast());
        }
        state.full(params, &samples).map_err(|_| FAILED)?;
        let mut text = String::new();
        for segment in state.as_iter() {
            if segment.no_speech_probability() < 0.8 {
                text.push_str(&segment.to_str_lossy().map_err(|_| FAILED)?);
            }
        }
        let text = text.trim();
        if text.is_empty() {
            Err(SILENCE)
        } else {
            Ok(text.to_owned())
        }
    }
}
