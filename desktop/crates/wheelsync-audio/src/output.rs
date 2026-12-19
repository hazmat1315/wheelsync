//! Audio sinks. The engine itself is device-agnostic: anything that calls
//! [`Engine::render`] periodically is an output.
//!
//! * [`MemorySink`] + [`render_offline`]: deterministic, used by tests.
//! * [`NullOutput`]: real-time paced render thread without a device (headless servers,
//!   CI, machines without audio hardware).
//! * [`CpalOutput`] (feature `cpal`): the real low-latency device output.

use crate::engine::{Engine, MAX_BLOCK};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Destination for rendered interleaved stereo audio.
pub trait AudioSink {
    fn write(&mut self, interleaved: &[f32]);
}

/// Collects everything in memory.
#[derive(Default, Debug)]
pub struct MemorySink {
    pub samples: Vec<f32>,
}

impl AudioSink for MemorySink {
    fn write(&mut self, interleaved: &[f32]) {
        self.samples.extend_from_slice(interleaved);
    }
}

/// Render `frames` frames as fast as possible into `sink`.
pub fn render_offline(engine: &mut Engine, frames: usize, sink: &mut dyn AudioSink) {
    let mut buf = vec![0.0f32; MAX_BLOCK * 2];
    let mut left = frames;
    while left > 0 {
        let n = left.min(MAX_BLOCK);
        engine.render(&mut buf[..n * 2]);
        sink.write(&buf[..n * 2]);
        left -= n;
    }
}

/// Renders in real time on a background thread and discards the audio.
pub struct NullOutput {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NullOutput {
    pub fn start(mut engine: Engine, block_frames: usize) -> NullOutput {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let block = block_frames.clamp(16, MAX_BLOCK);
        let thread = std::thread::Builder::new()
            .name("wheelsync-null-audio".into())
            .spawn(move || {
                let mut buf = vec![0.0f32; block * 2];
                let period = Duration::from_secs_f64(block as f64 / engine.sample_rate() as f64);
                let mut next = Instant::now();
                while !stop2.load(Ordering::Relaxed) {
                    engine.render(&mut buf);
                    next += period;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else if now - next > Duration::from_millis(100) {
                        next = now; // fell far behind (e.g. suspended); don't burst
                    }
                }
            })
            .expect("spawn null audio thread");
        NullOutput {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for NullOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("no audio output device available")]
    NoDevice,
    #[error("audio backend error: {0}")]
    Backend(String),
}

#[cfg(feature = "cpal")]
pub use cpal_out::{CpalOutput, default_output_sample_rate};

#[cfg(feature = "cpal")]
mod cpal_out {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig};
    use std::sync::mpsc;

    /// Requested device buffer: 256 frames ≈ 5.3 ms at 48 kHz, which keeps the
    /// control-to-audio budget (< 30 ms, see PROTOCOL.md) comfortable.
    pub const PREFERRED_BUFFER_FRAMES: u32 = 256;

    /// Sample rate of the default output device, if there is one.
    pub fn default_output_sample_rate() -> Option<u32> {
        let device = cpal::default_host().default_output_device()?;
        Some(device.default_output_config().ok()?.sample_rate())
    }

    /// Live device output. The cpal stream is created and kept on a dedicated thread
    /// (streams are not `Send` on every platform); dropping this stops it.
    pub struct CpalOutput {
        stop_tx: mpsc::Sender<()>,
        thread: Option<JoinHandle<()>>,
        pub sample_rate: u32,
        pub channels: u16,
    }

    impl CpalOutput {
        /// Start output. `engine` must have been created at [`default_output_sample_rate`].
        pub fn start(engine: Engine) -> Result<CpalOutput, OutputError> {
            let (init_tx, init_rx) = mpsc::channel();
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let thread = std::thread::Builder::new()
                .name("wheelsync-cpal".into())
                .spawn(move || {
                    match build_stream(engine) {
                        Ok((stream, sr, ch)) => {
                            if let Err(e) = stream.play() {
                                let _ = init_tx.send(Err(OutputError::Backend(e.to_string())));
                                return;
                            }
                            let _ = init_tx.send(Ok((sr, ch)));
                            let _ = stop_rx.recv(); // park until stopped
                            drop(stream);
                        }
                        Err(e) => {
                            let _ = init_tx.send(Err(e));
                        }
                    }
                })
                .map_err(|e| OutputError::Backend(e.to_string()))?;
            match init_rx.recv() {
                Ok(Ok((sample_rate, channels))) => Ok(CpalOutput {
                    stop_tx,
                    thread: Some(thread),
                    sample_rate,
                    channels,
                }),
                Ok(Err(e)) => {
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => Err(OutputError::Backend("audio thread exited".into())),
            }
        }
    }

    impl Drop for CpalOutput {
        fn drop(&mut self) {
            let _ = self.stop_tx.send(());
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn build_stream(engine: Engine) -> Result<(cpal::Stream, u32, u16), OutputError> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(OutputError::NoDevice)?;
        let default = device
            .default_output_config()
            .map_err(|e| OutputError::Backend(e.to_string()))?;
        let channels = default.channels();
        let sr = engine.sample_rate();
        let fixed = StreamConfig {
            channels,
            sample_rate: sr,
            buffer_size: BufferSize::Fixed(PREFERRED_BUFFER_FRAMES),
        };
        let fmt = default.sample_format();
        // Some backends reject fixed buffer sizes; retry with the device default.
        let engine = Arc::new(std::sync::Mutex::new(Some(engine)));
        let attempt = |cfg: StreamConfig| -> Result<cpal::Stream, OutputError> {
            let eng = engine
                .lock()
                .unwrap()
                .take()
                .ok_or(OutputError::Backend("engine consumed".into()))?;
            let res = match fmt {
                SampleFormat::F32 => build::<f32>(&device, &cfg, eng),
                SampleFormat::I16 => build::<i16>(&device, &cfg, eng),
                SampleFormat::U16 => build::<u16>(&device, &cfg, eng),
                SampleFormat::I32 => build::<i32>(&device, &cfg, eng),
                other => {
                    return Err(OutputError::Backend(format!(
                        "unsupported sample format {other}"
                    )));
                }
            };
            match res {
                Ok(s) => Ok(s),
                Err((e, eng)) => {
                    *engine.lock().unwrap() = Some(eng);
                    Err(e)
                }
            }
        };
        let stream = match attempt(fixed) {
            Ok(s) => s,
            Err(e) => {
                tracing::info!(
                    "fixed {PREFERRED_BUFFER_FRAMES}-frame buffer rejected ({e}); using device default"
                );
                attempt(StreamConfig {
                    channels,
                    sample_rate: sr,
                    buffer_size: BufferSize::Default,
                })?
            }
        };
        Ok((stream, sr, channels))
    }

    #[allow(clippy::result_large_err)]
    fn build<T: SizedSample + FromSample<f32> + Send + 'static>(
        device: &cpal::Device,
        cfg: &StreamConfig,
        engine: Engine,
    ) -> Result<cpal::Stream, (OutputError, Engine)> {
        // The engine has to survive a failed build so we can retry; hand it to the
        // callback through a slot that the callback takes on first use.
        let slot = Arc::new(std::sync::Mutex::new(Some(engine)));
        let cb_slot = slot.clone();
        let channels = cfg.channels as usize;
        let mut eng: Option<Engine> = None;
        let mut buf = vec![0.0f32; MAX_BLOCK * 2];
        let result = device.build_output_stream(
            *cfg,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                if eng.is_none() {
                    // Only contended during setup; try_lock keeps the callback wait-free.
                    if let Ok(mut s) = cb_slot.try_lock() {
                        eng = s.take();
                    }
                }
                let Some(engine) = eng.as_mut() else {
                    data.iter_mut().for_each(|s| *s = T::from_sample(0.0));
                    return;
                };
                for chunk in data.chunks_mut(MAX_BLOCK * channels) {
                    let frames = chunk.len() / channels;
                    let b = &mut buf[..frames * 2];
                    engine.render(b);
                    for (f, out) in chunk.chunks_exact_mut(channels).enumerate() {
                        for (c, s) in out.iter_mut().enumerate() {
                            let v = if c < 2 { b[f * 2 + c] } else { 0.0 };
                            *s = T::from_sample(v);
                        }
                    }
                }
            },
            |err| tracing::warn!("audio stream error: {err}"),
            None,
        );
        match result {
            Ok(s) => Ok(s),
            Err(e) => {
                let eng = slot.lock().unwrap().take().expect("callback never ran");
                Err((OutputError::Backend(e.to_string()), eng))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::AudioBuffer;
    use crate::engine::{AnalysisSource, prepare_buffer};
    use wheelsync_core::*;

    #[test]
    fn offline_render_into_memory_sink() {
        let (mut e, h) = Engine::new(48_000);
        let audio = AudioBuffer {
            sample_rate: 48_000,
            samples: vec![0.5; 48_000 * 2],
        };
        let none = AnalysisSource::Stored(TrackAnalysis::default());
        h.load(DeckId::A, prepare_buffer(audio, 1, "t", "a", none));
        h.control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        h.control(ControlEvent::MasterVolume { value: 1.0 });
        h.control(ControlEvent::Crossfader { position: -1.0 });
        let mut sink = MemorySink::default();
        render_offline(&mut e, 2000, &mut sink);
        assert_eq!(sink.samples.len(), 4000);
        assert!((sink.samples[3999] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn null_output_advances_in_real_time() {
        let (e, h) = Engine::new(48_000);
        let out = NullOutput::start(e, 256);
        std::thread::sleep(Duration::from_millis(200));
        let frames = h.snapshot().frames_rendered;
        drop(out);
        // ~9600 frames expected; allow generous scheduling slack.
        assert!((3000..20_000).contains(&frames), "rendered {frames}");
    }
}
