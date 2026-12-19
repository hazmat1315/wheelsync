//! Wheelsync Auto-DJ ("Automix"): plays a set by itself, offline and deterministically.
//!
//! * [`select`] — scores candidate next tracks: Camelot key (as heard after tempo sync),
//!   tempo distance, energy against the set arc, recently played.
//! * [`energy`] — a loudness + brightness energy proxy from the deck waveform analysis.
//! * [`phrase`] — beat-grid maths: phrase boundaries, cue points, audible bounds.
//! * [`script`] — transition styles as data, compiled into timed engine control events.
//! * [`conductor`] — the state machine: prepare → arm → mix → finish, human override.
//! * [`planner`] — the planner thread (library reads, scoring, background energy pass).
//! * [`service`] — threads and message passing around the two; the handle the UI uses.
//!
//! Everything drives the engine through `EngineHandle::control_automation`, the same
//! control path as the UI and controllers (no parallel audio path). Nothing here runs on
//! the audio thread.

pub mod conductor;
pub mod energy;
pub mod phrase;
pub mod planner;
pub mod script;
pub mod select;
pub mod service;
pub mod settings;

pub use conductor::{AutoDjStatus, Command, MixStatus, Phase};
pub use planner::QueueItem;
pub use script::Style;
pub use service::{AutoDj, AutoDjConfig, NoticeFn};
pub use settings::{AutoDjSettings, KeyStrictness, QueueSource, SetArc, StyleChoice};

#[cfg(test)]
mod tests;
