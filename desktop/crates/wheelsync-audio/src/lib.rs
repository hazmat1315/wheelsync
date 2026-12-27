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
//! * [`master_tap`] — lock-free feed of the master mix + deck states (practice recording).
//! * [`stream`] — play a remote file while it downloads (incremental decode, reconnect, seek).
//! * [`output`] — sinks: in-memory, WAV file, paced null output, cpal (feature `cpal`), and
//!   the [`output::RecordingTap`] that writes a practice mix to disk.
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
pub mod master_tap;
pub mod output;
pub mod stream;

pub use cue_tap::{CueBlock, CueTap, TapClosed};
pub use deck::{DeckAudio, DeckTrack};
pub use decode::{AudioBuffer, DecodeError, decode_file, decode_file_chunked};
pub use engine::{
    AnalysisSource, Engine, EngineHandle, EngineSnapshot, HotCueChange, InputCounts, InputSource,
    LoggedEvent, PreparedTrack, TrackMeta, analyse_file, prepare_track,
};
pub use master_tap::{DeckFrame, MasterBlock, MasterTap, MasterTapClosed};
pub use stream::{
    DEFAULT_BUFFER_TARGET_S, FetchResponse, RangeFetcher, StreamBuffer, StreamError, StreamHandle,
    StreamOptions, StreamState, StreamStatus, start_stream, start_stream_with_status,
};
