//! A practice session's whole life against the library: start recording (a `recording`
//! row), stop (too short → dropped; else `recorded` with its event log), analyse
//! (`analysed` with transitions and scores, or `failed` with the reason) and export.
//! Shared by the Coach tab and `wheelsync --headless --record-practice`.

use crate::drill::{DRILL_MIN_S, DrillKind, DrillPlan, DrillResult};
use crate::guided::GUIDED_MIN_S;
use crate::recorder::{FeatureLookup, MIN_SESSION_S, Recorder, RecorderOptions, new_session_dir};
use crate::report::{SessionReport, clock};
use crate::session::{REPORT_FILE, Session, SessionError};
use crate::{AnalyseError, analyse, event_rows, store_report};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use wheelsync_audio::EngineHandle;
use wheelsync_audio::output::BitDepth;
use wheelsync_library::settings::CoachSettings;
use wheelsync_library::{KIND_FREE, KIND_GUIDED, KIND_IMPORTED, Library, LibraryError, SessionRow};

#[derive(Debug, thiserror::Error)]
pub enum PracticeError {
    #[error("recording: {0}")]
    Session(#[from] SessionError),
    #[error("library: {0}")]
    Library(#[from] LibraryError),
    #[error("analysis: {0}")]
    Analyse(#[from] AnalyseError),
    #[error("import: {0}")]
    Import(#[from] crate::import::ImportError),
}

/// A recording in progress, with its library row.
pub struct Practice {
    pub recorder: Recorder,
    pub id: i64,
    /// Session kind (`free`, `guided` or a drill kind).
    pub kind: String,
    /// The drill being run (rep marks are added as it goes).
    pub drill: Option<DrillPlan>,
    /// The curriculum lesson this session practises.
    pub lesson: Option<String>,
}

impl Practice {
    /// A drill rep starts now (recording time). Returns its 0-based number, or `None`
    /// when this isn't a drill or every rep has started.
    pub fn mark_rep(&mut self) -> Option<u32> {
        let t = self.recorder.elapsed_s();
        let d = self.drill.as_mut()?;
        let before = d.reps_started();
        d.mark_rep(t);
        (d.reps_started() > before).then_some(before)
    }

    /// Shortest recording of this kind that is kept, seconds.
    pub fn min_s(&self) -> f64 {
        min_session_s(&self.kind)
    }
}

/// Shortest recording of a session kind that is kept: a free mix needs
/// [`MIN_SESSION_S`]; the guided first mix and drills are built from short reps.
pub fn min_session_s(kind: &str) -> f64 {
    match kind {
        KIND_GUIDED => GUIDED_MIN_S,
        k if DrillKind::from_key(k).is_some() => DRILL_MIN_S,
        _ => MIN_SESSION_S,
    }
}

/// How a stopped recording ended up.
#[derive(Debug)]
pub enum Finished {
    /// Shorter than the kind's minimum: the row and files are gone.
    TooShort { duration_s: f64, min_s: f64 },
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
            Finished::TooShort { duration_s, min_s } => format!(
                "Recording was {} — under {} min isn't kept.",
                clock(*duration_s),
                (min_s / 60.0).ceil() as u32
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

/// Start recording a free practice session under `root` with the user's settings.
pub fn start(
    engine: EngineHandle,
    library: &Arc<Mutex<Library>>,
    root: &Path,
    settings: &CoachSettings,
) -> Result<Practice, PracticeError> {
    start_kind(engine, library, root, settings, KIND_FREE, None)
}

/// Start recording a session of `kind` (`guided`, or a drill with its plan).
pub fn start_kind(
    engine: EngineHandle,
    library: &Arc<Mutex<Library>>,
    root: &Path,
    settings: &CoachSettings,
    kind: &str,
    drill: Option<DrillPlan>,
) -> Result<Practice, PracticeError> {
    start_lesson(engine, library, root, settings, kind, drill, None)
}

/// Start recording a session of `kind` as practice for curriculum lesson `lesson`
/// (graded against the lesson when it is analysed, see [`crate::curriculum::record`]).
pub fn start_lesson(
    engine: EngineHandle,
    library: &Arc<Mutex<Library>>,
    root: &Path,
    settings: &CoachSettings,
    kind: &str,
    drill: Option<DrillPlan>,
    lesson: Option<&str>,
) -> Result<Practice, PracticeError> {
    let s = settings.sanitized();
    let opts = RecorderOptions {
        bits: BitDepth::from_bits(s.bit_depth as u32).unwrap_or(BitDepth::Pcm16),
        max_seconds: s.max_minutes as f64 * 60.0,
    };
    let dir = new_session_dir(root);
    let id = library.lock().unwrap().create_session_kind(
        &dir,
        engine.sample_rate(),
        opts.bits.bits(),
        kind,
        drill.as_ref().map(DrillPlan::to_json).as_deref(),
    )?;
    if let Some(l) = lesson {
        // Bind the result first: in a let-chain the guard's MutexGuard stays alive
        // inside the block, so locking again here would deadlock the caller.
        let tag = library.lock().unwrap().set_session_lesson(id, Some(l));
        if let Err(e) = tag {
            let _ = library.lock().unwrap().delete_session(id);
            return Err(e.into());
        }
    }
    let lib = library.clone();
    let features: FeatureLookup = Box::new(move |track| {
        lib.lock()
            .unwrap()
            .track_features(track as i64)
            .ok()
            .flatten()
    });
    match Recorder::start(engine, dir, opts, features) {
        Ok(recorder) => Ok(Practice {
            recorder,
            id,
            kind: kind.to_owned(),
            drill,
            lesson: lesson.map(str::to_owned),
        }),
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
    let min = practice.min_s();
    finish_with_min(practice, library, settings, min)
}

fn finish_with_min(
    Practice {
        recorder,
        id,
        drill,
        ..
    }: Practice,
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
            min_s,
        });
    }
    {
        let lib = library.lock().unwrap();
        if let Some(d) = &drill {
            lib.set_session_drill(id, Some(&d.to_json()))?;
        }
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
            let lib = library.lock().unwrap();
            store_report(&lib, id, &report)?;
            // A lesson session is graded against its lesson (a failure here keeps the
            // report: the attempt is re-graded on the next analysis).
            if let Some(row) = lib.get_session(id)?
                && let Err(e) = crate::curriculum::record(&lib, &row, &report)
            {
                tracing::warn!("could not record the lesson attempt of session {id}: {e}");
            }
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

/// Import a recording from any DJ app ("score any mix"): convert it into a new session
/// directory under `root`, store it as an [`KIND_IMPORTED`] session (no event log, no
/// deck metadata), analyse it (aligning `sources` when given) and store the report.
/// A file that can't be read or is too short leaves nothing behind; an analysis failure
/// leaves a `failed` row with the reason (re-analysable).
pub fn import_mix(
    library: &Mutex<Library>,
    root: &Path,
    src: &Path,
    sources: Vec<crate::session::SourceTrack>,
    weights: &[u8; 5],
    progress: crate::import::Progress,
) -> Result<(i64, SessionReport), PracticeError> {
    let dir = new_session_dir(root);
    progress("Converting the recording…");
    let converted = match crate::import::convert(src, &dir, progress) {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
    };
    let info = crate::session::ImportInfo {
        file_name: src
            .file_name()
            .map_or_else(|| "recording".into(), |n| n.to_string_lossy().into_owned()),
        original_path: src.to_owned(),
        sources,
    };
    let session = crate::import::session(&dir, converted, info);
    if let Err(e) = session.save() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e.into());
    }
    let id = {
        let lib = library.lock().unwrap();
        let id = lib.create_session_kind(
            &dir,
            converted.sample_rate,
            converted.bits.bits(),
            KIND_IMPORTED,
            None,
        )?;
        lib.finish_session_recording(id, converted.duration_s)?;
        id
    };
    match crate::import::analyse_imported(&session, weights, progress) {
        Ok(report) => {
            store_report(&library.lock().unwrap(), id, &report)?;
            Ok((id, report))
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

/// PDF export file name (next to `report.md`).
pub const REPORT_PDF_FILE: &str = "report.pdf";

/// The drill stored with a session row, if it is one.
pub fn drill_of(row: &SessionRow) -> Option<DrillPlan> {
    DrillKind::from_key(&row.kind)?;
    DrillPlan::from_json(row.drill_json.as_deref()?)
}

/// Title for a session's report: "Practice mix — date", "Guided first mix — date",
/// "Loop drill — date".
pub fn report_title(row: &SessionRow) -> String {
    let what = match row.kind.as_str() {
        KIND_GUIDED => "Guided first mix",
        KIND_IMPORTED => "Imported mix",
        k => DrillKind::from_key(k).map_or("Practice mix", DrillKind::label),
    };
    match row
        .lesson_id
        .as_deref()
        .and_then(|l| crate::content::content().lesson(l))
    {
        Some(l) if row.kind != KIND_GUIDED => {
            format!("{what} · {} — {}", l.title, date(row.started_at))
        }
        _ => format!("{what} — {}", date(row.started_at)),
    }
}

/// The full Markdown report of a session: the report card plus its drill results.
pub fn session_markdown(row: &SessionRow, report: &SessionReport) -> String {
    let mut md = report.to_markdown(&report_title(row));
    if let Some(f) = crate::curriculum::focus(row, report) {
        md.push_str(&f.to_markdown());
    }
    if let Some(plan) = drill_of(row) {
        let res = DrillResult::score(&plan, report);
        md.push_str(&res.to_markdown(&plan, report));
    }
    md
}

/// Write the session's report as Markdown (`report.md`) and PDF (`report.pdf`) into its
/// directory. Returns both paths.
pub fn export_session(
    row: &SessionRow,
    report: &SessionReport,
) -> std::io::Result<(PathBuf, PathBuf)> {
    let md = session_markdown(row, report);
    let md_path = row.dir.join(REPORT_FILE);
    std::fs::write(&md_path, &md)?;
    let pdf_path = row.dir.join(REPORT_PDF_FILE);
    std::fs::write(
        &pdf_path,
        crate::pdf::markdown_to_pdf(&md, &report_title(row)),
    )?;
    Ok((md_path, pdf_path))
}

/// Copyable share text for one transition: score, what happened, and the coach tip.
pub fn share_text(report: &SessionReport, index: usize) -> Option<String> {
    let t = report.transitions.get(index)?;
    let mut s = format!(
        "Mix Coach · transition {} ({} → {}) · {}",
        t.index + 1,
        t.from_track.label,
        t.to_track.label,
        t.overall
            .map_or("not scored".to_owned(), |o| format!("{o:.0}/100"))
    );
    for a in &t.axes {
        if let Some(sc) = a.score {
            s.push_str(&format!("\n{}: {sc:.0} ({})", a.axis.label(), a.headline));
        }
    }
    if let Some(c) = crate::report::coach_tips(t).first() {
        s.push_str(&format!("\nNext: {} {}", c.title, c.fix));
    }
    Some(s)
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
pub(crate) fn date(unix_s: i64) -> String {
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
        let Finished::TooShort { duration_s, .. } = r.unwrap() else {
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
