//! Wheelsync audio engine.
//!
//! * [`decode`] — file → in-memory stereo `f32` [`AudioBuffer`] (symphonia, pure Rust).
//! * [`analysis`] — BPM / beat-phase estimation and waveform summaries.
//! * [`dsp`] — biquads (RBJ cookbook), smoothing, crossfader curves, soft clipper.
//! * [`fx`] — echo, reverb, filter sweep (beat-loop lives in the deck).
//! * [`deck`] — sample-accurate player: play/pause/CDJ cue/seek/loops/hot cues/jog.
//! * [`engine`] — two decks + mixer; lock-free command queue in, snapshot out.
//! * [`output`] — sinks: in-memory, paced null output, and cpal (feature `cpal`).
//!
//! Real-time rules for code on the render path: no allocation, no blocking locks, no I/O.

pub mod analysis;
pub mod deck;
pub mod decode;
pub mod dsp;
pub mod engine;
pub mod fx;
pub mod output;

pub use decode::{AudioBuffer, DecodeError, decode_file};
pub use engine::{Engine, EngineHandle, EngineSnapshot, PreparedTrack, TrackMeta, prepare_track};
