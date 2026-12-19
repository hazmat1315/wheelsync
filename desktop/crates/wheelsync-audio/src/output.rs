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
pub use cpal_out::{
    CpalOutput, default_output_sample_rate, output_device_names, output_sample_rate,
};

/// Smallest and largest device buffer a user may ask for, in frames.
pub const BUFFER_FRAMES_RANGE: std::ops::RangeInclusive<u32> = 64..=4096;

/// Default device buffer: 256 frames ≈ 5.3 ms at 48 kHz, which keeps the
/// control-to-audio budget (< 30 ms, see PROTOCOL.md) comfortable.
pub const DEFAULT_BUFFER_FRAMES: u32 = 256;

/// Which device to open and how large a buffer to ask it for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputOptions {
    /// Device name as listed by `output_device_names`; `None` = the system default.
    pub device: Option<String>,
    /// Requested buffer in frames; `None` = [`DEFAULT_BUFFER_FRAMES`]. Clamped to
    /// [`BUFFER_FRAMES_RANGE`].
    pub buffer_frames: Option<u32>,
}

impl OutputOptions {
    pub fn buffer_frames(&self) -> u32 {
        self.buffer_frames
            .unwrap_or(DEFAULT_BUFFER_FRAMES)
            .clamp(*BUFFER_FRAMES_RANGE.start(), *BUFFER_FRAMES_RANGE.end())
    }
}

/// Latency of one buffer, milliseconds.
pub fn buffer_latency_ms(frames: u32, sample_rate: u32) -> f32 {
    frames as f32 * 1000.0 / sample_rate.max(1) as f32
}

#[cfg(feature = "cpal")]
mod cpal_out {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig};
    use std::sync::mpsc;

    use super::OutputOptions;

    /// Sample rate of the default output device, if there is one.
    pub fn default_output_sample_rate() -> Option<u32> {
        output_sample_rate(&OutputOptions::default())
    }

    /// Sample rate of the device `opts` selects, if there is one.
    pub fn output_sample_rate(opts: &OutputOptions) -> Option<u32> {
        let device = pick_device(opts)?;
        Some(device.default_output_config().ok()?.sample_rate())
    }

    fn device_name(d: &cpal::Device) -> Option<String> {
        d.description().ok().map(|desc| desc.name().to_owned())
    }

    /// Names of the output devices of the default host (for a settings picker).
    pub fn output_device_names() -> Vec<String> {
        let mut names: Vec<String> = cpal::default_host()
            .output_devices()
            .map(|ds| ds.filter_map(|d| device_name(&d)).collect())
            .unwrap_or_default();
        names.dedup();
        names
    }

    /// The named device, or the default one when no name is set or the named one is gone.
    fn pick_device(opts: &OutputOptions) -> Option<cpal::Device> {
        let host = cpal::default_host();
        if let Some(want) = &opts.device {
            let found = host
                .output_devices()
                .ok()
                .and_then(|mut ds| ds.find(|d| device_name(d).as_deref() == Some(want)));
            match found {
                Some(d) => return Some(d),
                None => tracing::warn!("audio device '{want}' not found; using the default"),
            }
        }
        host.default_output_device()
    }

    /// Live device output. The cpal stream is created and kept on a dedicated thread
    /// (streams are not `Send` on every platform); dropping this stops it.
    pub struct CpalOutput {
        stop_tx: mpsc::Sender<()>,
        thread: Option<JoinHandle<()>>,
        pub sample_rate: u32,
        pub channels: u16,
        /// Name of the device that is playing.
        pub device_name: String,
        /// Buffer size in frames, when the device accepted the requested one.
        pub buffer_frames: Option<u32>,
    }

    impl CpalOutput {
        /// Start output on the default device. `engine` must have been created at
        /// [`default_output_sample_rate`].
        pub fn start(engine: Engine) -> Result<CpalOutput, OutputError> {
            Self::start_with(engine, &OutputOptions::default())
        }

        /// Start output on the device `opts` selects. `engine` must have been created at
        /// [`output_sample_rate`] of the same options.
        pub fn start_with(engine: Engine, opts: &OutputOptions) -> Result<CpalOutput, OutputError> {
            let opts = opts.clone();
            let (init_tx, init_rx) = mpsc::channel();
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let thread = std::thread::Builder::new()
                .name("wheelsync-cpal".into())
                .spawn(move || {
                    match build_stream(engine, &opts) {
                        Ok((stream, info)) => {
                            if let Err(e) = stream.play() {
                                let _ = init_tx.send(Err(OutputError::Backend(e.to_string())));
                                return;
                            }
                            let _ = init_tx.send(Ok(info));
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
                Ok(Ok(info)) => Ok(CpalOutput {
                    stop_tx,
                    thread: Some(thread),
                    sample_rate: info.sample_rate,
                    channels: info.channels,
                    device_name: info.device_name,
                    buffer_frames: info.buffer_frames,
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

    struct StreamInfo {
        sample_rate: u32,
        channels: u16,
        device_name: String,
        buffer_frames: Option<u32>,
    }

    fn build_stream(
        engine: Engine,
        opts: &OutputOptions,
    ) -> Result<(cpal::Stream, StreamInfo), OutputError> {
        let device = pick_device(opts).ok_or(OutputError::NoDevice)?;
        let device_name = device_name(&device).unwrap_or_else(|| "audio device".into());
        let frames = opts.buffer_frames();
        let default = device
            .default_output_config()
            .map_err(|e| OutputError::Backend(e.to_string()))?;
        let channels = default.channels();
        let sr = engine.sample_rate();
        let fixed = StreamConfig {
            channels,
            sample_rate: sr,
            buffer_size: BufferSize::Fixed(frames),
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
        let (stream, buffer_frames) = match attempt(fixed) {
            Ok(s) => (s, Some(frames)),
            Err(e) => {
                tracing::info!("fixed {frames}-frame buffer rejected ({e}); using device default");
                let s = attempt(StreamConfig {
                    channels,
                    sample_rate: sr,
                    buffer_size: BufferSize::Default,
                })?;
                (s, None)
            }
        };
        let info = StreamInfo {
            sample_rate: sr,
            channels,
            device_name,
            buffer_frames,
        };
        Ok((stream, info))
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
    fn buffer_option_is_clamped_and_defaulted() {
        let mut o = OutputOptions::default();
        assert_eq!(o.buffer_frames(), DEFAULT_BUFFER_FRAMES);
        o.buffer_frames = Some(8);
        assert_eq!(o.buffer_frames(), 64);
        o.buffer_frames = Some(1 << 20);
        assert_eq!(o.buffer_frames(), 4096);
        o.buffer_frames = Some(512);
        assert_eq!(o.buffer_frames(), 512);
        assert!((buffer_latency_ms(480, 48_000) - 10.0).abs() < 1e-4);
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
