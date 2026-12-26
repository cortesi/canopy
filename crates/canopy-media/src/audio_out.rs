//! Headless `cpal` stereo PCM audio output with a sample-accurate master clock
//! for A/V video synchronization.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use canopy_fileselect::PlaybackAudio;
use cpal::{
    FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _},
};

use crate::CancelToken;

/// Stereo interleaved ring capacity (~300 ms at 48 kHz = ~28,800 f32 samples).
const BUFFER_MILLIS: usize = 300;

/// Shared lock-free/bounded PCM state between the audio decoder thread and the
/// real-time `cpal` output callback.
struct SharedAudio {
    /// Interleaved stereo `f32` sample buffer.
    ring: Mutex<VecDeque<f32>>,
    /// Signals space available for the writer thread.
    space_cv: Condvar,
    /// Output sample rate in Hz.
    sample_rate: u32,
    /// Maximum interleaved f32 samples retained in `ring`.
    capacity_samples: usize,
    /// Presentation timestamp anchor in microseconds at `played_frames == 0`.
    base_pts_us: AtomicU64,
    /// Sample frames (stereo pairs) consumed by the output callback since the
    /// last start/seek.
    played_frames: AtomicU64,
    /// Whether playback is currently paused (callback emits silence and does
    /// not advance `played_frames`).
    paused: AtomicBool,
    /// Whether audio output is muted (callback emits silence while still
    /// advancing `played_frames` so video stays paced).
    muted: AtomicBool,
    /// Linear output volume scaled to `0..=1000`.
    volume_milli: AtomicU32,
    /// True once playback is permanently stopped.
    closed: AtomicBool,
}

/// Convert the host's volume to the fixed-point value used by the callback.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "volume is clamped to 0.0..=1.0"
)]
pub(crate) fn volume_milli(volume: f32) -> u32 {
    (volume.clamp(0.0, 1.0) * 1000.0).round() as u32
}

impl SharedAudio {
    fn new(sample_rate: u32, start_pts_secs: f64, audio: PlaybackAudio) -> Self {
        let capacity_frames = (sample_rate as usize * BUFFER_MILLIS) / 1000;
        let capacity_samples = (capacity_frames * 2).max(2048);
        Self {
            ring: Mutex::new(VecDeque::with_capacity(capacity_samples)),
            space_cv: Condvar::new(),
            sample_rate: sample_rate.max(8000),
            capacity_samples,
            base_pts_us: AtomicU64::new(secs_to_us(start_pts_secs)),
            played_frames: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            muted: AtomicBool::new(audio.muted),
            volume_milli: AtomicU32::new(volume_milli(audio.volume)),
            closed: AtomicBool::new(false),
        }
    }

    fn pts_secs(&self) -> f64 {
        let base_us = self.base_pts_us.load(Ordering::Acquire);
        let frames = self.played_frames.load(Ordering::Acquire);
        #[expect(
            clippy::cast_precision_loss,
            reason = "presentation timestamps fit comfortably in f64 microseconds"
        )]
        let elapsed_secs = frames as f64 / f64::from(self.sample_rate);
        #[expect(
            clippy::cast_precision_loss,
            reason = "base timestamp in microseconds fits comfortably in f64"
        )]
        let base_secs = base_us as f64 / 1_000_000.0;
        base_secs + elapsed_secs
    }

    fn push_samples(&self, pcm: &[f32], cancel: &CancelToken) -> bool {
        let mut offset = 0;
        while offset < pcm.len() {
            if self.closed.load(Ordering::Acquire) || cancel.is_cancelled() {
                return false;
            }
            let mut guard = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
            while guard.len() >= self.capacity_samples {
                if self.closed.load(Ordering::Acquire) || cancel.is_cancelled() {
                    return false;
                }
                let (next, _) = self
                    .space_cv
                    .wait_timeout(guard, Duration::from_millis(25))
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next;
            }
            let free = self.capacity_samples.saturating_sub(guard.len());
            let take = free.min(pcm.len() - offset);
            guard.extend(&pcm[offset..offset + take]);
            offset += take;
        }
        true
    }

    fn wake_writer(&self) {
        self.space_cv.notify_all();
    }

    fn reset_for_seek(&self, target_pts_secs: f64) {
        let mut guard = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        self.base_pts_us
            .store(secs_to_us(target_pts_secs), Ordering::Release);
        self.played_frames.store(0, Ordering::Release);
        self.space_cv.notify_all();
    }
}

fn secs_to_us(secs: f64) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped positive presentation timestamp in microseconds"
    )]
    {
        (secs * 1_000_000.0).round() as u64
    }
}

/// Cloneable producer & clock handle passed to the audio decoder thread.
#[derive(Clone)]
pub(crate) struct AudioWriter {
    shared: Arc<SharedAudio>,
}

impl AudioWriter {
    pub(crate) fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    pub(crate) fn push_f32_le(&self, bytes: &[u8], cancel: &CancelToken) -> bool {
        let mut samples = Vec::with_capacity(bytes.len() / 4);
        for chunk in bytes.as_chunks::<4>().0 {
            let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            samples.push(if val.is_finite() { val } else { 0.0 });
        }
        self.shared.push_samples(&samples, cancel)
    }

    pub(crate) fn wake(&self) {
        self.shared.wake_writer();
    }
}

/// Live `cpal` audio output stream with a sample-accurate master clock.
pub(crate) struct AudioOutput {
    _stream: Stream,
    shared: Arc<SharedAudio>,
}

impl AudioOutput {
    /// Open the default audio output device for stereo playback anchored at
    /// `start_pts_secs`.
    pub(crate) fn open(start_pts_secs: f64, audio: PlaybackAudio) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| "no default audio output device".to_owned())?;
        let supported = device
            .default_output_config()
            .map_err(|error| error.to_string())?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate;
        let channels = usize::from(config.channels.max(1));
        let shared = Arc::new(SharedAudio::new(sample_rate, start_pts_secs, audio));

        let stream = match sample_format {
            SampleFormat::F32 => {
                build_stream::<f32>(&device, &config, channels, Arc::clone(&shared))
            }
            SampleFormat::I16 => {
                build_stream::<i16>(&device, &config, channels, Arc::clone(&shared))
            }
            SampleFormat::I32 => {
                build_stream::<i32>(&device, &config, channels, Arc::clone(&shared))
            }
            SampleFormat::U16 => {
                build_stream::<u16>(&device, &config, channels, Arc::clone(&shared))
            }
            other => return Err(format!("unsupported audio output format {other:?}")),
        }
        .map_err(|error| error.to_string())?;

        stream.play().map_err(|error| error.to_string())?;
        Ok(Self {
            _stream: stream,
            shared,
        })
    }

    pub(crate) fn writer(&self) -> AudioWriter {
        AudioWriter {
            shared: Arc::clone(&self.shared),
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    pub(crate) fn pts_secs(&self) -> f64 {
        self.shared.pts_secs()
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Release);
    }

    pub(crate) fn set_volume(&self, milli: u32) {
        self.shared.volume_milli.store(milli, Ordering::Release);
    }

    pub(crate) fn reset_for_seek(&self, target_pts_secs: f64) {
        self.shared.reset_for_seek(target_pts_secs);
    }

    pub(crate) fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.space_cv.notify_all();
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.close();
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    channels: usize,
    shared: Arc<SharedAudio>,
) -> Result<Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<f32>,
{
    device.build_output_stream(
        config,
        move |output: &mut [T], _: &cpal::OutputCallbackInfo| {
            let frames = output.len() / channels;
            if shared.paused.load(Ordering::Acquire) || shared.closed.load(Ordering::Acquire) {
                for sample in output.iter_mut() {
                    *sample = T::EQUILIBRIUM;
                }
                return;
            }
            let muted = shared.muted.load(Ordering::Acquire);
            #[expect(clippy::cast_precision_loss, reason = "volume_milli is 0..=1000")]
            let gain = if muted {
                0.0
            } else {
                shared.volume_milli.load(Ordering::Acquire) as f32 / 1000.0
            };

            let mut guard = shared.ring.lock().unwrap_or_else(PoisonError::into_inner);
            let mut consumed_frames = 0u64;
            for frame_idx in 0..frames {
                let (left, right) = match (guard.pop_front(), guard.pop_front()) {
                    (Some(l), Some(r)) => {
                        consumed_frames += 1;
                        (l * gain, r * gain)
                    }
                    _ => (0.0, 0.0),
                };
                let base = frame_idx * channels;
                if channels == 1 {
                    output[base] = T::from_sample(f32::midpoint(left, right));
                } else {
                    output[base] = T::from_sample(left);
                    output[base + 1] = T::from_sample(right);
                    for extra in &mut output[base + 2..base + channels] {
                        *extra = T::EQUILIBRIUM;
                    }
                }
            }
            let notify = guard.len() < shared.capacity_samples;
            drop(guard);
            if consumed_frames > 0 {
                shared
                    .played_frames
                    .fetch_add(consumed_frames, Ordering::Release);
            }
            if notify {
                shared.space_cv.notify_one();
            }
        },
        |_error| {},
        None,
    )
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn audio_callback_starts_with_the_requested_gain_and_mute() {
        let audio = PlaybackAudio {
            muted: true,
            volume: 0.375,
        };
        let shared = SharedAudio::new(48_000, 0.0, audio);
        assert!(shared.muted.load(Ordering::Acquire));
        assert_eq!(shared.volume_milli.load(Ordering::Acquire), 375);
    }

    #[test]
    fn cancel_unblocks_writer_when_paused_and_ring_is_full() {
        let shared = Arc::new(SharedAudio::new(48_000, 0.0, PlaybackAudio::default()));
        shared.paused.store(true, Ordering::Release);
        let writer = AudioWriter {
            shared: Arc::clone(&shared),
        };
        let cancel = CancelToken::new();
        let wake_writer = writer.clone();
        cancel.on_cancel(move || wake_writer.wake());

        // Fill more than capacity so `push_samples` blocks waiting for space.
        let big = vec![0.0_f32; shared.capacity_samples + 4096];
        let writer_cancel = cancel.clone();
        let handle = thread::spawn(move || writer.shared.push_samples(&big, &writer_cancel));

        thread::sleep(Duration::from_millis(20));
        cancel.cancel();

        let pushed = handle.join().expect("writer thread exits cleanly");
        assert!(
            !pushed,
            "cancelled push while paused must abort without deadlocking"
        );
    }
}
