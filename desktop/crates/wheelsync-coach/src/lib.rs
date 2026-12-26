//! Wheelsync **Mix Coach** (Phase 0): record a practice mix, find its transitions and
//! score each one on five measured axes, with specific fix tips.
//!
//! * [`recorder`] — live recording: master WAV + per-deck mixer timeline + control-event
//!   log (human vs Auto-DJ), via the engine's master tap.
//! * [`session`] — the recorded session on disk (`mix.wav`, `timeline.tsv`,
//!   `session.json`).
//! * [`segment`] — transition detection from the mixer timeline.
//! * [`measure`] — BS.1770 loudness (`bs1770`), dropouts, clipping/true peak, beat-grid
//!   maths and the spectral-flux grid check (`rustfft`, via `wheelsync_audio::analysis`).
//! * [`score`] — the five axes (dead air, gain match, clipping, beat drift, phrase
//!   alignment) and the passive key-clash warning.
//! * [`report`] — report cards, Markdown export, library (schema v7) rows.
//! * [`analyse`] — the pipeline.
//! * [`practice`] — a session's life in the library (record, keep or drop, analyse,
//!   export), shared by the Coach tab and the headless recorder.
//! * [`import`] — "score any mix": a recording from any DJ app, scored from its audio
//!   (Tier 1) or with its source tracks aligned to it (Tier 2).
//!
//! Honest limits (see `research/mix-coach-feasibility.md`): scores measure mechanical
//! faults only — never musicality, creativity or track choice; phrase checks count bars,
//! they don't name sections; EQ advice is band-level ("sub-bass collision"); key clashes
//! are "likely" because key detection mistakes relative major/minor.

pub mod analyse;
pub mod content;
pub mod curriculum;
pub mod drill;
pub mod guided;
pub mod import;
pub mod measure;
pub mod pdf;
pub mod practice;
pub mod progress;
pub mod recorder;
pub mod report;
pub mod score;
pub mod segment;
pub mod session;
pub mod share;
pub mod wav;

#[doc(hidden)]
pub mod testkit;

pub use analyse::{AnalyseError, DEFAULT_WEIGHTS, analyse};
pub use recorder::{MIN_SESSION_S, Recorder, RecorderOptions, new_session_dir};
pub use report::{Axis, AxisReport, Finding, MixedBy, SessionReport, TransitionReport};
pub use session::{CoachEvent, ImportInfo, Session, SessionError, SourceTrack, TrackRef};

use wheelsync_library::{Library, LibraryError, SessionEvent, SessionRow};

/// Version of the scoring rules. Raise it when scores change meaning, so stored reports
/// can be told apart and re-scored (mirrors the library's `analysis_version`).
pub const SCORING_VERSION: u32 = 1;

/// The session's event log as library rows.
pub fn event_rows(session: &Session) -> Vec<SessionEvent> {
    session
        .events
        .iter()
        .map(|e| SessionEvent {
            t_s: e.t_s,
            human: e.human,
            kind: e.kind.clone(),
            payload_json: serde_json::json!({
                "deck": e.deck.map(|d| d.index()),
                "payload": e.payload,
            })
            .to_string(),
        })
        .collect()
}

/// Store a report for session `id`.
pub fn store_report(lib: &Library, id: i64, report: &SessionReport) -> Result<(), LibraryError> {
    lib.store_session_report(
        id,
        report.scoring_version,
        report.overall,
        &report.summary_json(),
        &report.to_rows(),
    )
}

/// The stored report of an analysed session.
pub fn load_report(lib: &Library, row: &SessionRow) -> Result<SessionReport, LibraryError> {
    let rows = lib.session_transitions(row.id)?;
    Ok(SessionReport::from_stored(
        row.scoring_version,
        row.overall_score,
        row.summary_json.as_deref(),
        &rows,
    ))
}
