//! Audio sinks. The engine itself is device-agnostic: anything that calls
//! [`Engine::render`] periodically is an output.
//!
//! * [`MemorySink`] + [`render_offline`]: deterministic, used by tests.
//! * [`WavWriter`]: streams interleaved stereo to a 16/24-bit PCM WAV file.
//! * [`RecordingTap`]: drains the engine's master tap ([`crate::master_tap`]) into a
//!   [`WavWriter`] plus a timeline of per-deck mixer state — a Mix Coach practice recording.
//! * [`NullOutput`]: real-time paced render thread without a device (headless servers,
//!   CI, machines without audio hardware).
//! * [`CpalOutput`] (feature `cpal`): the real low-latency device output.

use crate::engine::{Engine, MAX_BLOCK};
use crate::master_tap::{DeckFrame, MasterBlock, MasterTap};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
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

/// Sample format of a recorded WAV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BitDepth {
    #[default]
    Pcm16,
    Pcm24,
}

impl BitDepth {
    pub fn bits(self) -> u16 {
        match self {
            BitDepth::Pcm16 => 16,
            BitDepth::Pcm24 => 24,
        }
    }

    pub fn from_bits(bits: u32) -> Option<BitDepth> {
        match bits {
            16 => Some(BitDepth::Pcm16),
            24 => Some(BitDepth::Pcm24),
            _ => None,
        }
    }
}

/// Streams interleaved stereo `f32` to a PCM WAV file. The header is written with
/// placeholder sizes and patched by [`WavWriter::finish`]; a file that was never finished
/// (crash) still holds all its audio and decoders that trust the file length can read it.
/// As an [`AudioSink`] it can sit behind [`render_offline`]; write errors are kept and
/// reported by `finish`.
pub struct WavWriter {
    out: BufWriter<File>,
    path: PathBuf,
    bits: BitDepth,
    sample_rate: u32,
    frames: u64,
    error: Option<std::io::Error>,
}

const WAV_HEADER_LEN: u64 = 44;

impl WavWriter {
    pub fn create(path: &Path, sample_rate: u32, bits: BitDepth) -> std::io::Result<WavWriter> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = BufWriter::with_capacity(1 << 16, File::create(path)?);
        out.write_all(&wav_header(sample_rate, bits, 0))?;
        Ok(WavWriter {
            out,
            path: path.to_owned(),
            bits,
            sample_rate,
            frames: 0,
            error: None,
        })
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_samples(&mut self, interleaved: &[f32]) -> std::io::Result<()> {
        match self.bits {
            BitDepth::Pcm16 => {
                for s in interleaved {
                    let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    self.out.write_all(&v.to_le_bytes())?;
                }
            }
            BitDepth::Pcm24 => {
                for s in interleaved {
                    let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                    self.out.write_all(&v.to_le_bytes()[..3])?;
                }
            }
        }
        self.frames += (interleaved.len() / 2) as u64;
        Ok(())
    }

    /// Write `frames` frames of silence.
    pub fn write_silence(&mut self, frames: u64) {
        let zeros = [0.0f32; MAX_BLOCK * 2];
        let mut left = frames;
        while left > 0 {
            let n = left.min(MAX_BLOCK as u64) as usize;
            self.write(&zeros[..n * 2]);
            left -= n as u64;
        }
    }

    /// Patch the header sizes and flush. Returns the number of frames written.
    pub fn finish(mut self) -> std::io::Result<u64> {
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.out.flush()?;
        let mut f = self.out.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&wav_header(self.sample_rate, self.bits, self.frames))?;
        f.sync_all()?;
        Ok(self.frames)
    }
}

impl AudioSink for WavWriter {
    fn write(&mut self, interleaved: &[f32]) {
        if self.error.is_none()
            && let Err(e) = self.write_samples(interleaved)
        {
            self.error = Some(e);
        }
    }
}

fn wav_header(sample_rate: u32, bits: BitDepth, frames: u64) -> [u8; WAV_HEADER_LEN as usize] {
    let block_align = 2 * bits.bits() / 8;
    let data_len = (frames * block_align as u64).min(u32::MAX as u64 - 36) as u32;
    let mut h = [0u8; WAV_HEADER_LEN as usize];
    let mut put = |at: usize, bytes: &[u8]| h[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"RIFF");
    put(4, &(36 + data_len).to_le_bytes());
    put(8, b"WAVEfmt ");
    put(16, &16u32.to_le_bytes());
    put(20, &1u16.to_le_bytes()); // PCM
    put(22, &2u16.to_le_bytes()); // channels
    put(24, &sample_rate.to_le_bytes());
    put(28, &(sample_rate * block_align as u32).to_le_bytes());
    put(32, &block_align.to_le_bytes());
    put(34, &bits.bits().to_le_bytes());
    put(36, b"data");
    put(40, &data_len.to_le_bytes());
    h
}

/// Spacing of [`TimelineFrame`]s in a recording, seconds.
pub const TIMELINE_STEP_S: f64 = 0.05;

/// Mixer state at one moment of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TimelineFrame {
    /// Recording time, seconds (0 = first recorded frame).
    pub t_s: f64,
    /// Deck states at `t_s`. Positions are exact at `t_s`; `peak` is the deck's highest
    /// contribution to the master over the step that starts at `t_s`.
    pub decks: [DeckFrame; wheelsync_core::NUM_DECKS],
    /// Highest |sample| of the recorded master over the step.
    pub master_peak: f32,
}

/// A finished practice recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    pub wav_path: PathBuf,
    pub sample_rate: u32,
    pub bits: BitDepth,
    pub frames: u64,
    /// One frame every [`TIMELINE_STEP_S`].
    pub timeline: Vec<TimelineFrame>,
    /// Stretches (start, end seconds) where the recorder fell behind the engine and blocks
    /// were lost. They are filled with silence to keep timing; the coach ignores them.
    pub gaps: Vec<(f64, f64)>,
    /// Engine frame counter at recording frame 0 (to place logged control events).
    pub engine_start_frame: u64,
    /// Stopped because the length limit was reached.
    pub reached_limit: bool,
}

impl Recording {
    pub fn duration_s(&self) -> f64 {
        self.frames as f64 / self.sample_rate.max(1) as f64
    }
}

/// Drains the engine's master tap into a WAV file and a [`TimelineFrame`] timeline. Not
/// real-time code: call [`RecordingTap::drain`] from a worker thread every few
/// milliseconds (the tap holds [`crate::master_tap::MASTER_QUEUE_BLOCKS`] blocks), or
/// between [`render_offline`] chunks in tests. Blocks lost to a slow drain are recorded as
/// silence and listed in [`Recording::gaps`].
pub struct RecordingTap {
    tap: MasterTap,
    wav: WavWriter,
    first_frame: Option<u64>,
    max_frames: Option<u64>,
    step_frames: u64,
    timeline: Vec<TimelineFrame>,
    pending: Option<TimelineFrame>,
    gaps: Vec<(f64, f64)>,
    closed: bool,
    reached_limit: bool,
}

impl RecordingTap {
    /// Record into a new WAV at `path`. `max_frames`: stop after this many (the length
    /// limit). The sample rate is the engine's.
    pub fn new(
        tap: MasterTap,
        path: &Path,
        sample_rate: u32,
        bits: BitDepth,
        max_frames: Option<u64>,
    ) -> std::io::Result<RecordingTap> {
        Ok(RecordingTap {
            tap,
            wav: WavWriter::create(path, sample_rate, bits)?,
            first_frame: None,
            max_frames,
            step_frames: ((TIMELINE_STEP_S * sample_rate as f64).round() as u64).max(1),
            timeline: Vec::new(),
            pending: None,
            gaps: Vec::new(),
            closed: false,
            reached_limit: false,
        })
    }

    /// Frames recorded so far.
    pub fn frames(&self) -> u64 {
        self.wav.frames()
    }

    pub fn sample_rate(&self) -> u32 {
        self.wav.sample_rate()
    }

    /// The engine stopped feeding (dropped) or the length limit was reached.
    pub fn is_done(&self) -> bool {
        self.closed || self.reached_limit
    }

    pub fn reached_limit(&self) -> bool {
        self.reached_limit
    }

    /// Write every block the engine has delivered. Returns how many were taken.
    pub fn drain(&mut self) -> usize {
        let mut n = 0;
        while !self.is_done() {
            match self.tap.try_next() {
                Ok(Some(b)) => {
                    self.take(&b);
                    n += 1;
                }
                Ok(None) => break,
                Err(_) => self.closed = true,
            }
        }
        n
    }

    fn take(&mut self, b: &MasterBlock) {
        let sr = self.wav.sample_rate() as f64;
        let first = *self.first_frame.get_or_insert(b.start_frame);
        let rel = b.start_frame.saturating_sub(first);
        let written = self.wav.frames();
        let mut samples = b.samples();
        let mut rel = rel;
        if rel > written {
            // Lost blocks: keep the timeline honest with silence and remember where.
            self.gaps.push((written as f64 / sr, rel as f64 / sr));
            self.wav.write_silence(rel - written);
        } else if rel < written {
            let skip = ((written - rel) as usize).min(samples.len() / 2);
            samples = &samples[skip * 2..];
            rel = written;
        }
        let mut frames = (samples.len() / 2) as u64;
        if let Some(max) = self.max_frames {
            let room = max.saturating_sub(rel);
            if frames >= room {
                frames = room;
                self.reached_limit = true;
            }
        }
        let samples = &samples[..frames as usize * 2];
        // Timeline: a frame at every step boundary inside this block.
        let block_start = b.start_frame.saturating_sub(first);
        let mut k = rel.div_ceil(self.step_frames);
        while k * self.step_frames < rel + frames {
            let at = k * self.step_frames;
            let dt = (at as f64 - block_start as f64) / sr;
            let decks = b.decks.map(|d| DeckFrame {
                position_s: if d.playing {
                    d.position_s + dt * d.tempo_ratio as f64
                } else {
                    d.position_s
                },
                peak: 0.0,
                ..d
            });
            if let Some(p) = self.pending.take() {
                self.timeline.push(p);
            }
            self.pending = Some(TimelineFrame {
                t_s: at as f64 / sr,
                decks,
                master_peak: 0.0,
            });
            k += 1;
        }
        if let Some(p) = self.pending.as_mut() {
            for (d, s) in p.decks.iter_mut().zip(&b.decks) {
                d.peak = d.peak.max(s.peak);
            }
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            p.master_peak = p.master_peak.max(peak);
        }
        self.wav.write(samples);
    }

    /// Stop: drain what is left, close the file and return the recording.
    pub fn finish(mut self) -> std::io::Result<Recording> {
        self.drain();
        if let Some(p) = self.pending.take() {
            self.timeline.push(p);
        }
        let sample_rate = self.wav.sample_rate();
        let wav_path = self.wav.path().to_owned();
        let bits = self.wav.bits;
        let frames = self.wav.finish()?;
        Ok(Recording {
            wav_path,
            sample_rate,
            bits,
            frames,
            timeline: self.timeline,
            gaps: self.gaps,
            engine_start_frame: self.first_frame.unwrap_or(0),
            reached_limit: self.reached_limit,
        })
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
    use crate::engine::{AnalysisSource, PreparedTrack, prepare_buffer};

    impl RecordingTap {
        fn gaps_for_test(&self) -> Vec<(f64, f64)> {
            self.gaps.clone()
        }
    }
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

    fn tone_track(seconds: f64, amp: f32) -> PreparedTrack {
        let sr = 48_000;
        let audio = AudioBuffer {
            sample_rate: sr,
            samples: (0..(seconds * sr as f64) as usize)
                .flat_map(|i| {
                    let v = amp * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / sr as f32).sin();
                    [v, v]
                })
                .collect(),
        };
        let a = AnalysisSource::Stored(TrackAnalysis {
            bpm: Some(120.0),
            ..TrackAnalysis::default()
        });
        prepare_buffer(audio, 7, "t", "a", a)
    }

    #[test]
    fn wav_writer_round_trips_16_and_24_bit() {
        let dir = tempfile::tempdir().unwrap();
        for bits in [BitDepth::Pcm16, BitDepth::Pcm24] {
            let path = dir.path().join(format!("{}.wav", bits.bits()));
            let mut w = WavWriter::create(&path, 44_100, bits).unwrap();
            let src: Vec<f32> = (0..4410)
                .flat_map(|i| [(i as f32 * 0.01).sin() * 0.5, -0.25])
                .collect();
            w.write(&src);
            w.write_silence(10);
            assert_eq!(w.finish().unwrap(), 4420);
            let got = crate::decode::decode_file(&path).unwrap();
            assert_eq!(got.sample_rate, 44_100);
            assert_eq!(got.frames(), 4420);
            let tol = if bits == BitDepth::Pcm16 { 1e-4 } else { 1e-6 };
            for (a, b) in src.iter().zip(&got.samples) {
                assert!((a - b).abs() < tol, "{bits:?}: {a} vs {b}");
            }
            assert!(got.samples[src.len()..].iter().all(|s| *s == 0.0));
        }
    }

    #[test]
    fn recording_tap_captures_master_and_deck_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let (mut e, h) = Engine::new(48_000);
        h.load(DeckId::A, tone_track(4.0, 0.5));
        h.control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        h.control(ControlEvent::Crossfader { position: -1.0 });
        h.control(ControlEvent::MasterVolume { value: 1.0 });
        // Let the load and controls land before recording starts.
        let mut sink = MemorySink::default();
        render_offline(&mut e, 512, &mut sink);
        let tap = h.tap_master().unwrap();
        let path = dir.path().join("mix.wav");
        let mut rec = RecordingTap::new(tap, &path, 48_000, BitDepth::Pcm24, None).unwrap();
        let mut master = MemorySink::default();
        for _ in 0..20 {
            render_offline(&mut e, 4_800, &mut master);
            rec.drain();
        }
        let r = rec.finish().unwrap();
        assert_eq!(r.frames, 96_000);
        assert!(r.gaps.is_empty());
        assert_eq!(r.timeline.len(), 40);
        // The WAV holds exactly the master output.
        let got = crate::decode::decode_file(&path).unwrap();
        assert_eq!(got.frames(), 96_000);
        for (a, b) in master.samples.iter().zip(&got.samples).step_by(97) {
            assert!((a - b).abs() < 1e-5);
        }
        // Deck A playing at full gain, its playhead advancing with recording time.
        let f = r.timeline[10];
        assert!((f.t_s - 0.5).abs() < 1e-9);
        let a = f.decks[0];
        assert_eq!(a.track_id, Some(7));
        assert!(a.playing && (a.gain - 1.0).abs() < 1e-3, "{a:?}");
        let p0 = r.timeline[0].decks[0].position_s;
        assert!(
            (a.position_s - p0 - 0.5).abs() < 1e-6,
            "{} {p0}",
            a.position_s
        );
        assert!(a.peak > 0.45 && f.master_peak > 0.45);
        assert_eq!(f.decks[1].track_id, None);
    }

    #[test]
    fn recording_tap_marks_lost_blocks_and_stops_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (mut e, h) = Engine::new(48_000);
        let tap = h.tap_master().unwrap();
        let mut sink = MemorySink::default();
        render_offline(&mut e, 512, &mut sink); // registers the tap (and is recorded)
        let path = dir.path().join("mix.wav");
        let mut rec = RecordingTap::new(tap, &path, 48_000, BitDepth::Pcm16, None).unwrap();
        render_offline(&mut e, 48_000, &mut sink);
        rec.drain();
        // Overflow the queue without draining: blocks are lost, not the timing.
        let lost = crate::master_tap::MASTER_QUEUE_BLOCKS * MAX_BLOCK * 2;
        render_offline(&mut e, lost, &mut sink);
        rec.drain();
        render_offline(&mut e, 48_000, &mut sink);
        rec.drain();
        assert!(!rec.is_done());
        let total = rec.frames();
        assert_eq!(total, (512 + 48_000 + lost + 48_000) as u64);
        assert_eq!(rec.gaps_for_test().len(), 1);
        // Length limit.
        let (mut e, h) = Engine::new(48_000);
        let tap = h.tap_master().unwrap();
        render_offline(&mut e, 512, &mut sink);
        let mut rec = RecordingTap::new(tap, &path, 48_000, BitDepth::Pcm16, Some(10_000)).unwrap();
        render_offline(&mut e, 48_000, &mut sink);
        rec.drain();
        assert!(rec.reached_limit() && rec.is_done());
        let r = rec.finish().unwrap();
        assert_eq!(r.frames, 10_000);
        assert!(r.reached_limit);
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
