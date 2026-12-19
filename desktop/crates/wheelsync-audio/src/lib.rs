//! Wheelsync audio engine.
//!
//! * [`decode`] — file → in-memory stereo `f32` [`AudioBuffer`] (symphonia, pure Rust).
//! * [`analysis`] — BPM / beat-phase estimation and waveform summaries.
//! * [`key`] — musical key detection (chroma + key profiles).
//! * [`dsp`] — biquads (RBJ cookbook), smoothing, crossfader curves, soft clipper.
//! * [`fx`] — echo, reverb, filter sweep (beat-loop lives in the deck).
//! * [`deck`] — sample-accurate player: play/pause/CDJ cue/seek/loops/hot cues/jog.
//! * [`engine`] — two decks + mixer; lock-free command queue in, snapshot out.
//! * [`cue_tap`] — lock-free feed of the headphone cue mix to other threads.
//! * [`stream`] — play a remote file while it downloads (incremental decode, reconnect, seek).
//! * [`output`] — sinks: in-memory, paced null output, and cpal (feature `cpal`).
//!
//! Real-time rules for code on the render path: no allocation, no blocking locks, no I/O.

pub mod analysis;
pub mod cue_tap;
pub mod deck;
pub mod decode;
pub mod dsp;
pub mod engine;
pub mod features;
pub mod fx;
pub mod key;
pub mod output;
pub mod stream;

pub use cue_tap::{CueBlock, CueTap, TapClosed};
pub use deck::{DeckAudio, DeckTrack};
pub use decode::{AudioBuffer, DecodeError, decode_file};
pub use engine::{
    AnalysisSource, Engine, EngineHandle, EngineSnapshot, HotCueChange, InputCounts, PreparedTrack,
    TrackMeta, analyse_file, prepare_track,
};
pub use stream::{
    DEFAULT_BUFFER_TARGET_S, FetchResponse, RangeFetcher, StreamBuffer, StreamError, StreamHandle,
    StreamOptions, StreamState, StreamStatus, start_stream, start_stream_with_status,
};
