//! WASAPI via CPAL. The callback only downmixes and resamples into a bounded buffer.
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

pub(super) const RATE: usize = 16_000;
pub(super) const MAX_SECONDS: u64 = 120;
const LIMIT: usize = RATE * MAX_SECONDS as usize;
const UNAVAILABLE: &str = "VOICE_MICROPHONE_UNAVAILABLE";
const FAILED: &str = "VOICE_RECORDING_FAILED";

fn default_input() -> Result<(Device, SupportedStreamConfig), &'static str> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or(UNAVAILABLE)?;
    let config = device.default_input_config().map_err(|_| UNAVAILABLE)?;
    if config.channels() == 0 || !(8_000..=384_000).contains(&config.sample_rate()) {
        return Err(UNAVAILABLE);
    }
    Ok((device, config))
}

pub(super) fn microphone() -> &'static str {
    if default_input().is_ok() {
        "granted"
    } else {
        "unavailable"
    }
}

// Integrate each source frame over the 16 kHz output intervals it overlaps.
// Fractional frame weights carry across callbacks (including 44.1 kHz inputs).
struct Pcm {
    rate: u32,
    remaining: u32,
    sum: f32,
    mono: Vec<f32>,
}
impl Pcm {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            remaining: rate,
            sum: 0.,
            mono: Vec::with_capacity(LIMIT),
        }
    }
    fn push<T: SizedSample>(&mut self, data: &[T], channels: usize)
    where
        f32: FromSample<T>,
    {
        for frame in data.chunks_exact(channels) {
            let sample = frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
            let sample = if sample.is_finite() {
                sample.clamp(-1., 1.)
            } else {
                0.
            };
            let mut span = RATE as u32;
            while span > 0 {
                if self.mono.len() == LIMIT {
                    return;
                }
                let weight = span.min(self.remaining);
                self.sum += sample * weight as f32;
                span -= weight;
                self.remaining -= weight;
                if self.remaining == 0 {
                    self.mono.push(self.sum / self.rate as f32);
                    self.remaining = self.rate;
                    self.sum = 0.;
                }
            }
        }
    }
}

pub(super) struct Capture {
    stream: Stream,
    pcm: Arc<Mutex<Pcm>>,
    pub failed: oneshot::Receiver<()>,
}
impl Capture {
    pub fn start() -> Result<Self, &'static str> {
        let (device, config) = default_input()?;
        match config.sample_format() {
            SampleFormat::F32 => Self::open::<f32>(device, config),
            SampleFormat::U8 => Self::open::<u8>(device, config),
            SampleFormat::I16 => Self::open::<i16>(device, config),
            SampleFormat::I24 => Self::open::<cpal::I24>(device, config),
            SampleFormat::I32 => Self::open::<i32>(device, config),
            SampleFormat::I64 => Self::open::<i64>(device, config),
            SampleFormat::F64 => Self::open::<f64>(device, config),
            _ => Err(UNAVAILABLE),
        }
    }
    fn open<T: SizedSample>(
        device: Device,
        config: SupportedStreamConfig,
    ) -> Result<Self, &'static str>
    where
        f32: FromSample<T>,
    {
        let pcm = Arc::new(Mutex::new(Pcm::new(config.sample_rate())));
        let writer = pcm.clone();
        let channels = usize::from(config.channels());
        let (sender, failed) = oneshot::channel();
        let mut sender = Some(sender);
        let stream = device
            .build_input_stream(
                config.into(),
                move |frames: &[T], _| {
                    if let Ok(mut buffer) = writer.lock() {
                        buffer.push(frames, channels);
                    }
                },
                move |error| {
                    if !matches!(
                        error.kind(),
                        cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied
                    ) && let Some(sender) = sender.take()
                    {
                        let _ = sender.send(());
                    }
                },
                Some(std::time::Duration::from_secs(3)),
            )
            .map_err(|e| {
                if e.kind() == cpal::ErrorKind::PermissionDenied {
                    "VOICE_MICROPHONE_DENIED"
                } else {
                    FAILED
                }
            })?;
        stream.play().map_err(|_| FAILED)?;
        Ok(Self {
            stream,
            pcm,
            failed,
        })
    }
    pub fn finish(self) -> Result<Vec<f32>, &'static str> {
        drop(self.stream);
        let mut pcm = self.pcm.lock().map_err(|_| FAILED)?;
        Ok(std::mem::take(&mut pcm.mono))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downmix_and_resample_without_drift_across_callbacks() {
        for rate in [8000, 16000, 44100, 48000, 96000] {
            let mut pcm = Pcm::new(rate);
            let samples = [0i16, 16384].repeat(rate as usize);
            for chunk in samples.chunks(254) {
                pcm.push(chunk, 2);
            }
            assert_eq!(pcm.mono.len(), RATE);
            assert!(pcm.mono.iter().all(|v| (*v - 0.25).abs() < 0.00001));
        }
    }
}
