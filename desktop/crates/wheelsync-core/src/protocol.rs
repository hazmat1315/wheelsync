//! Wheelsync Link binary codec. The normative description is `PROTOCOL.md`; every layout
//! here must match it byte-for-byte (the golden-byte tests below pin a few of them).
//!
//! Frame = 8-byte header + payload, carried in exactly one WebSocket *binary* message.
//! All integers/floats are little-endian. Decoders ignore trailing payload bytes so that
//! newer peers can append fields (see PROTOCOL.md §Versioning).

use crate::types::*;
use thiserror::Error;

/// Header size in bytes: `u16 type, u16 flags, u32 seq`.
pub const HEADER_LEN: usize = 8;

/// Wire message type codes.
pub mod msg {
    // Session
    pub const HELLO: u16 = 0x0001;
    pub const HELLO_ACK: u16 = 0x0002;
    pub const PAIR_PIN: u16 = 0x0003;
    pub const PAIR_RESULT: u16 = 0x0004;
    pub const GOODBYE: u16 = 0x0005;
    pub const CONTROL_ROLE: u16 = 0x0006;
    pub const TAKE_CONTROL: u16 = 0x0007;
    pub const PING: u16 = 0x0010;
    pub const PONG: u16 = 0x0011;
    // Controls (client -> server)
    pub const TRANSPORT: u16 = 0x0100;
    pub const JOG_TOUCH: u16 = 0x0101;
    pub const JOG: u16 = 0x0102;
    pub const PITCH: u16 = 0x0103;
    pub const SEEK: u16 = 0x0104;
    pub const CROSSFADER: u16 = 0x0110;
    pub const CROSSFADER_CURVE: u16 = 0x0111;
    pub const CHANNEL_FADER: u16 = 0x0112;
    pub const TRIM: u16 = 0x0113;
    pub const EQ: u16 = 0x0114;
    pub const FILTER: u16 = 0x0115;
    pub const MASTER_VOLUME: u16 = 0x0116;
    pub const HEADPHONE_CUE: u16 = 0x0117;
    pub const HEADPHONE_MIX: u16 = 0x0118;
    pub const FX: u16 = 0x0120;
    pub const HOT_CUE: u16 = 0x0130;
    pub const LOOP: u16 = 0x0131;
    pub const SYNC: u16 = 0x0132;
    // Library
    pub const LIBRARY_QUERY: u16 = 0x0200;
    pub const LIBRARY_RESULTS: u16 = 0x0201;
    pub const PLAYLISTS_REQUEST: u16 = 0x0202;
    pub const PLAYLISTS: u16 = 0x0203;
    pub const PLAYLIST_TRACKS_REQUEST: u16 = 0x0204;
    pub const LOAD_TRACK: u16 = 0x0210;
    pub const YOUTUBE_SEARCH: u16 = 0x0220;
    pub const YOUTUBE_RESULTS: u16 = 0x0221;
    pub const YOUTUBE_DOWNLOAD: u16 = 0x0222;
    pub const DOWNLOAD_PROGRESS: u16 = 0x0223;
    // State (server -> client)
    pub const DECK_STATE: u16 = 0x0300;
    pub const DECK_POSITION: u16 = 0x0301;
    pub const MIXER_STATE: u16 = 0x0302;
    pub const TRACK_INFO: u16 = 0x0303;
    pub const METERS: u16 = 0x0304;
    pub const WAVEFORM_REQUEST: u16 = 0x0310;
    pub const WAVEFORM_DATA: u16 = 0x0311;
    // Headphone cue stream
    pub const CUE_STREAM_REQUEST: u16 = 0x0400;
    pub const CUE_STREAM_CONFIG: u16 = 0x0401;
    pub const CUE_AUDIO: u16 = 0x0402;
    // Status
    pub const ERROR: u16 = 0x0F00;
    pub const NOTICE: u16 = 0x0F01;
}

wire_enum!(
    /// HelloAck status.
    HelloStatus {
        /// Pairing token valid; session is live.
        Accepted = 0,
        /// Client must send `PairPin` with the PIN shown on the desktop.
        PinRequired = 1,
    }
);

wire_enum!(
    GoodbyeReason { Normal = 0, ServerShutdown = 1, Replaced = 2, Timeout = 3, ProtocolError = 4 }
);

wire_enum!(
    /// What a paired client may do (PROTOCOL.md §5.4).
    ControlRole {
        /// Watches and browses; its controls are refused with `NotActive`.
        Viewer = 0,
        /// Drives the engine.
        Active = 1,
    }
);

wire_enum!(
    WaveformKind {
        /// Whole track, ~2048 bins.
        Overview = 0,
        /// Fixed resolution (`samples_per_bin` = 256 source frames), fetched in chunks.
        Detail = 1,
    }
);

wire_enum!(
    DownloadState { Queued = 0, Downloading = 1, Converting = 2, Done = 3, Failed = 4 }
);

// 0 belonged to a codec that was removed before anything streamed it. Never reuse it.
wire_enum!(
    CueCodec {
        /// Signed 16-bit little-endian interleaved PCM (fallback every server can send).
        PcmS16 = 1,
        /// Opus (RFC 6716), one bare packet per CueAudio; OpusHead in CueStreamConfig.
        Opus = 2,
    }
);

impl CueCodec {
    /// This codec's bit in `CueStreamRequest::accept_codecs`.
    pub fn accept_bit(self) -> u8 {
        1 << self as u8
    }
}

wire_enum!(
    NoticeLevel { Info = 0, Warning = 1 }
);

/// Error codes carried by `Error` (0x0F00).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum ErrorCode {
    Malformed = 1,
    UnknownMessage = 2,
    NotPaired = 3,
    BadPin = 4,
    PairingLocked = 5,
    IncompatibleVersion = 6,
    InvalidDeck = 7,
    TrackNotFound = 8,
    LoadFailed = 9,
    OutOfRange = 10,
    Busy = 11,
    DownloadFailed = 12,
    Unsupported = 13,
    Internal = 14,
    NotActive = 15,
}

impl ErrorCode {
    pub fn from_u16(v: u16) -> Option<Self> {
        use ErrorCode::*;
        Some(match v {
            1 => Malformed,
            2 => UnknownMessage,
            3 => NotPaired,
            4 => BadPin,
            5 => PairingLocked,
            6 => IncompatibleVersion,
            7 => InvalidDeck,
            8 => TrackNotFound,
            9 => LoadFailed,
            10 => OutOfRange,
            11 => Busy,
            12 => DownloadFailed,
            13 => Unsupported,
            14 => Internal,
            15 => NotActive,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hello {
    pub protocol_version: u16,
    pub min_protocol_version: u16,
    /// Stable per-install client UUID (16 raw bytes).
    pub client_id: [u8; 16],
    pub device_name: String,
    pub app_version: String,
    /// Token from a previous `PairResult`, or empty on first contact.
    pub pairing_token: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HelloAck {
    /// Version the session will use.
    pub protocol_version: u16,
    pub server_id: [u8; 16],
    pub server_name: String,
    pub app_version: String,
    pub status: HelloStatus,
    pub session_id: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistSummary {
    pub id: u64,
    pub name: String,
    pub track_count: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct YouTubeResult {
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub uploader: String,
    pub duration_s: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CueStreamConfig {
    pub accepted: bool,
    pub stream_id: u32,
    pub codec: CueCodec,
    pub sample_rate: u32,
    pub channels: u8,
    pub bitrate_kbps: u16,
    pub frames_per_packet: u16,
    /// `OpusHead` for Opus, empty for PCM and when rejected.
    pub codec_config: Vec<u8>,
    /// Human-readable reason when `accepted == false`.
    pub reason: String,
    /// `request_id` of the CueStreamRequest this answers, or whose stream has ended. Appended
    /// field: 0 when the peer doesn't send it.
    pub request_id: u32,
}

/// Every Link message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Hello(Hello),
    HelloAck(HelloAck),
    PairPin {
        pin: String,
    },
    PairResult {
        success: bool,
        token: String,
        attempts_remaining: u8,
    },
    Goodbye {
        reason: GoodbyeReason,
        message: String,
    },
    /// The client's role, sent when the session goes live and whenever it changes.
    ControlRole {
        role: ControlRole,
        /// Name of the device in control; empty when none is connected.
        controller: String,
    },
    /// Make the sender the active controller.
    TakeControl,
    Ping {
        client_time_us: u64,
    },
    Pong {
        client_time_us: u64,
        server_time_us: u64,
    },

    Control(ControlEvent),

    LibraryQuery {
        request_id: u32,
        query: String,
        offset: u32,
        limit: u16,
    },
    LibraryResults {
        request_id: u32,
        total: u32,
        offset: u32,
        tracks: Vec<TrackSummary>,
    },
    PlaylistsRequest {
        request_id: u32,
    },
    Playlists {
        request_id: u32,
        playlists: Vec<PlaylistSummary>,
    },
    PlaylistTracksRequest {
        request_id: u32,
        playlist_id: u64,
        offset: u32,
        limit: u16,
    },
    LoadTrack {
        deck: DeckId,
        track_id: u64,
    },
    YouTubeSearch {
        request_id: u32,
        query: String,
        limit: u8,
    },
    YouTubeResults {
        request_id: u32,
        results: Vec<YouTubeResult>,
    },
    YouTubeDownload {
        request_id: u32,
        url: String,
    },
    DownloadProgress {
        request_id: u32,
        state: DownloadState,
        percent: f32,
        track_id: Option<u64>,
        message: String,
    },

    DeckState(DeckState),
    DeckPosition {
        deck: DeckId,
        playing: bool,
        position_s: f64,
        effective_tempo: f32,
        server_time_us: u64,
    },
    MixerState(MixerState),
    /// `track == None` means the deck is empty.
    TrackInfo {
        deck: DeckId,
        track: Option<TrackSummary>,
        beat_offset_s: f64,
    },
    Meters(Meters),
    WaveformRequest {
        request_id: u32,
        track_id: u64,
        kind: WaveformKind,
        start_bin: u32,
        bin_count: u32,
    },
    WaveformData {
        request_id: u32,
        track_id: u64,
        kind: WaveformKind,
        sample_rate: u32,
        samples_per_bin: u32,
        total_bins: u32,
        start_bin: u32,
        bins: Vec<WaveBin>,
    },

    CueStreamRequest {
        enable: bool,
        codec: CueCodec,
        sample_rate: u32,
        channels: u8,
        bitrate_kbps: u16,
        /// Other codecs the client can play, as [`CueCodec::accept_bit`]s. Appended after
        /// the first v1 release: 0 (only `codec`) when the peer doesn't send it.
        accept_codecs: u8,
        /// Echoed in the CueStreamConfig. Appended field: 0 when the peer doesn't send it.
        request_id: u32,
    },
    CueStreamConfig(CueStreamConfig),
    CueAudio {
        stream_id: u32,
        seq: u32,
        pts_samples: u64,
        payload: Vec<u8>,
    },

    Error {
        code: ErrorCode,
        ref_seq: u32,
        message: String,
    },
    Notice {
        level: NoticeLevel,
        message: String,
    },
}

/// A decoded frame: header sequence number + message.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub seq: u32,
    pub msg: Message,
}

#[derive(Debug, Error, PartialEq)]
pub enum CodecError {
    #[error("frame truncated")]
    Truncated,
    #[error("unknown message type 0x{0:04x}")]
    UnknownType(u16),
    #[error("invalid value for {0}")]
    InvalidValue(&'static str),
    #[error("string is not valid UTF-8")]
    InvalidUtf8,
    #[error("field too long: {0}")]
    TooLong(&'static str),
}

// ---------------------------------------------------------------------------------------
// Low-level writer / reader

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v)
    }
    fn bool(&mut self, v: bool) {
        self.0.push(v as u8)
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes())
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes())
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes())
    }
    /// `u16` byte length + UTF-8. Over-long strings are truncated at a char boundary.
    fn str(&mut self, s: &str) {
        let mut end = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
    }
    /// `u32` byte length + raw bytes.
    fn blob(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn opt_f64(&mut self, v: Option<f64>) {
        self.f64(v.unwrap_or(-1.0))
    }
    fn deck(&mut self, d: DeckId) {
        self.u8(d as u8)
    }
}

struct R<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> R<'a> {
    /// True when an appended (optional) field was not sent.
    fn at_end(&self) -> bool {
        self.pos == self.b.len()
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::Truncated)?;
        let s = self.b.get(self.pos..end).ok_or(CodecError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], CodecError> {
        Ok(self.take(N)?.try_into().expect("length checked"))
    }
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, CodecError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CodecError::InvalidValue("bool")),
        }
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    fn u32(&mut self) -> Result<u32, CodecError> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Result<u64, CodecError> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn f32(&mut self) -> Result<f32, CodecError> {
        Ok(f32::from_le_bytes(self.arr()?))
    }
    fn f64(&mut self) -> Result<f64, CodecError> {
        Ok(f64::from_le_bytes(self.arr()?))
    }
    fn str(&mut self) -> Result<String, CodecError> {
        let n = self.u16()? as usize;
        let bytes = self.take(n)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| CodecError::InvalidUtf8)
    }
    fn blob(&mut self) -> Result<Vec<u8>, CodecError> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn opt_f64(&mut self) -> Result<Option<f64>, CodecError> {
        let v = self.f64()?;
        Ok((v >= 0.0).then_some(v))
    }
    fn deck(&mut self) -> Result<DeckId, CodecError> {
        DeckId::from_index(self.u8()?).ok_or(CodecError::InvalidValue("deck"))
    }
}

macro_rules! e {
    ($r:expr, $ty:ident) => {
        $ty::from_u8($r.u8()?).ok_or(CodecError::InvalidValue(stringify!($ty)))?
    };
}

fn list_len(n: usize, what: &'static str) -> Result<u16, CodecError> {
    u16::try_from(n).map_err(|_| CodecError::TooLong(what))
}

// ---------------------------------------------------------------------------------------
// Composite field encoders

fn write_track(w: &mut W, t: &TrackSummary) {
    w.u64(t.id);
    w.str(&t.title);
    w.str(&t.artist);
    w.u32(t.duration_ms);
    w.f32(t.bpm.unwrap_or(0.0));
    w.u8(MusicalKey::opt_to_wire(t.key));
    w.u8(t.source as u8);
}

fn read_track(r: &mut R) -> Result<TrackSummary, CodecError> {
    Ok(TrackSummary {
        id: r.u64()?,
        title: r.str()?,
        artist: r.str()?,
        duration_ms: r.u32()?,
        bpm: Some(r.f32()?).filter(|b| *b > 0.0),
        key: MusicalKey::from_wire(r.u8()?),
        source: e!(r, TrackSource),
    })
}

const DS_PLAYING: u16 = 1 << 0;
const DS_LOOP_ACTIVE: u16 = 1 << 1;
const DS_SYNC: u16 = 1 << 2;
const DS_JOG_TOUCHED: u16 = 1 << 3;

fn write_deck_state(w: &mut W, s: &DeckState) {
    w.deck(s.deck);
    let mut flags = 0u16;
    if s.playing {
        flags |= DS_PLAYING;
    }
    if s.loop_active {
        flags |= DS_LOOP_ACTIVE;
    }
    if s.sync_enabled {
        flags |= DS_SYNC;
    }
    if s.jog_touched {
        flags |= DS_JOG_TOUCHED;
    }
    w.u16(flags);
    w.u64(s.track_id.unwrap_or(0));
    w.f64(s.position_s);
    w.f64(s.duration_s);
    w.f32(s.tempo_ratio);
    w.f32(s.pitch_position);
    w.u8(s.pitch_range_pct);
    w.f32(s.original_bpm.unwrap_or(0.0));
    w.f64(s.beat_offset_s);
    w.u8(MusicalKey::opt_to_wire(s.key));
    w.f64(s.cue_point_s);
    for c in &s.hot_cues {
        w.opt_f64(*c);
    }
    w.opt_f64(s.loop_in_s);
    w.opt_f64(s.loop_out_s);
    for fx in &s.fx {
        w.bool(fx.enabled);
        w.f32(fx.amount);
        w.f32(fx.beats);
    }
}

fn read_deck_state(r: &mut R) -> Result<DeckState, CodecError> {
    let deck = r.deck()?;
    let flags = r.u16()?;
    let track_id = Some(r.u64()?).filter(|id| *id != 0);
    let mut s = DeckState::empty(deck);
    s.track_id = track_id;
    s.playing = flags & DS_PLAYING != 0;
    s.loop_active = flags & DS_LOOP_ACTIVE != 0;
    s.sync_enabled = flags & DS_SYNC != 0;
    s.jog_touched = flags & DS_JOG_TOUCHED != 0;
    s.position_s = r.f64()?;
    s.duration_s = r.f64()?;
    s.tempo_ratio = r.f32()?;
    s.pitch_position = r.f32()?;
    s.pitch_range_pct = r.u8()?;
    s.original_bpm = Some(r.f32()?).filter(|b| *b > 0.0);
    s.beat_offset_s = r.f64()?;
    s.key = MusicalKey::from_wire(r.u8()?);
    s.cue_point_s = r.f64()?;
    for c in s.hot_cues.iter_mut() {
        *c = r.opt_f64()?;
    }
    s.loop_in_s = r.opt_f64()?;
    s.loop_out_s = r.opt_f64()?;
    for fx in s.fx.iter_mut() {
        fx.enabled = r.bool()?;
        fx.amount = r.f32()?;
        fx.beats = r.f32()?;
    }
    Ok(s)
}

fn write_mixer(w: &mut W, m: &MixerState) {
    w.f32(m.crossfader);
    w.u8(m.curve as u8);
    w.f32(m.master_volume);
    w.f32(m.headphone_mix);
    for c in &m.channels {
        w.f32(c.fader);
        w.f32(c.trim_db);
        for g in c.eq_db {
            w.f32(g);
        }
        w.f32(c.filter);
        w.bool(c.cue);
    }
}

fn read_mixer(r: &mut R) -> Result<MixerState, CodecError> {
    let mut m = MixerState {
        crossfader: r.f32()?,
        curve: e!(r, CrossfaderCurve),
        master_volume: r.f32()?,
        headphone_mix: r.f32()?,
        ..MixerState::default()
    };
    for c in m.channels.iter_mut() {
        c.fader = r.f32()?;
        c.trim_db = r.f32()?;
        for g in c.eq_db.iter_mut() {
            *g = r.f32()?;
        }
        c.filter = r.f32()?;
        c.cue = r.bool()?;
    }
    Ok(m)
}

// ---------------------------------------------------------------------------------------
// Public API

impl Message {
    /// Wire type code of this message.
    pub fn type_code(&self) -> u16 {
        use Message as M;
        match self {
            M::Hello(_) => msg::HELLO,
            M::HelloAck(_) => msg::HELLO_ACK,
            M::PairPin { .. } => msg::PAIR_PIN,
            M::PairResult { .. } => msg::PAIR_RESULT,
            M::Goodbye { .. } => msg::GOODBYE,
            M::ControlRole { .. } => msg::CONTROL_ROLE,
            M::TakeControl => msg::TAKE_CONTROL,
            M::Ping { .. } => msg::PING,
            M::Pong { .. } => msg::PONG,
            M::Control(c) => match c {
                ControlEvent::Transport { .. } => msg::TRANSPORT,
                ControlEvent::JogTouch { .. } => msg::JOG_TOUCH,
                ControlEvent::Jog { .. } => msg::JOG,
                ControlEvent::Pitch { .. } => msg::PITCH,
                ControlEvent::Seek { .. } => msg::SEEK,
                ControlEvent::Crossfader { .. } => msg::CROSSFADER,
                ControlEvent::CrossfaderCurve { .. } => msg::CROSSFADER_CURVE,
                ControlEvent::ChannelFader { .. } => msg::CHANNEL_FADER,
                ControlEvent::Trim { .. } => msg::TRIM,
                ControlEvent::Eq { .. } => msg::EQ,
                ControlEvent::Filter { .. } => msg::FILTER,
                ControlEvent::MasterVolume { .. } => msg::MASTER_VOLUME,
                ControlEvent::HeadphoneCue { .. } => msg::HEADPHONE_CUE,
                ControlEvent::HeadphoneMix { .. } => msg::HEADPHONE_MIX,
                ControlEvent::Fx { .. } => msg::FX,
                ControlEvent::HotCue { .. } => msg::HOT_CUE,
                ControlEvent::Loop { .. } => msg::LOOP,
                ControlEvent::Sync { .. } => msg::SYNC,
            },
            M::LibraryQuery { .. } => msg::LIBRARY_QUERY,
            M::LibraryResults { .. } => msg::LIBRARY_RESULTS,
            M::PlaylistsRequest { .. } => msg::PLAYLISTS_REQUEST,
            M::Playlists { .. } => msg::PLAYLISTS,
            M::PlaylistTracksRequest { .. } => msg::PLAYLIST_TRACKS_REQUEST,
            M::LoadTrack { .. } => msg::LOAD_TRACK,
            M::YouTubeSearch { .. } => msg::YOUTUBE_SEARCH,
            M::YouTubeResults { .. } => msg::YOUTUBE_RESULTS,
            M::YouTubeDownload { .. } => msg::YOUTUBE_DOWNLOAD,
            M::DownloadProgress { .. } => msg::DOWNLOAD_PROGRESS,
            M::DeckState(_) => msg::DECK_STATE,
            M::DeckPosition { .. } => msg::DECK_POSITION,
            M::MixerState(_) => msg::MIXER_STATE,
            M::TrackInfo { .. } => msg::TRACK_INFO,
            M::Meters(_) => msg::METERS,
            M::WaveformRequest { .. } => msg::WAVEFORM_REQUEST,
            M::WaveformData { .. } => msg::WAVEFORM_DATA,
            M::CueStreamRequest { .. } => msg::CUE_STREAM_REQUEST,
            M::CueStreamConfig(_) => msg::CUE_STREAM_CONFIG,
            M::CueAudio { .. } => msg::CUE_AUDIO,
            M::Error { .. } => msg::ERROR,
            M::Notice { .. } => msg::NOTICE,
        }
    }
}

/// Encode a frame into a fresh buffer.
pub fn encode(seq: u32, m: &Message) -> Result<Vec<u8>, CodecError> {
    let mut w = W(Vec::with_capacity(64));
    w.u16(m.type_code());
    w.u16(0); // flags: reserved, must be 0
    w.u32(seq);
    encode_payload(&mut w, m)?;
    Ok(w.0)
}

fn encode_payload(w: &mut W, m: &Message) -> Result<(), CodecError> {
    use Message as M;
    match m {
        M::Hello(h) => {
            w.u16(h.protocol_version);
            w.u16(h.min_protocol_version);
            w.0.extend_from_slice(&h.client_id);
            w.str(&h.device_name);
            w.str(&h.app_version);
            w.str(&h.pairing_token);
        }
        M::HelloAck(a) => {
            w.u16(a.protocol_version);
            w.0.extend_from_slice(&a.server_id);
            w.str(&a.server_name);
            w.str(&a.app_version);
            w.u8(a.status as u8);
            w.u32(a.session_id);
        }
        M::PairPin { pin } => w.str(pin),
        M::PairResult {
            success,
            token,
            attempts_remaining,
        } => {
            w.bool(*success);
            w.str(token);
            w.u8(*attempts_remaining);
        }
        M::Goodbye { reason, message } => {
            w.u8(*reason as u8);
            w.str(message);
        }
        M::ControlRole { role, controller } => {
            w.u8(*role as u8);
            w.str(controller);
        }
        M::TakeControl => {}
        M::Ping { client_time_us } => w.u64(*client_time_us),
        M::Pong {
            client_time_us,
            server_time_us,
        } => {
            w.u64(*client_time_us);
            w.u64(*server_time_us);
        }
        M::Control(c) => encode_control(w, c),
        M::LibraryQuery {
            request_id,
            query,
            offset,
            limit,
        } => {
            w.u32(*request_id);
            w.str(query);
            w.u32(*offset);
            w.u16(*limit);
        }
        M::LibraryResults {
            request_id,
            total,
            offset,
            tracks,
        } => {
            w.u32(*request_id);
            w.u32(*total);
            w.u32(*offset);
            w.u16(list_len(tracks.len(), "tracks")?);
            for t in tracks {
                write_track(w, t);
            }
        }
        M::PlaylistsRequest { request_id } => w.u32(*request_id),
        M::Playlists {
            request_id,
            playlists,
        } => {
            w.u32(*request_id);
            w.u16(list_len(playlists.len(), "playlists")?);
            for p in playlists {
                w.u64(p.id);
                w.str(&p.name);
                w.u32(p.track_count);
            }
        }
        M::PlaylistTracksRequest {
            request_id,
            playlist_id,
            offset,
            limit,
        } => {
            w.u32(*request_id);
            w.u64(*playlist_id);
            w.u32(*offset);
            w.u16(*limit);
        }
        M::LoadTrack { deck, track_id } => {
            w.deck(*deck);
            w.u64(*track_id);
        }
        M::YouTubeSearch {
            request_id,
            query,
            limit,
        } => {
            w.u32(*request_id);
            w.str(query);
            w.u8(*limit);
        }
        M::YouTubeResults {
            request_id,
            results,
        } => {
            w.u32(*request_id);
            w.u16(list_len(results.len(), "results")?);
            for r in results {
                w.str(&r.video_id);
                w.str(&r.url);
                w.str(&r.title);
                w.str(&r.uploader);
                w.u32(r.duration_s);
            }
        }
        M::YouTubeDownload { request_id, url } => {
            w.u32(*request_id);
            w.str(url);
        }
        M::DownloadProgress {
            request_id,
            state,
            percent,
            track_id,
            message,
        } => {
            w.u32(*request_id);
            w.u8(*state as u8);
            w.f32(*percent);
            w.u64(track_id.unwrap_or(0));
            w.str(message);
        }
        M::DeckState(s) => write_deck_state(w, s),
        M::DeckPosition {
            deck,
            playing,
            position_s,
            effective_tempo,
            server_time_us,
        } => {
            w.deck(*deck);
            w.bool(*playing);
            w.f64(*position_s);
            w.f32(*effective_tempo);
            w.u64(*server_time_us);
        }
        M::MixerState(m) => write_mixer(w, m),
        M::TrackInfo {
            deck,
            track,
            beat_offset_s,
        } => {
            w.deck(*deck);
            w.bool(track.is_some());
            if let Some(t) = track {
                write_track(w, t);
            }
            w.f64(*beat_offset_s);
        }
        M::Meters(m) => {
            w.f32(m.deck[0]);
            w.f32(m.deck[1]);
            w.f32(m.master_l);
            w.f32(m.master_r);
        }
        M::WaveformRequest {
            request_id,
            track_id,
            kind,
            start_bin,
            bin_count,
        } => {
            w.u32(*request_id);
            w.u64(*track_id);
            w.u8(*kind as u8);
            w.u32(*start_bin);
            w.u32(*bin_count);
        }
        M::WaveformData {
            request_id,
            track_id,
            kind,
            sample_rate,
            samples_per_bin,
            total_bins,
            start_bin,
            bins,
        } => {
            w.u32(*request_id);
            w.u64(*track_id);
            w.u8(*kind as u8);
            w.u32(*sample_rate);
            w.u32(*samples_per_bin);
            w.u32(*total_bins);
            w.u32(*start_bin);
            w.u32(u32::try_from(bins.len()).map_err(|_| CodecError::TooLong("bins"))?);
            for b in bins {
                w.0.extend_from_slice(&[b.peak, b.low, b.mid, b.high]);
            }
        }
        M::CueStreamRequest {
            enable,
            codec,
            sample_rate,
            channels,
            bitrate_kbps,
            accept_codecs,
            request_id,
        } => {
            w.bool(*enable);
            w.u8(*codec as u8);
            w.u32(*sample_rate);
            w.u8(*channels);
            w.u16(*bitrate_kbps);
            w.u8(*accept_codecs);
            w.u32(*request_id);
        }
        M::CueStreamConfig(c) => {
            w.bool(c.accepted);
            w.u32(c.stream_id);
            w.u8(c.codec as u8);
            w.u32(c.sample_rate);
            w.u8(c.channels);
            w.u16(c.bitrate_kbps);
            w.u16(c.frames_per_packet);
            w.u16(list_len(c.codec_config.len(), "codec_config")?);
            w.0.extend_from_slice(&c.codec_config);
            w.str(&c.reason);
            w.u32(c.request_id);
        }
        M::CueAudio {
            stream_id,
            seq,
            pts_samples,
            payload,
        } => {
            w.u32(*stream_id);
            w.u32(*seq);
            w.u64(*pts_samples);
            w.blob(payload);
        }
        M::Error {
            code,
            ref_seq,
            message,
        } => {
            w.u16(*code as u16);
            w.u32(*ref_seq);
            w.str(message);
        }
        M::Notice { level, message } => {
            w.u8(*level as u8);
            w.str(message);
        }
    }
    Ok(())
}

fn encode_control(w: &mut W, c: &ControlEvent) {
    use ControlEvent as C;
    match *c {
        C::Transport { deck, action } => {
            w.deck(deck);
            w.u8(action as u8);
        }
        C::JogTouch { deck, touched } => {
            w.deck(deck);
            w.bool(touched);
        }
        C::Jog {
            deck,
            mode,
            delta_revs,
        } => {
            w.deck(deck);
            w.u8(mode as u8);
            w.f32(delta_revs);
        }
        C::Pitch {
            deck,
            position,
            range_pct,
        } => {
            w.deck(deck);
            w.f32(position);
            w.u8(range_pct);
        }
        C::Seek { deck, position_s } => {
            w.deck(deck);
            w.f64(position_s);
        }
        C::Crossfader { position } => w.f32(position),
        C::CrossfaderCurve { curve } => w.u8(curve as u8),
        C::ChannelFader { deck, value } => {
            w.deck(deck);
            w.f32(value);
        }
        C::Trim { deck, gain_db } => {
            w.deck(deck);
            w.f32(gain_db);
        }
        C::Eq {
            deck,
            band,
            gain_db,
        } => {
            w.deck(deck);
            w.u8(band as u8);
            w.f32(gain_db);
        }
        C::Filter { deck, value } => {
            w.deck(deck);
            w.f32(value);
        }
        C::MasterVolume { value } => w.f32(value),
        C::HeadphoneCue { deck, enabled } => {
            w.deck(deck);
            w.bool(enabled);
        }
        C::HeadphoneMix { value } => w.f32(value),
        C::Fx {
            deck,
            kind,
            action,
            amount,
            beats,
        } => {
            w.deck(deck);
            w.u8(kind as u8);
            w.u8(action as u8);
            w.f32(amount);
            w.f32(beats);
        }
        C::HotCue {
            deck,
            index,
            action,
        } => {
            w.deck(deck);
            w.u8(index);
            w.u8(action as u8);
        }
        C::Loop {
            deck,
            action,
            beats,
        } => {
            w.deck(deck);
            w.u8(action as u8);
            w.f32(beats);
        }
        C::Sync { deck, action } => {
            w.deck(deck);
            w.u8(action as u8);
        }
    }
}

/// Decode one frame. Trailing payload bytes beyond the known layout are ignored.
/// Unknown message types yield [`CodecError::UnknownType`]; receivers should ignore those.
pub fn decode(bytes: &[u8]) -> Result<Frame, CodecError> {
    let mut r = R { b: bytes, pos: 0 };
    let ty = r.u16()?;
    let _flags = r.u16()?;
    let seq = r.u32()?;
    let msg = decode_payload(ty, &mut r)?;
    Ok(Frame { seq, msg })
}

fn decode_payload(ty: u16, r: &mut R) -> Result<Message, CodecError> {
    use ControlEvent as C;
    use Message as M;
    Ok(match ty {
        msg::HELLO => M::Hello(Hello {
            protocol_version: r.u16()?,
            min_protocol_version: r.u16()?,
            client_id: r.arr()?,
            device_name: r.str()?,
            app_version: r.str()?,
            pairing_token: r.str()?,
        }),
        msg::HELLO_ACK => M::HelloAck(HelloAck {
            protocol_version: r.u16()?,
            server_id: r.arr()?,
            server_name: r.str()?,
            app_version: r.str()?,
            status: e!(r, HelloStatus),
            session_id: r.u32()?,
        }),
        msg::PAIR_PIN => M::PairPin { pin: r.str()? },
        msg::PAIR_RESULT => M::PairResult {
            success: r.bool()?,
            token: r.str()?,
            attempts_remaining: r.u8()?,
        },
        msg::GOODBYE => M::Goodbye {
            reason: e!(r, GoodbyeReason),
            message: r.str()?,
        },
        msg::CONTROL_ROLE => M::ControlRole {
            role: e!(r, ControlRole),
            controller: r.str()?,
        },
        msg::TAKE_CONTROL => M::TakeControl,
        msg::PING => M::Ping {
            client_time_us: r.u64()?,
        },
        msg::PONG => M::Pong {
            client_time_us: r.u64()?,
            server_time_us: r.u64()?,
        },

        msg::TRANSPORT => M::Control(C::Transport {
            deck: r.deck()?,
            action: e!(r, TransportAction),
        }),
        msg::JOG_TOUCH => M::Control(C::JogTouch {
            deck: r.deck()?,
            touched: r.bool()?,
        }),
        msg::JOG => M::Control(C::Jog {
            deck: r.deck()?,
            mode: e!(r, JogMode),
            delta_revs: r.f32()?,
        }),
        msg::PITCH => M::Control(C::Pitch {
            deck: r.deck()?,
            position: r.f32()?,
            range_pct: r.u8()?,
        }),
        msg::SEEK => M::Control(C::Seek {
            deck: r.deck()?,
            position_s: r.f64()?,
        }),
        msg::CROSSFADER => M::Control(C::Crossfader { position: r.f32()? }),
        msg::CROSSFADER_CURVE => M::Control(C::CrossfaderCurve {
            curve: e!(r, CrossfaderCurve),
        }),
        msg::CHANNEL_FADER => M::Control(C::ChannelFader {
            deck: r.deck()?,
            value: r.f32()?,
        }),
        msg::TRIM => M::Control(C::Trim {
            deck: r.deck()?,
            gain_db: r.f32()?,
        }),
        msg::EQ => M::Control(C::Eq {
            deck: r.deck()?,
            band: e!(r, EqBand),
            gain_db: r.f32()?,
        }),
        msg::FILTER => M::Control(C::Filter {
            deck: r.deck()?,
            value: r.f32()?,
        }),
        msg::MASTER_VOLUME => M::Control(C::MasterVolume { value: r.f32()? }),
        msg::HEADPHONE_CUE => M::Control(C::HeadphoneCue {
            deck: r.deck()?,
            enabled: r.bool()?,
        }),
        msg::HEADPHONE_MIX => M::Control(C::HeadphoneMix { value: r.f32()? }),
        msg::FX => M::Control(C::Fx {
            deck: r.deck()?,
            kind: e!(r, FxKind),
            action: e!(r, FxAction),
            amount: r.f32()?,
            beats: r.f32()?,
        }),
        msg::HOT_CUE => {
            let deck = r.deck()?;
            let index = r.u8()?;
            if index as usize >= NUM_HOT_CUES {
                return Err(CodecError::InvalidValue("hot cue index"));
            }
            M::Control(C::HotCue {
                deck,
                index,
                action: e!(r, HotCueAction),
            })
        }
        msg::LOOP => M::Control(C::Loop {
            deck: r.deck()?,
            action: e!(r, LoopAction),
            beats: r.f32()?,
        }),
        msg::SYNC => M::Control(C::Sync {
            deck: r.deck()?,
            action: e!(r, SyncAction),
        }),

        msg::LIBRARY_QUERY => M::LibraryQuery {
            request_id: r.u32()?,
            query: r.str()?,
            offset: r.u32()?,
            limit: r.u16()?,
        },
        msg::LIBRARY_RESULTS => {
            let request_id = r.u32()?;
            let total = r.u32()?;
            let offset = r.u32()?;
            let n = r.u16()?;
            let tracks = (0..n).map(|_| read_track(r)).collect::<Result<_, _>>()?;
            M::LibraryResults {
                request_id,
                total,
                offset,
                tracks,
            }
        }
        msg::PLAYLISTS_REQUEST => M::PlaylistsRequest {
            request_id: r.u32()?,
        },
        msg::PLAYLISTS => {
            let request_id = r.u32()?;
            let n = r.u16()?;
            let playlists = (0..n)
                .map(|_| {
                    Ok(PlaylistSummary {
                        id: r.u64()?,
                        name: r.str()?,
                        track_count: r.u32()?,
                    })
                })
                .collect::<Result<_, CodecError>>()?;
            M::Playlists {
                request_id,
                playlists,
            }
        }
        msg::PLAYLIST_TRACKS_REQUEST => M::PlaylistTracksRequest {
            request_id: r.u32()?,
            playlist_id: r.u64()?,
            offset: r.u32()?,
            limit: r.u16()?,
        },
        msg::LOAD_TRACK => M::LoadTrack {
            deck: r.deck()?,
            track_id: r.u64()?,
        },
        msg::YOUTUBE_SEARCH => M::YouTubeSearch {
            request_id: r.u32()?,
            query: r.str()?,
            limit: r.u8()?,
        },
        msg::YOUTUBE_RESULTS => {
            let request_id = r.u32()?;
            let n = r.u16()?;
            let results = (0..n)
                .map(|_| {
                    Ok(YouTubeResult {
                        video_id: r.str()?,
                        url: r.str()?,
                        title: r.str()?,
                        uploader: r.str()?,
                        duration_s: r.u32()?,
                    })
                })
                .collect::<Result<_, CodecError>>()?;
            M::YouTubeResults {
                request_id,
                results,
            }
        }
        msg::YOUTUBE_DOWNLOAD => M::YouTubeDownload {
            request_id: r.u32()?,
            url: r.str()?,
        },
        msg::DOWNLOAD_PROGRESS => M::DownloadProgress {
            request_id: r.u32()?,
            state: e!(r, DownloadState),
            percent: r.f32()?,
            track_id: Some(r.u64()?).filter(|id| *id != 0),
            message: r.str()?,
        },

        msg::DECK_STATE => M::DeckState(read_deck_state(r)?),
        msg::DECK_POSITION => M::DeckPosition {
            deck: r.deck()?,
            playing: r.bool()?,
            position_s: r.f64()?,
            effective_tempo: r.f32()?,
            server_time_us: r.u64()?,
        },
        msg::MIXER_STATE => M::MixerState(read_mixer(r)?),
        msg::TRACK_INFO => {
            let deck = r.deck()?;
            let track = if r.bool()? {
                Some(read_track(r)?)
            } else {
                None
            };
            M::TrackInfo {
                deck,
                track,
                beat_offset_s: r.f64()?,
            }
        }
        msg::METERS => M::Meters(Meters {
            deck: [r.f32()?, r.f32()?],
            master_l: r.f32()?,
            master_r: r.f32()?,
        }),
        msg::WAVEFORM_REQUEST => M::WaveformRequest {
            request_id: r.u32()?,
            track_id: r.u64()?,
            kind: e!(r, WaveformKind),
            start_bin: r.u32()?,
            bin_count: r.u32()?,
        },
        msg::WAVEFORM_DATA => {
            let request_id = r.u32()?;
            let track_id = r.u64()?;
            let kind = e!(r, WaveformKind);
            let sample_rate = r.u32()?;
            let samples_per_bin = r.u32()?;
            let total_bins = r.u32()?;
            let start_bin = r.u32()?;
            let n = r.u32()? as usize;
            let raw = r.take(n.checked_mul(4).ok_or(CodecError::Truncated)?)?;
            let bins = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| WaveBin {
                    peak: c[0],
                    low: c[1],
                    mid: c[2],
                    high: c[3],
                })
                .collect();
            M::WaveformData {
                request_id,
                track_id,
                kind,
                sample_rate,
                samples_per_bin,
                total_bins,
                start_bin,
                bins,
            }
        }

        msg::CUE_STREAM_REQUEST => M::CueStreamRequest {
            enable: r.bool()?,
            codec: e!(r, CueCodec),
            sample_rate: r.u32()?,
            channels: r.u8()?,
            bitrate_kbps: r.u16()?,
            accept_codecs: if r.at_end() { 0 } else { r.u8()? },
            request_id: if r.at_end() { 0 } else { r.u32()? },
        },
        msg::CUE_STREAM_CONFIG => M::CueStreamConfig(CueStreamConfig {
            accepted: r.bool()?,
            stream_id: r.u32()?,
            codec: e!(r, CueCodec),
            sample_rate: r.u32()?,
            channels: r.u8()?,
            bitrate_kbps: r.u16()?,
            frames_per_packet: r.u16()?,
            codec_config: {
                let n = r.u16()? as usize;
                r.take(n)?.to_vec()
            },
            reason: r.str()?,
            request_id: if r.at_end() { 0 } else { r.u32()? },
        }),
        msg::CUE_AUDIO => M::CueAudio {
            stream_id: r.u32()?,
            seq: r.u32()?,
            pts_samples: r.u64()?,
            payload: r.blob()?,
        },

        msg::ERROR => M::Error {
            code: ErrorCode::from_u16(r.u16()?).ok_or(CodecError::InvalidValue("ErrorCode"))?,
            ref_seq: r.u32()?,
            message: r.str()?,
        },
        msg::NOTICE => M::Notice {
            level: e!(r, NoticeLevel),
            message: r.str()?,
        },
        other => return Err(CodecError::UnknownType(other)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track() -> TrackSummary {
        TrackSummary {
            id: 42,
            title: "Strobe (Original Mix) — ünïcode".into(),
            artist: "Some Artist".into(),
            duration_ms: 634_000,
            bpm: Some(128.0),
            key: MusicalKey::parse_camelot("8A"),
            source: TrackSource::YouTube,
        }
    }

    fn all_messages() -> Vec<Message> {
        use ControlEvent as C;
        let mut ds = DeckState::empty(DeckId::B);
        ds.track_id = Some(7);
        ds.playing = true;
        ds.loop_active = true;
        ds.jog_touched = true;
        ds.position_s = 12.5;
        ds.duration_s = 300.25;
        ds.tempo_ratio = 1.04;
        ds.pitch_position = 0.5;
        ds.original_bpm = Some(124.0);
        ds.beat_offset_s = 0.123;
        ds.key = MusicalKey::parse_camelot("11B");
        ds.cue_point_s = 3.0;
        ds.hot_cues[0] = Some(1.5);
        ds.hot_cues[7] = Some(250.0);
        ds.loop_in_s = Some(10.0);
        ds.loop_out_s = Some(11.9);
        ds.fx[0] = FxSlotState {
            enabled: true,
            amount: 0.3,
            beats: 0.75,
        };
        let mut mixer = MixerState {
            crossfader: -0.25,
            curve: CrossfaderCurve::Sharp,
            ..Default::default()
        };
        mixer.channels[1].eq_db = [-26.0, 1.5, 6.0];
        mixer.channels[0].cue = true;
        let d = DeckId::A;
        vec![
            Message::Hello(Hello {
                protocol_version: 1,
                min_protocol_version: 1,
                client_id: [9; 16],
                device_name: "Henry's iPad".into(),
                app_version: "0.1.0".into(),
                pairing_token: String::new(),
            }),
            Message::HelloAck(HelloAck {
                protocol_version: 1,
                server_id: [3; 16],
                server_name: "Studio Mac".into(),
                app_version: "0.1.0".into(),
                status: HelloStatus::PinRequired,
                session_id: 77,
            }),
            Message::PairPin {
                pin: "012345".into(),
            },
            Message::PairResult {
                success: true,
                token: "abc".into(),
                attempts_remaining: 5,
            },
            Message::Goodbye {
                reason: GoodbyeReason::Timeout,
                message: "bye".into(),
            },
            Message::Ping {
                client_time_us: 123_456_789,
            },
            Message::Pong {
                client_time_us: 1,
                server_time_us: u64::MAX,
            },
            Message::Control(C::Transport {
                deck: d,
                action: TransportAction::CueDown,
            }),
            Message::Control(C::JogTouch {
                deck: d,
                touched: true,
            }),
            Message::Control(C::Jog {
                deck: d,
                mode: JogMode::Scratch,
                delta_revs: -0.0625,
            }),
            Message::Control(C::Pitch {
                deck: d,
                position: -0.3,
                range_pct: 16,
            }),
            Message::Control(C::Seek {
                deck: d,
                position_s: 61.25,
            }),
            Message::Control(C::Crossfader { position: 0.9 }),
            Message::Control(C::CrossfaderCurve {
                curve: CrossfaderCurve::Linear,
            }),
            Message::Control(C::ChannelFader {
                deck: d,
                value: 0.7,
            }),
            Message::Control(C::Trim {
                deck: d,
                gain_db: -3.0,
            }),
            Message::Control(C::Eq {
                deck: d,
                band: EqBand::High,
                gain_db: -26.0,
            }),
            Message::Control(C::Filter {
                deck: d,
                value: -0.5,
            }),
            Message::Control(C::MasterVolume { value: 0.8 }),
            Message::Control(C::HeadphoneCue {
                deck: d,
                enabled: true,
            }),
            Message::Control(C::HeadphoneMix { value: 0.25 }),
            Message::Control(C::Fx {
                deck: d,
                kind: FxKind::Reverb,
                action: FxAction::Toggle,
                amount: 0.4,
                beats: 2.0,
            }),
            Message::Control(C::HotCue {
                deck: d,
                index: 7,
                action: HotCueAction::Clear,
            }),
            Message::Control(C::Loop {
                deck: d,
                action: LoopAction::AutoBeat,
                beats: 4.0,
            }),
            Message::Control(C::Sync {
                deck: d,
                action: SyncAction::BeatMatchOnce,
            }),
            Message::LibraryQuery {
                request_id: 5,
                query: "daft".into(),
                offset: 10,
                limit: 50,
            },
            Message::LibraryResults {
                request_id: 5,
                total: 1,
                offset: 0,
                tracks: vec![sample_track()],
            },
            Message::PlaylistsRequest { request_id: 6 },
            Message::Playlists {
                request_id: 6,
                playlists: vec![PlaylistSummary {
                    id: 1,
                    name: "Warmup".into(),
                    track_count: 12,
                }],
            },
            Message::PlaylistTracksRequest {
                request_id: 7,
                playlist_id: 1,
                offset: 0,
                limit: 100,
            },
            Message::LoadTrack {
                deck: DeckId::B,
                track_id: 42,
            },
            Message::YouTubeSearch {
                request_id: 8,
                query: "deadmau5 strobe".into(),
                limit: 10,
            },
            Message::YouTubeResults {
                request_id: 8,
                results: vec![YouTubeResult {
                    video_id: "tKi9Z-f6qX4".into(),
                    url: "https://www.youtube.com/watch?v=tKi9Z-f6qX4".into(),
                    title: "Strobe".into(),
                    uploader: "deadmau5".into(),
                    duration_s: 634,
                }],
            },
            Message::YouTubeDownload {
                request_id: 9,
                url: "https://youtu.be/x".into(),
            },
            Message::DownloadProgress {
                request_id: 9,
                state: DownloadState::Done,
                percent: 100.0,
                track_id: Some(43),
                message: "ok".into(),
            },
            Message::DeckState(ds),
            Message::DeckState(DeckState::empty(DeckId::A)),
            Message::DeckPosition {
                deck: d,
                playing: true,
                position_s: 33.3,
                effective_tempo: 1.02,
                server_time_us: 99,
            },
            Message::MixerState(mixer),
            Message::TrackInfo {
                deck: d,
                track: Some(sample_track()),
                beat_offset_s: 0.05,
            },
            Message::TrackInfo {
                deck: d,
                track: None,
                beat_offset_s: 0.0,
            },
            Message::Meters(Meters {
                deck: [0.5, 0.25],
                master_l: 0.9,
                master_r: 0.8,
            }),
            Message::WaveformRequest {
                request_id: 10,
                track_id: 42,
                kind: WaveformKind::Detail,
                start_bin: 1000,
                bin_count: 4096,
            },
            Message::WaveformData {
                request_id: 10,
                track_id: 42,
                kind: WaveformKind::Overview,
                sample_rate: 44100,
                samples_per_bin: 512,
                total_bins: 3,
                start_bin: 0,
                bins: vec![
                    WaveBin {
                        peak: 255,
                        low: 1,
                        mid: 2,
                        high: 3,
                    },
                    WaveBin::default(),
                    WaveBin {
                        peak: 9,
                        low: 8,
                        mid: 7,
                        high: 6,
                    },
                ],
            },
            Message::CueStreamRequest {
                enable: true,
                codec: CueCodec::Opus,
                sample_rate: 48000,
                channels: 2,
                bitrate_kbps: 128,
                accept_codecs: CueCodec::PcmS16.accept_bit(),
                request_id: 12,
            },
            Message::CueStreamConfig(CueStreamConfig {
                accepted: false,
                stream_id: 0,
                codec: CueCodec::Opus,
                sample_rate: 48000,
                channels: 2,
                bitrate_kbps: 128,
                frames_per_packet: 480,
                codec_config: b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0".to_vec(),
                reason: "not yet".into(),
                request_id: 12,
            }),
            Message::CueAudio {
                stream_id: 1,
                seq: 2,
                pts_samples: 3,
                payload: vec![1, 2, 3, 4, 5],
            },
            Message::Error {
                code: ErrorCode::NotPaired,
                ref_seq: 4,
                message: "pair first".into(),
            },
            Message::Notice {
                level: NoticeLevel::Warning,
                message: "low disk".into(),
            },
            Message::ControlRole {
                role: ControlRole::Viewer,
                controller: "Henry's iPad".into(),
            },
            Message::TakeControl,
        ]
    }

    #[test]
    fn every_message_roundtrips() {
        for (i, m) in all_messages().into_iter().enumerate() {
            let bytes = encode(i as u32, &m).unwrap();
            let f = decode(&bytes).unwrap_or_else(|e| panic!("decode {m:?}: {e}"));
            assert_eq!(f.seq, i as u32);
            assert_eq!(f.msg, m);
        }
    }

    #[test]
    fn every_control_variant_is_covered() {
        // Guards against adding a ControlEvent without a distinct type code.
        let mut codes: Vec<u16> = all_messages().iter().map(|m| m.type_code()).collect();
        let n = codes.len();
        codes.sort();
        codes.dedup();
        // DeckState and TrackInfo appear twice in the sample list.
        assert_eq!(codes.len(), n - 2);
    }

    #[test]
    fn trailing_bytes_are_ignored_for_forward_compat() {
        for m in all_messages() {
            let mut bytes = encode(1, &m).unwrap();
            bytes.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
            assert_eq!(decode(&bytes).unwrap().msg, m);
        }
    }

    #[test]
    fn every_truncation_is_an_error_not_a_panic() {
        for m in all_messages() {
            let bytes = encode(1, &m).unwrap();
            for cut in 0..bytes.len() {
                // Appended fields: frames that end before them are valid (tested below).
                let missing = bytes.len() - cut;
                match m {
                    Message::CueStreamRequest { .. } if missing == 4 || missing == 5 => continue,
                    Message::CueStreamConfig(_) if missing == 4 => continue,
                    _ => {}
                }
                // Everything else is mandatory, so any strict prefix must fail cleanly.
                if let Ok(f) = decode(&bytes[..cut]) {
                    panic!(
                        "truncated frame ({cut}/{}) decoded as {:?}",
                        bytes.len(),
                        f.msg
                    );
                }
            }
        }
    }

    /// Payload sizes stated in PROTOCOL.md §9.
    #[test]
    fn fixed_payload_sizes_match_spec() {
        let len = |m: Message| encode(1, &m).unwrap().len() - HEADER_LEN;
        assert_eq!(len(Message::DeckState(DeckState::empty(DeckId::A))), 173);
        assert_eq!(len(Message::MixerState(MixerState::default())), 63);
        assert_eq!(
            len(Message::DeckPosition {
                deck: DeckId::A,
                playing: true,
                position_s: 0.0,
                effective_tempo: 1.0,
                server_time_us: 0
            }),
            22
        );
        assert_eq!(len(Message::Meters(Meters::default())), 16);
    }

    #[test]
    fn golden_bytes_crossfader() {
        let b = encode(
            0x0102_0304,
            &Message::Control(ControlEvent::Crossfader { position: 1.0 }),
        )
        .unwrap();
        assert_eq!(
            b,
            vec![
                0x10, 0x01, 0x00, 0x00, 0x04, 0x03, 0x02, 0x01, 0x00, 0x00, 0x80, 0x3F
            ]
        );
    }

    #[test]
    fn golden_bytes_transport_and_jog() {
        let b = encode(
            1,
            &Message::Control(ControlEvent::Transport {
                deck: DeckId::B,
                action: TransportAction::Play,
            }),
        )
        .unwrap();
        assert_eq!(b, vec![0x00, 0x01, 0, 0, 1, 0, 0, 0, 0x01, 0x00]);
        let b = encode(
            2,
            &Message::Control(ControlEvent::Jog {
                deck: DeckId::A,
                mode: JogMode::Scratch,
                delta_revs: -0.5,
            }),
        )
        .unwrap();
        assert_eq!(
            b,
            vec![
                0x02, 0x01, 0, 0, 2, 0, 0, 0, 0x00, 0x01, 0x00, 0x00, 0x00, 0xBF
            ]
        );
    }

    #[test]
    fn golden_bytes_pair_pin() {
        let b = encode(
            3,
            &Message::PairPin {
                pin: "123456".into(),
            },
        )
        .unwrap();
        assert_eq!(
            b,
            vec![
                0x03, 0x00, 0, 0, 3, 0, 0, 0, 6, 0, b'1', b'2', b'3', b'4', b'5', b'6'
            ]
        );
    }

    #[test]
    fn golden_bytes_cue_stream_request() {
        let opus = |accept_codecs, request_id| Message::CueStreamRequest {
            enable: true,
            codec: CueCodec::Opus,
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: 128,
            accept_codecs,
            request_id,
        };
        let pcm = CueCodec::PcmS16.accept_bit();
        let b = encode(4, &opus(pcm, 7)).unwrap();
        assert_eq!(
            b,
            vec![
                0x00, 0x04, 0, 0, 4, 0, 0, 0, 1, 2, 0x80, 0xBB, 0, 0, 2, 0x80, 0, 0x02, 7, 0, 0, 0
            ]
        );
        // Clients that predate `request_id`, and those that predate `accept_codecs` as well.
        assert_eq!(decode(&b[..b.len() - 4]).unwrap().msg, opus(pcm, 0));
        assert_eq!(decode(&b[..b.len() - 5]).unwrap().msg, opus(0, 0));
        // Codec 0 is retired and unassigned numbers are unknown: both are malformed.
        for codec in [0, 3] {
            let mut bad = b.clone();
            bad[9] = codec;
            assert!(matches!(decode(&bad), Err(CodecError::InvalidValue(_))));
        }
    }

    /// PROTOCOL.md §10.3 example: Opus config with its 19-byte OpusHead.
    #[test]
    fn golden_bytes_opus_config() {
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 2, 0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        let cfg = Message::CueStreamConfig(CueStreamConfig {
            accepted: true,
            stream_id: 1,
            codec: CueCodec::Opus,
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: 128,
            frames_per_packet: 480,
            codec_config: head.clone(),
            reason: String::new(),
            request_id: 7,
        });
        let mut want = vec![
            0x01, 0x04, 0, 0, 5, 0, 0, 0, 1, 1, 0, 0, 0, 2, 0x80, 0xBB, 0, 0, 2, 0x80, 0, 0xE0,
            0x01, 0x13, 0,
        ];
        want.extend_from_slice(&head);
        want.extend_from_slice(&[0, 0, 7, 0, 0, 0]);
        assert_eq!(encode(5, &cfg).unwrap(), want);
        assert_eq!(decode(&want).unwrap().msg, cfg);
    }

    #[test]
    fn golden_bytes_control_role() {
        let role = Message::ControlRole {
            role: ControlRole::Viewer,
            controller: "iPad".into(),
        };
        assert_eq!(
            encode(6, &role).unwrap(),
            [0x06, 0, 0, 0, 6, 0, 0, 0, 0, 4, 0, b'i', b'P', b'a', b'd']
        );
        assert_eq!(
            encode(7, &Message::TakeControl).unwrap(),
            [0x07, 0, 0, 0, 7, 0, 0, 0]
        );
    }

    #[test]
    fn rejects_bad_enums_and_unknown_types() {
        // Unknown type
        assert_eq!(
            decode(&[0xEE, 0xEE, 0, 0, 0, 0, 0, 0]),
            Err(CodecError::UnknownType(0xEEEE))
        );
        // Transport with deck 2
        assert_eq!(
            decode(&[0x00, 0x01, 0, 0, 0, 0, 0, 0, 2, 0]),
            Err(CodecError::InvalidValue("deck"))
        );
        // Transport with action 99
        assert!(matches!(
            decode(&[0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 99]),
            Err(CodecError::InvalidValue(_))
        ));
        // Hot cue index 8
        assert!(matches!(
            decode(&[0x30, 0x01, 0, 0, 0, 0, 0, 0, 0, 8, 0]),
            Err(CodecError::InvalidValue(_))
        ));
        // bool = 2
        assert_eq!(
            decode(&[0x01, 0x01, 0, 0, 0, 0, 0, 0, 0, 2]),
            Err(CodecError::InvalidValue("bool"))
        );
        // invalid utf-8
        assert_eq!(
            decode(&[0x03, 0x00, 0, 0, 0, 0, 0, 0, 1, 0, 0xFF]),
            Err(CodecError::InvalidUtf8)
        );
    }

    #[test]
    fn huge_declared_lengths_do_not_allocate_or_panic() {
        // WaveformData claiming u32::MAX bins.
        let mut b = vec![0x11, 0x03, 0, 0, 0, 0, 0, 0];
        b.extend_from_slice(&[0; 4 + 8 + 1 + 4 + 4 + 4 + 4]);
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&b), Err(CodecError::Truncated));
    }
}
