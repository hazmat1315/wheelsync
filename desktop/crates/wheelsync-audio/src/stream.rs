//! Streaming playback: decode a remote file while it downloads and play it before it has
//! finished arriving ("instant play").
//!
//! ```text
//!  RangeFetcher ──bytes──▶ StreamingSource ──▶ symphonia probe/demux/decode ──▶ StreamBuffer ──▶ Deck
//!  (HTTP, fake)            (Read+Seek, reconnect     (decoder thread)            (lock-free reads
//!                           with backoff, Range)                                  on the audio thread)
//! ```
//!
//! * [`RangeFetcher`] opens the resource at a byte offset. The real HTTP implementation lives
//!   in `wheelsync-link` (this crate does no networking); tests use in-memory fakes.
//! * [`StreamingSource`] turns those connections into one seekable byte stream. A dropped
//!   connection or a read error reconnects at the current offset with exponential backoff.
//!   Seeking reopens at the new offset; a server that ignores `Range` is handled by reading
//!   and discarding up to the offset (slow, but correct).
//! * The decoder thread mirrors [`crate::decode::decode_file`] packet for packet, so frame
//!   `k` of a stream is frame `k` of the same file decoded from disk. That is what makes the
//!   switch to the downloaded file position-accurate.
//! * [`StreamBuffer`] holds the decoded frames in preallocated-on-demand chunks of atomics:
//!   the decoder writes, the deck reads without locks or allocation. It holds one contiguous
//!   *window* `[start, end)` of decoded frames. A seek outside the window (beyond what has
//!   arrived) is a *request* the deck posts; the decoder seeks the demuxer there, restarts
//!   the window at the new position, and the deck stalls (silence, position held) until
//!   frames arrive.

use crate::decode::DecodeError;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

/// Decoded audio wanted before playback starts. Configurable per stream through
/// [`StreamOptions::buffer_target_s`].
pub const DEFAULT_BUFFER_TARGET_S: f64 = 1.75;
/// Frames per storage chunk (32 Ki frames = 256 KiB of stereo `f32`).
const CHUNK_FRAMES: usize = 1 << 15;
/// Capacity when the duration is unknown.
const MAX_UNKNOWN_DURATION_S: f64 = 3.0 * 3600.0;
/// A seek request this close past the decoded end is left to arrive by itself.
const SEEK_AHEAD_SLACK_S: f64 = 3.0;
/// Reconnect backoff: first delay, doubling up to the cap.
const BACKOFF_START: Duration = Duration::from_millis(100);
const BACKOFF_CAP: Duration = Duration::from_secs(4);
/// Consecutive failed (re)connections before the stream is declared failed.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 8;
const NO_REQUEST: u64 = u64::MAX;

// ------------------------------------------------------------------------------- status

/// Where a stream is, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StreamState {
    /// Connecting / decoding, not yet at the buffer target.
    Buffering = 0,
    /// Data is flowing.
    Streaming,
    /// The connection dropped; reconnecting with backoff.
    Reconnecting,
    /// Seeking to a position that had not arrived yet.
    Seeking,
    /// The whole stream has been decoded.
    Ended,
    /// Gave up (network or decode error); see [`StreamStatus::error`].
    Failed,
    /// Stopped on request.
    Cancelled,
}

impl StreamState {
    fn from_u8(v: u8) -> StreamState {
        use StreamState::*;
        [
            Buffering,
            Streaming,
            Reconnecting,
            Seeking,
            Ended,
            Failed,
            Cancelled,
        ]
        .get(v as usize)
        .copied()
        .unwrap_or(Failed)
    }
}

/// State shared by the byte source, the decoder thread and the owner of the stream.
#[derive(Debug, Default)]
pub struct StreamStatus {
    state: AtomicU8,
    cancel: AtomicBool,
    reconnects: AtomicU32,
    error: Mutex<Option<String>>,
}

impl StreamStatus {
    pub fn new() -> Arc<StreamStatus> {
        Arc::new(StreamStatus::default())
    }
    pub fn state(&self) -> StreamState {
        StreamState::from_u8(self.state.load(Ordering::Acquire))
    }
    fn set(&self, s: StreamState) {
        // Terminal states stick (a late "Streaming" must not hide a cancel).
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let cur = StreamState::from_u8(cur);
                (cur != StreamState::Cancelled).then_some(s as u8)
            });
    }
    /// Stop the stream. Idempotent; safe from any thread.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.state
            .store(StreamState::Cancelled as u8, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    /// Reconnections so far (for diagnostics and tests).
    pub fn reconnects(&self) -> u32 {
        self.reconnects.load(Ordering::Relaxed)
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
    fn fail(&self, msg: String) {
        *self.error.lock().unwrap() = Some(msg);
        self.set(StreamState::Failed);
    }
}

// ------------------------------------------------------------------------------- buffer

/// Decoded stereo frames of a stream, written by the decoder thread and read by the deck.
///
/// Reads are lock-free and allocation-free (atomics only), so they are safe on the audio
/// thread. Samples are stored as `f32` bits in `AtomicU32`s: no `unsafe`, and a plain load
/// on every platform we ship.
pub struct StreamBuffer {
    sample_rate: u32,
    /// Expected length from the metadata (0 = unknown).
    expected_frames: u64,
    chunks: Box<[OnceLock<Box<[AtomicU32]>>]>,
    /// Decoded window, packed `start << 32 | end` so readers see a consistent pair.
    window: AtomicU64,
    /// Frame the deck wants but that is outside the window (`NO_REQUEST` = none).
    wanted: AtomicU64,
    /// The decoder will add nothing more unless asked to seek.
    finished: AtomicBool,
    /// The window reaches the end of the media.
    complete: AtomicBool,
    status: Arc<StreamStatus>,
}

impl std::fmt::Debug for StreamBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (s, e) = self.window();
        f.debug_struct("StreamBuffer")
            .field("sample_rate", &self.sample_rate)
            .field("window", &(s..e))
            .field("state", &self.status.state())
            .finish()
    }
}

fn pack(start: u64, end: u64) -> u64 {
    (start.min(u32::MAX as u64) << 32) | end.min(u32::MAX as u64)
}

impl StreamBuffer {
    /// A buffer for `expected_duration_s` of audio (unknown: up to three hours).
    pub fn new(
        sample_rate: u32,
        expected_duration_s: Option<f64>,
        status: Arc<StreamStatus>,
    ) -> StreamBuffer {
        let sr = sample_rate.max(1) as f64;
        let expected = expected_duration_s
            .filter(|d| d.is_finite() && *d > 0.0)
            .map(|d| (d * sr).round() as u64);
        // Metadata durations are rounded; leave room for a longer actual file.
        let cap = expected.map_or(MAX_UNKNOWN_DURATION_S * sr, |e| e as f64 * 1.1 + 60.0 * sr);
        let n_chunks = (cap as usize).div_ceil(CHUNK_FRAMES).max(1);
        StreamBuffer {
            sample_rate,
            expected_frames: expected.unwrap_or(0),
            chunks: (0..n_chunks).map(|_| OnceLock::new()).collect(),
            window: AtomicU64::new(0),
            wanted: AtomicU64::new(NO_REQUEST),
            finished: AtomicBool::new(false),
            complete: AtomicBool::new(false),
            status,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn status(&self) -> &Arc<StreamStatus> {
        &self.status
    }
    pub fn capacity_frames(&self) -> u64 {
        (self.chunks.len() * CHUNK_FRAMES) as u64
    }

    /// Decoded frames `[start, end)`.
    #[inline]
    pub fn window(&self) -> (u64, u64) {
        let w = self.window.load(Ordering::Acquire);
        (w >> 32, w & 0xFFFF_FFFF)
    }

    /// Nothing more will arrive without a seek (ended, failed or cancelled).
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    /// The whole media has been decoded into the window.
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    /// Track length in frames as far as it is known: the decoded end once nothing more is
    /// coming, else the larger of the metadata length and what has been decoded.
    pub fn frames_hint(&self) -> u64 {
        let (_, end) = self.window();
        if self.is_finished() {
            end
        } else {
            self.expected_frames.max(end)
        }
    }

    /// Seconds decoded ahead of `pos` (0 when `pos` is outside the window).
    pub fn buffered_ahead_s(&self, pos: u64) -> f64 {
        let (s, e) = self.window();
        if pos < s || pos >= e {
            return 0.0;
        }
        (e - pos) as f64 / self.sample_rate as f64
    }

    #[inline]
    fn sample(&self, frame: u64, ch: usize) -> f32 {
        let i = frame as usize;
        match self.chunks.get(i / CHUNK_FRAMES).and_then(OnceLock::get) {
            Some(c) => f32::from_bits(c[(i % CHUNK_FRAMES) * 2 + ch].load(Ordering::Relaxed)),
            None => 0.0,
        }
    }

    /// Interpolated frame at `pos` (4-point Hermite, like a decoded track), or `None` when
    /// `pos` has not been decoded yet. Real-time safe.
    #[inline]
    pub fn read_frame(&self, pos: f64) -> Option<(f32, f32)> {
        let (start, end) = self.window();
        if pos < 0.0 {
            return Some((0.0, 0.0));
        }
        let i = pos.floor() as u64;
        // The interpolator looks two frames ahead; wait for them unless this is the end.
        let need = if self.is_complete() { i + 1 } else { i + 3 };
        if i < start || need > end {
            return None;
        }
        let at = |k: i64, ch: usize| -> f32 {
            let k = k.clamp(start as i64, end as i64 - 1) as u64;
            self.sample(k, ch)
        };
        let i = i as i64;
        let t = (pos - i as f64) as f32;
        if t == 0.0 {
            return Some((at(i, 0), at(i, 1)));
        }
        let h = |ch| {
            crate::deck::hermite(
                at(i - 1, ch),
                at(i, ch),
                at(i + 1, ch),
                at(i + 2, ch),
                t,
            )
        };
        Some((h(0), h(1)))
    }

    /// Ask the decoder for `frame` (called by the deck when it stalls). Real-time safe.
    #[inline]
    pub fn request(&self, frame: u64) {
        self.wanted.store(frame, Ordering::Release);
    }

    fn take_request(&self) -> Option<u64> {
        let w = self.wanted.swap(NO_REQUEST, Ordering::AcqRel);
        (w != NO_REQUEST).then_some(w)
    }

    /// Append interleaved stereo frames at the end of the window. Returns the number of
    /// frames stored (fewer when the capacity is reached).
    fn push(&self, interleaved: &[f32]) -> usize {
        let (start, mut end) = self.window();
        let frames = interleaved.len() / 2;
        let mut stored = 0;
        while stored < frames {
            let idx = end as usize;
            let Some(slot) = self.chunks.get(idx / CHUNK_FRAMES) else {
                break;
            };
            let chunk = slot.get_or_init(|| {
                (0..CHUNK_FRAMES * 2)
                    .map(|_| AtomicU32::new(0))
                    .collect::<Vec<_>>()
                    .into_boxed_slice()
            });
            let off = idx % CHUNK_FRAMES;
            let n = (CHUNK_FRAMES - off).min(frames - stored);
            for (j, s) in interleaved[stored * 2..(stored + n) * 2].iter().enumerate() {
                chunk[off * 2 + j].store(s.to_bits(), Ordering::Relaxed);
            }
            stored += n;
            end += n as u64;
        }
        self.window.store(pack(start, end), Ordering::Release);
        stored
    }

    /// Start a new window at `frame` (after a seek).
    fn restart_at(&self, frame: u64) {
        self.complete.store(false, Ordering::Release);
        self.finished.store(false, Ordering::Release);
        self.window.store(pack(frame, frame), Ordering::Release);
    }

    fn finish(&self, complete: bool) {
        self.complete.store(complete, Ordering::Release);
        self.finished.store(true, Ordering::Release);
    }
}

// ------------------------------------------------------------------------------- source

/// One connection's worth of bytes.
pub struct FetchResponse {
    pub body: Box<dyn Read + Send>,
    /// Offset of the first byte of `body`: the requested offset when the server honoured the
    /// range, 0 when it sent the whole resource.
    pub start: u64,
    /// Total length of the resource, if known.
    pub total_len: Option<u64>,
}

/// Opens a remote resource at a byte offset (HTTP `Range: bytes=offset-`).
pub trait RangeFetcher: Send + Sync {
    fn open(&self, offset: u64) -> io::Result<FetchResponse>;
}

/// Seekable byte stream over a [`RangeFetcher`], reconnecting on errors.
pub struct StreamingSource {
    fetcher: Arc<dyn RangeFetcher>,
    // Mutex only to make the source `Sync` as symphonia requires; never contended.
    body: Mutex<Option<Box<dyn Read + Send>>>,
    pos: u64,
    total_len: Option<u64>,
    status: Arc<StreamStatus>,
    /// Backoff delays are scaled by this (tests use 0).
    backoff_scale: f64,
}

impl StreamingSource {
    /// Connect (with retries) and return a source positioned at byte 0.
    pub fn open(
        fetcher: Arc<dyn RangeFetcher>,
        status: Arc<StreamStatus>,
    ) -> io::Result<StreamingSource> {
        Self::open_with_backoff(fetcher, status, 1.0)
    }

    pub fn open_with_backoff(
        fetcher: Arc<dyn RangeFetcher>,
        status: Arc<StreamStatus>,
        backoff_scale: f64,
    ) -> io::Result<StreamingSource> {
        let mut s = StreamingSource {
            fetcher,
            body: Mutex::new(None),
            pos: 0,
            total_len: None,
            status,
            backoff_scale,
        };
        s.connect(false)?;
        Ok(s)
    }

    fn cancelled_err() -> io::Error {
        io::Error::new(io::ErrorKind::Interrupted, "stream cancelled")
    }

    /// Sleep for `d`, waking early on cancel.
    fn sleep_unless_cancelled(&self, d: Duration) -> io::Result<()> {
        let until = Instant::now() + d.mul_f64(self.backoff_scale);
        while Instant::now() < until {
            if self.status.is_cancelled() {
                return Err(Self::cancelled_err());
            }
            std::thread::sleep(Duration::from_millis(10).min(until - Instant::now()));
        }
        Ok(())
    }

    /// (Re)open at `self.pos`, retrying with exponential backoff.
    fn connect(&mut self, reconnect: bool) -> io::Result<()> {
        let mut delay = BACKOFF_START;
        let mut last_err = None;
        for attempt in 0..MAX_RECONNECT_ATTEMPTS {
            if self.status.is_cancelled() {
                return Err(Self::cancelled_err());
            }
            if reconnect || attempt > 0 {
                self.status.reconnects.fetch_add(1, Ordering::Relaxed);
                self.status.set(StreamState::Reconnecting);
            }
            if attempt > 0 {
                self.sleep_unless_cancelled(delay)?;
                delay = (delay * 2).min(BACKOFF_CAP);
            }
            match self.fetcher.open(self.pos) {
                Ok(resp) => {
                    if resp.total_len.is_some() {
                        self.total_len = resp.total_len;
                    }
                    let mut body = resp.body;
                    // Server ignored the range: skip to where we are.
                    if resp.start < self.pos {
                        let skip = self.pos - resp.start;
                        match io::copy(&mut (&mut body).take(skip), &mut io::sink()) {
                            Ok(n) if n == skip => {}
                            Ok(_) => {
                                last_err = Some(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "connection ended while skipping to the offset",
                                ));
                                continue;
                            }
                            Err(e) => {
                                last_err = Some(e);
                                continue;
                            }
                        }
                    }
                    *self.body.get_mut().unwrap() = Some(body);
                    if reconnect || attempt > 0 {
                        self.status.set(StreamState::Streaming);
                    }
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!("stream connect at byte {} failed: {e}", self.pos);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("could not connect")))
    }
}

impl Read for StreamingSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.status.is_cancelled() {
                return Err(Self::cancelled_err());
            }
            if self.total_len.is_some_and(|t| self.pos >= t) {
                return Ok(0);
            }
            if self.body.get_mut().unwrap().is_none() {
                self.connect(true)?;
            }
            let body = self.body.get_mut().unwrap().as_mut().expect("connected");
            match body.read(buf) {
                Ok(0) if self.total_len.is_none() => return Ok(0),
                Ok(0) => {
                    // Ended before the advertised length: the connection dropped.
                    tracing::warn!("stream connection ended early at byte {}", self.pos);
                    *self.body.get_mut().unwrap() = None;
                }
                Ok(n) => {
                    self.pos += n as u64;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    tracing::warn!("stream read error at byte {}: {e}", self.pos);
                    *self.body.get_mut().unwrap() = None;
                }
            }
        }
    }
}

impl Seek for StreamingSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(o) => o as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => match self.total_len {
                Some(t) => t as i128 + d as i128,
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "stream length unknown",
                    ));
                }
            },
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        let target = target as u64;
        if target != self.pos {
            // Reconnect lazily at the new offset on the next read.
            *self.body.get_mut().unwrap() = None;
            self.pos = target;
        }
        Ok(self.pos)
    }
}

impl MediaSource for StreamingSource {
    fn is_seekable(&self) -> bool {
        // Always: a server without Range support is "seeked" by re-reading.
        true
    }
    fn byte_len(&self) -> Option<u64> {
        self.total_len
    }
}

// ------------------------------------------------------------------------------- decoder

/// How a stream is opened.
#[derive(Debug, Clone)]
pub struct StreamOptions {
    /// File extension hint for the prober (`m4a`, `mp3`...). The prober still checks the
    /// first bytes, so a wrong hint only costs time.
    pub extension: Option<String>,
    /// Length from the metadata, used for the deck's duration and buffer sizing.
    pub expected_duration_s: Option<f64>,
    /// Decoded seconds [`StreamHandle::wait_buffered`] waits for before playback starts.
    pub buffer_target_s: f64,
    /// Backoff multiplier (1.0 in the app; 0 in tests).
    pub backoff_scale: f64,
}

impl Default for StreamOptions {
    fn default() -> Self {
        StreamOptions {
            extension: None,
            expected_duration_s: None,
            buffer_target_s: DEFAULT_BUFFER_TARGET_S,
            backoff_scale: 1.0,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("could not connect: {0}")]
    Connect(io::Error),
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("stream codec not supported by the decoder: {0}")]
    UnsupportedCodec(String),
    #[error("stream failed: {0}")]
    Failed(String),
    #[error("stream cancelled")]
    Cancelled,
    #[error("timed out waiting for audio")]
    Timeout,
}

/// A running stream: its buffer (hand it to the deck) and its status.
#[derive(Debug, Clone)]
pub struct StreamHandle {
    pub buffer: Arc<StreamBuffer>,
}

impl StreamHandle {
    pub fn status(&self) -> &Arc<StreamStatus> {
        self.buffer.status()
    }

    /// Stop downloading and decoding. Idempotent. Frames already decoded stay playable.
    pub fn cancel(&self) {
        self.status().cancel();
    }

    /// Block until `target_s` seconds past the window start are decoded (or the stream has
    /// ended), so playback can start without an immediate stall.
    pub fn wait_buffered(&self, target_s: f64, timeout: Duration) -> Result<(), StreamError> {
        let deadline = Instant::now() + timeout;
        let target = (target_s.max(0.0) * self.buffer.sample_rate as f64) as u64;
        loop {
            let (s, e) = self.buffer.window();
            if e.saturating_sub(s) >= target.max(1) || (self.buffer.is_complete() && e > s) {
                return Ok(());
            }
            match self.status().state() {
                StreamState::Cancelled => return Err(StreamError::Cancelled),
                StreamState::Failed => {
                    return Err(StreamError::Failed(
                        self.status().error().unwrap_or_default(),
                    ));
                }
                StreamState::Ended if e <= s => {
                    return Err(StreamError::Decode(DecodeError::NoAudio));
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(StreamError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Connect, discover the codec from the first bytes, and start decoding on a new thread.
/// Blocks for the connection and probe only (not for the buffer target: see
/// [`StreamHandle::wait_buffered`]).
pub fn start_stream(
    fetcher: Arc<dyn RangeFetcher>,
    opts: &StreamOptions,
) -> Result<StreamHandle, StreamError> {
    start_stream_with_status(fetcher, opts, StreamStatus::new())
}

/// [`start_stream`] with a status created by the caller, so it can cancel even while the
/// connection is being made.
pub fn start_stream_with_status(
    fetcher: Arc<dyn RangeFetcher>,
    opts: &StreamOptions,
    status: Arc<StreamStatus>,
) -> Result<StreamHandle, StreamError> {
    let source = StreamingSource::open_with_backoff(fetcher, status.clone(), opts.backoff_scale)
        .map_err(|e| {
            if status.is_cancelled() {
                StreamError::Cancelled
            } else {
                status.fail(e.to_string());
                StreamError::Connect(e)
            }
        })?;
    let mss = MediaSourceStream::new(Box::new(source), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = &opts.extension {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| {
            if status.is_cancelled() {
                StreamError::Cancelled
            } else {
                status.fail(e.to_string());
                StreamError::Decode(DecodeError::Format(e.to_string()))
            }
        })?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(DecodeError::NoAudio)?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(DecodeError::NoAudio)?
        .clone();
    let track_id = track.id;
    let time_base = track.time_base;
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| {
            let msg = format!("{:?}: {e}", params.codec);
            status.fail(msg.clone());
            StreamError::UnsupportedCodec(msg)
        })?;
    let Some(sample_rate) = params.sample_rate.filter(|r| *r > 0) else {
        status.fail("unknown sample rate".into());
        return Err(DecodeError::NoAudio.into());
    };
    let buffer = Arc::new(StreamBuffer::new(
        sample_rate,
        opts.expected_duration_s,
        status.clone(),
    ));
    let decoding = DecoderThread {
        buffer: buffer.clone(),
        format,
        decoder,
        track_id,
        time_base,
    };
    std::thread::Builder::new()
        .name("wheelsync-stream".into())
        .spawn(move || decoding.run())
        .map_err(|e| StreamError::Failed(e.to_string()))?;
    Ok(StreamHandle { buffer })
}

struct DecoderThread {
    buffer: Arc<StreamBuffer>,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<symphonia::core::units::TimeBase>,
}

impl DecoderThread {
    fn status(&self) -> &StreamStatus {
        &self.buffer.status
    }

    /// Nobody can hear this stream any more: the deck and the owner both dropped it.
    fn orphaned(&self) -> bool {
        Arc::strong_count(&self.buffer) == 1
    }

    fn run(mut self) {
        let sr = self.buffer.sample_rate as f64;
        let mut scratch: Vec<f32> = Vec::new();
        let mut stereo: Vec<f32> = Vec::new();
        self.status().set(StreamState::Streaming);
        loop {
            if self.status().is_cancelled() || self.orphaned() {
                self.status().cancel();
                self.buffer.finish(self.buffer.is_complete());
                return;
            }
            if let Some(want) = self.buffer.take_request() {
                let (s, e) = self.buffer.window();
                let slack = (SEEK_AHEAD_SLACK_S * sr) as u64;
                let reachable = want >= s
                    && (want <= e + slack && !self.buffer.is_finished() || want < e);
                if !reachable {
                    self.seek_to(want as f64 / sr);
                    continue;
                }
            }
            if self.buffer.is_finished() {
                // Ended or failed: wait for a seek request (or the end of the stream).
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => {
                    self.end();
                    continue;
                }
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.end();
                    continue;
                }
                Err(SymError::ResetRequired) => {
                    self.end();
                    continue;
                }
                Err(_) if self.status().is_cancelled() => continue,
                Err(e) => {
                    tracing::warn!("stream failed: {e}");
                    self.status().fail(e.to_string());
                    self.buffer.finish(false);
                    continue;
                }
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    // Same conversion as decode_file, so frames line up with the file.
                    let channels = buf.spec().channels().count().max(1);
                    scratch.resize(buf.samples_interleaved(), 0.0);
                    buf.copy_to_slice_interleaved(&mut scratch);
                    stereo.clear();
                    for f in scratch.chunks_exact(channels) {
                        stereo.push(f[0]);
                        stereo.push(if channels > 1 { f[1] } else { f[0] });
                    }
                    if self.buffer.push(&stereo) < stereo.len() / 2 {
                        tracing::warn!("stream longer than its buffer; stopping");
                        self.end();
                    }
                }
                Err(SymError::DecodeError(_)) | Err(SymError::IoError(_)) => continue,
                Err(e) => {
                    self.status().fail(e.to_string());
                    self.buffer.finish(false);
                }
            }
        }
    }

    fn end(&self) {
        self.buffer.finish(true);
        self.status().set(StreamState::Ended);
    }

    fn seek_to(&mut self, seconds: f64) {
        let sr = self.buffer.sample_rate as f64;
        self.status().set(StreamState::Seeking);
        let Some(time) = Time::try_from_secs_f64(seconds.max(0.0)) else {
            return;
        };
        match self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        ) {
            Ok(to) => {
                let secs = self
                    .time_base
                    .and_then(|tb| tb.calc_time(to.actual_ts))
                    .map_or(seconds, |t| t.as_secs_f64());
                self.decoder.reset();
                self.buffer.restart_at((secs * sr).round().max(0.0) as u64);
                self.status().set(StreamState::Streaming);
            }
            Err(e) => {
                // Stall and report: the deck stays where it is, silent.
                tracing::warn!("stream seek to {seconds:.1}s failed: {e}");
                *self.status().error.lock().unwrap() = Some(format!("seek failed: {e}"));
                self.status().set(if self.buffer.is_finished() {
                    StreamState::Ended
                } else {
                    StreamState::Streaming
                });
            }
        }
    }
}

// ------------------------------------------------------------------------------- tests

/// In-memory fetchers for tests (here and in other crates).
pub mod testing {
    use super::*;

    /// Serves `data` with optional range support, a gate limiting how many bytes are
    /// available so far (to simulate a slow network), and injected connection drops.
    pub struct FakeFetcher {
        pub data: Arc<Vec<u8>>,
        pub ranges: bool,
        /// Bytes "arrived" so far; reads past this block until it grows.
        pub available: Arc<AtomicU64>,
        /// Drop the connection once after this many bytes (absolute offset).
        pub drop_at: Mutex<Option<u64>>,
        /// Fail this many of the next connection attempts.
        pub fail_connects: AtomicU32,
        pub opens: Mutex<Vec<u64>>,
    }

    impl FakeFetcher {
        pub fn new(data: Vec<u8>) -> FakeFetcher {
            let n = data.len() as u64;
            FakeFetcher {
                data: Arc::new(data),
                ranges: true,
                available: Arc::new(AtomicU64::new(n)),
                drop_at: Mutex::new(None),
                fail_connects: AtomicU32::new(0),
                opens: Mutex::new(vec![]),
            }
        }
    }

    struct Body {
        data: Arc<Vec<u8>>,
        pos: u64,
        available: Arc<AtomicU64>,
        drop_at: Option<u64>,
    }

    impl Read for Body {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = self.data.len() as u64;
            if self.pos >= len {
                return Ok(0);
            }
            if self.drop_at.is_some_and(|d| self.pos >= d) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "injected drop",
                ));
            }
            // Wait for the "network" (bounded, so a stuck test fails instead of hanging).
            let t = Instant::now();
            while self.available.load(Ordering::Acquire) <= self.pos {
                if t.elapsed() > Duration::from_secs(2) {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "starved"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut end = self.available.load(Ordering::Acquire).min(len);
            if let Some(d) = self.drop_at {
                end = end.min(d.max(self.pos + 1));
            }
            let n = ((end - self.pos) as usize).min(buf.len()).min(4096);
            buf[..n].copy_from_slice(&self.data[self.pos as usize..self.pos as usize + n]);
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl RangeFetcher for FakeFetcher {
        fn open(&self, offset: u64) -> io::Result<FetchResponse> {
            self.opens.lock().unwrap().push(offset);
            if self
                .fail_connects
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "injected",
                ));
            }
            let start = if self.ranges { offset } else { 0 };
            Ok(FetchResponse {
                body: Box::new(Body {
                    data: self.data.clone(),
                    pos: start,
                    available: self.available.clone(),
                    drop_at: self.drop_at.lock().unwrap().take(),
                }),
                start,
                total_len: Some(self.data.len() as u64),
            })
        }
    }

    /// 16-bit stereo WAV bytes of `frames` frames where frame k is `(k % 1000) / 1000` on
    /// the left and its negative on the right — easy to check positions against.
    pub fn ramp_wav(sample_rate: u32, frames: usize) -> (Vec<u8>, crate::AudioBuffer) {
        let buf = crate::AudioBuffer {
            sample_rate,
            samples: (0..frames)
                .flat_map(|k| {
                    let v = (k % 1000) as f32 / 1000.0;
                    [v, -v]
                })
                .collect(),
        };
        (crate::decode::wav_pcm16_bytes(&buf), buf)
    }

}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn opts() -> StreamOptions {
        StreamOptions {
            extension: Some("wav".into()),
            backoff_scale: 0.0,
            ..Default::default()
        }
    }

    fn decoded(buf: &StreamBuffer) -> Vec<f32> {
        let (s, e) = buf.window();
        (s..e)
            .flat_map(|k| {
                let (l, r) = buf.read_frame(k as f64).unwrap_or((f32::NAN, f32::NAN));
                [l, r]
            })
            .collect()
    }

    fn wait_complete(h: &StreamHandle) {
        let t = Instant::now();
        while !h.buffer.is_complete() {
            assert!(t.elapsed() < Duration::from_secs(10), "{:?}", h.buffer);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn buffer_window_reads_are_bounded() {
        let b = StreamBuffer::new(1000, Some(10.0), StreamStatus::new());
        assert_eq!(b.read_frame(0.0), None);
        b.push(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8]);
        assert_eq!(b.window(), (0, 4));
        assert_eq!(b.read_frame(0.0), Some((0.1, 0.2)));
        assert_eq!(b.read_frame(1.0), Some((0.3, 0.4)));
        // Needs two frames of look-ahead until the stream is complete.
        assert_eq!(b.read_frame(2.0), None);
        b.finish(true);
        assert_eq!(b.read_frame(3.0), Some((0.7, 0.8)));
        assert_eq!(b.read_frame(4.0), None);
        assert_eq!(b.frames_hint(), 4);
        b.restart_at(500);
        assert_eq!(b.read_frame(0.0), None);
        assert_eq!(b.frames_hint(), 10_000, "expected length while streaming");
    }

    #[test]
    fn buffer_spans_chunks() {
        let b = StreamBuffer::new(48_000, Some(5.0), StreamStatus::new());
        let n = CHUNK_FRAMES + 100;
        let data: Vec<f32> = (0..n * 2).map(|i| i as f32).collect();
        assert_eq!(b.push(&data), n);
        b.finish(true);
        let k = CHUNK_FRAMES as u64 + 7;
        assert_eq!(
            b.read_frame(k as f64),
            Some(((k * 2) as f32, (k * 2 + 1) as f32))
        );
    }

    #[test]
    fn buffer_then_start_waits_for_the_target() {
        let (wav, src) = ramp_wav(8000, 8000 * 4);
        let f = FakeFetcher::new(wav);
        let gate = f.available.clone();
        gate.store(4096, Ordering::Release); // header + a little audio
        let f = Arc::new(f);
        let h = start_stream(f.clone(), &opts()).unwrap();
        // Not enough audio yet: waiting for 1.5 s times out.
        assert!(matches!(
            h.wait_buffered(1.5, Duration::from_millis(100)),
            Err(StreamError::Timeout)
        ));
        let (_, e) = h.buffer.window();
        assert!(e < 8000, "only what arrived is decoded ({e})");
        // The rest "arrives" in steps; the wait returns once 1.5 s is decoded.
        let feeder = std::thread::spawn(move || {
            for step in 1..=40u64 {
                gate.store(4096 + step * 3200, Ordering::Release);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        h.wait_buffered(1.5, Duration::from_secs(10)).unwrap();
        let (s, e) = h.buffer.window();
        assert_eq!(s, 0);
        assert!(e >= 12_000, "{e}");
        feeder.join().unwrap();
        wait_complete(&h);
        assert_eq!(h.status().state(), StreamState::Ended);
        let got = decoded(&h.buffer);
        assert_eq!(got.len(), src.samples.len());
        for (a, b) in got.iter().zip(&src.samples) {
            assert!((a - b).abs() < 1e-3);
        }
    }

    #[test]
    fn dropped_connection_reconnects_with_range() {
        let (wav, src) = ramp_wav(8000, 8000 * 2);
        let f = FakeFetcher::new(wav);
        *f.drop_at.lock().unwrap() = Some(10_000);
        let f = Arc::new(f);
        let h = start_stream(f.clone(), &opts()).unwrap();
        wait_complete(&h);
        assert!(h.status().reconnects() >= 1);
        let opens = f.opens.lock().unwrap().clone();
        assert_eq!(opens[0], 0);
        assert!(opens.contains(&10_000), "reopened at the drop: {opens:?}");
        let got = decoded(&h.buffer);
        assert_eq!(got.len(), src.samples.len());
        assert!(got.iter().zip(&src.samples).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    #[test]
    fn reconnect_without_range_support_skips_ahead() {
        let (wav, src) = ramp_wav(8000, 8000);
        let mut f = FakeFetcher::new(wav);
        f.ranges = false;
        *f.drop_at.lock().unwrap() = Some(6000);
        // The first connection attempt fails too: backoff, then success.
        f.fail_connects.store(1, Ordering::Release);
        let f = Arc::new(f);
        let h = start_stream(f.clone(), &opts()).unwrap();
        wait_complete(&h);
        assert!(h.status().reconnects() >= 2, "{}", h.status().reconnects());
        assert!(
            decoded(&h.buffer)
                .iter()
                .zip(&src.samples)
                .all(|(a, b)| (a - b).abs() < 1e-3)
        );
    }

    #[test]
    fn connection_that_never_comes_back_fails_cleanly() {
        let (wav, _) = ramp_wav(8000, 8000);
        let f = FakeFetcher::new(wav);
        f.fail_connects.store(1000, Ordering::Release);
        match start_stream(Arc::new(f), &opts()) {
            Err(StreamError::Connect(_)) => {}
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn seek_request_beyond_the_window_restarts_decoding_there() {
        let (wav, src) = ramp_wav(8000, 8000 * 20);
        let f = FakeFetcher::new(wav);
        let gate = f.available.clone();
        gate.store(30_000, Ordering::Release);
        let f = Arc::new(f);
        let h = start_stream(f.clone(), &opts()).unwrap();
        h.wait_buffered(0.5, Duration::from_secs(5)).unwrap();
        // Everything is available now, but ask for 15 s before it is decoded.
        gate.store(u64::MAX, Ordering::Release);
        let want = 8000 * 15 + 123;
        h.buffer.request(want);
        let t = Instant::now();
        loop {
            if let Some(v) = h.buffer.read_frame(want as f64) {
                let expect = src.samples[want as usize * 2];
                assert!((v.0 - expect).abs() < 1e-3, "{v:?} vs {expect}");
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(10), "{:?}", h.buffer);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(h.buffer.window().0 > 0, "window restarted: {:?}", h.buffer);
        assert!(f.opens.lock().unwrap().len() >= 2, "re-requested with a range");
    }

    #[test]
    fn cancel_is_idempotent_and_keeps_decoded_audio() {
        let (wav, _) = ramp_wav(8000, 8000 * 10);
        let f = FakeFetcher::new(wav);
        let gate = f.available.clone();
        gate.store(20_000, Ordering::Release);
        let h = start_stream(Arc::new(f), &opts()).unwrap();
        h.wait_buffered(0.5, Duration::from_secs(5)).unwrap();
        h.cancel();
        h.cancel();
        assert_eq!(h.status().state(), StreamState::Cancelled);
        let t = Instant::now();
        while !h.buffer.is_finished() {
            assert!(t.elapsed() < Duration::from_secs(12));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(h.buffer.read_frame(10.0).is_some());
        assert!(!h.buffer.is_complete());
        assert_eq!(h.buffer.frames_hint(), h.buffer.window().1);
        assert!(matches!(
            h.wait_buffered(100.0, Duration::from_secs(1)),
            Err(StreamError::Cancelled)
        ));
    }

    #[test]
    fn unsupported_data_is_reported() {
        let f = FakeFetcher::new(b"this is not audio at all, just text".repeat(100));
        assert!(matches!(
            start_stream(Arc::new(f), &opts()),
            Err(StreamError::Decode(_))
        ));
    }
}
