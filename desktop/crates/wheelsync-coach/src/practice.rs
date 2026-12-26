//! A practice session's whole life against the library: start recording (a `recording`
//! row), stop (too short → dropped; else `recorded` with its event log), analyse
//! (`analysed` with transitions and scores, or `failed` with the reason) and export.
//! Shared by the Coach tab and `wheelsync --headless --record-practice`.

use crate::recorder::{FeatureLookup, MIN_SESSION_S, Recorder, RecorderOptions, new_session_dir};
use crate::report::{SessionReport, clock};
use crate::session::{REPORT_FILE, Session, SessionError};
use crate::{AnalyseError, analyse, event_rows, store_report};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use wheelsync_audio::EngineHandle;
use wheelsync_audio::output::BitDepth;
use wheelsync_library::settings::CoachSettings;
use wheelsync_library::{Library, LibraryError};

#[derive(Debug, thiserror::Error)]
pub enum PracticeError {
    #[error("recording: {0}")]
    Session(#[from] SessionError),
    #[error("library: {0}")]
    Library(#[from] LibraryError),
    #[error("analysis: {0}")]
    Analyse(#[from] AnalyseError),
}

/// A recording in progress, with its library row.
pub struct Practice {
    pub recorder: Recorder,
    pub id: i64,
}

/// How a stopped recording ended up.
#[derive(Debug)]
pub enum Finished {
    /// Shorter than [`MIN_SESSION_S`]: the row and files are gone.
    TooShort { duration_s: f64 },
    /// Kept, not analysed (auto-analyse off).
    Saved { session: Session },
    Analysed {
        session: Session,
        report: SessionReport,
    },
}

impl Finished {
    /// One line for the user.
    pub fn message(&self) -> String {
        match self {
            Finished::TooShort { duration_s } => format!(
                "Recording was {} — under {} min isn't kept.",
                clock(*duration_s),
                (MIN_SESSION_S / 60.0) as u32
            ),
            Finished::Saved { session } => {
                format!("Saved a {} session.", clock(session.duration_s))
            }
            Finished::Analysed { session, report } => format!(
                "Saved and analysed a {} session: {} transition{}.",
                clock(session.duration_s),
                report.transitions.len(),
                if report.transitions.len() == 1 {
                    ""
                } else {
                    "s"
                }
            ),
        }
    }
}

/// Start recording a session under `root` with the user's settings.
pub fn start(
    engine: EngineHandle,
    library: &Arc<Mutex<Library>>,
    root: &Path,
    settings: &CoachSettings,
) -> Result<Practice, PracticeError> {
    let s = settings.sanitized();
    let opts = RecorderOptions {
        bits: BitDepth::from_bits(s.bit_depth as u32).unwrap_or(BitDepth::Pcm16),
        max_seconds: s.max_minutes as f64 * 60.0,
    };
    let dir = new_session_dir(root);
    let id =
        library
            .lock()
            .unwrap()
            .create_session(&dir, engine.sample_rate(), opts.bits.bits())?;
    let lib = library.clone();
    let features: FeatureLookup = Box::new(move |track| {
        lib.lock()
            .unwrap()
            .track_features(track as i64)
            .ok()
            .flatten()
    });
    match Recorder::start(engine, dir, opts, features) {
        Ok(recorder) => Ok(Practice { recorder, id }),
        Err(e) => {
            let _ = library.lock().unwrap().delete_session(id);
            Err(e.into())
        }
    }
}

/// Stop recording; keep the session if it is long enough and analyse it if set to.
/// On failure the row is marked `failed`.
pub fn finish(
    practice: Practice,
    library: &Mutex<Library>,
    settings: &CoachSettings,
) -> Result<Finished, PracticeError> {
    finish_with_min(practice, library, settings, MIN_SESSION_S)
}

fn finish_with_min(
    Practice { recorder, id }: Practice,
    library: &Mutex<Library>,
    settings: &CoachSettings,
    min_s: f64,
) -> Result<Finished, PracticeError> {
    let dir = recorder.dir().to_path_buf();
    let session = match recorder.stop() {
        Ok(s) => s,
        Err(e) => {
            let _ = library
                .lock()
                .unwrap()
                .mark_session_failed(id, Some(&error_json(&e)));
            return Err(e.into());
        }
    };
    if session.duration_s < min_s {
        library.lock().unwrap().delete_session(id)?;
        let _ = std::fs::remove_dir_all(&dir);
        return Ok(Finished::TooShort {
            duration_s: session.duration_s,
        });
    }
    {
        let lib = library.lock().unwrap();
        lib.finish_session_recording(id, session.duration_s)?;
        lib.add_session_events(id, &event_rows(&session))?;
    }
    let s = settings.sanitized();
    if !s.auto_analyse {
        return Ok(Finished::Saved { session });
    }
    let report = analyse_and_store(&session, id, library, &s.weights)?;
    Ok(Finished::Analysed { session, report })
}

/// Analyse a recorded session and store the report (or mark the session failed).
pub fn analyse_and_store(
    session: &Session,
    id: i64,
    library: &Mutex<Library>,
    weights: &[u8; 5],
) -> Result<SessionReport, PracticeError> {
    match analyse(session, weights) {
        Ok(report) => {
            store_report(&library.lock().unwrap(), id, &report)?;
            Ok(report)
        }
        Err(e) => {
            let _ = library
                .lock()
                .unwrap()
                .mark_session_failed(id, Some(&error_json(&e)));
            Err(e.into())
        }
    }
}

/// Write the report as Markdown (`report.md`) into the session directory.
pub fn export_markdown(
    dir: &Path,
    started_at: i64,
    report: &SessionReport,
) -> std::io::Result<PathBuf> {
    let path = dir.join(REPORT_FILE);
    let title = format!("Practice mix — {}", date(started_at));
    std::fs::write(&path, report.to_markdown(&title))?;
    Ok(path)
}

/// Why a session failed, as stored in `summary_json`.
pub fn error_json(e: &dyn std::fmt::Display) -> String {
    serde_json::json!({ "error": e.to_string() }).to_string()
}

/// The reason stored by [`error_json`], if any.
pub fn failure_reason(summary_json: Option<&str>) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(summary_json?).ok()?;
    v.get("error")?.as_str().map(str::to_owned)
}

/// `YYYY-MM-DD HH:MM` (UTC) of unix seconds.
fn date(unix_s: i64) -> String {
    let days = unix_s.div_euclid(86_400);
    let secs = unix_s.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        secs / 60 % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit;
    use std::time::Duration;
    use wheelsync_audio::output::NullOutput;
    use wheelsync_core::{ControlEvent, DeckId, TransportAction};
    use wheelsync_library::SessionStatus;

    fn record(
        min_s: f64,
        auto_analyse: bool,
    ) -> (
        tempfile::TempDir,
        Arc<Mutex<Library>>,
        Result<Finished, PracticeError>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(Mutex::new(Library::open_in_memory().unwrap()));
        let (engine, h) = wheelsync_audio::Engine::new(testkit::SR);
        let out = NullOutput::start(engine, 256);
        h.load(
            DeckId::A,
            testkit::synth_track(3, "Three", &testkit::Synth::new(124.0, 10.0)),
        );
        let settings = CoachSettings {
            bit_depth: 24,
            auto_analyse,
            ..CoachSettings::default()
        };
        let p = start(h.clone(), &lib, dir.path(), &settings).unwrap();
        {
            let l = lib.lock().unwrap();
            let rows = l.list_sessions().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                (rows[0].status, rows[0].bit_depth),
                (SessionStatus::Recording, 24)
            );
        }
        h.control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        std::thread::sleep(Duration::from_millis(400));
        let r = finish_with_min(p, &lib, &settings, min_s);
        drop(out);
        (dir, lib, r)
    }

    #[test]
    fn too_short_sessions_are_dropped_with_their_files() {
        let (dir, lib, r) = record(MIN_SESSION_S, true);
        let Finished::TooShort { duration_s } = r.unwrap() else {
            panic!("kept a short session")
        };
        assert!(duration_s < 5.0);
        assert!(lib.lock().unwrap().list_sessions().unwrap().is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn kept_sessions_are_stored_analysed_and_exported() {
        let (_dir, lib, r) = record(0.1, true);
        let Finished::Analysed { session, report } = r.unwrap() else {
            panic!("not analysed")
        };
        let l = lib.lock().unwrap();
        let row = l.list_sessions().unwrap().remove(0);
        assert_eq!(row.status, SessionStatus::Analysed);
        assert_eq!(row.duration_s, session.duration_s);
        assert!(!l.session_events(row.id).unwrap().is_empty());
        // One track on its own: no transitions, and the report says so.
        assert!(report.transitions.is_empty());
        let path = export_markdown(&row.dir, row.started_at, &report).unwrap();
        let md = std::fs::read_to_string(path).unwrap();
        assert!(md.starts_with("# Practice mix — "), "{md}");
    }

    #[test]
    fn auto_analyse_off_keeps_the_session_unanalysed() {
        let (_dir, lib, r) = record(0.1, false);
        assert!(matches!(r.unwrap(), Finished::Saved { .. }));
        let row = lib.lock().unwrap().list_sessions().unwrap().remove(0);
        assert_eq!(row.status, SessionStatus::Recorded);
    }

    #[test]
    fn failure_reasons_round_trip_and_dates_format() {
        let j = error_json(&"bad \"wav\"");
        assert_eq!(failure_reason(Some(&j)).as_deref(), Some("bad \"wav\""));
        assert_eq!(failure_reason(Some("{}")), None);
        assert_eq!(failure_reason(None), None);
        assert_eq!(date(0), "1970-01-01 00:00 UTC");
        assert_eq!(date(1_766_745_000), "2025-12-26 10:30 UTC");
    }
}
