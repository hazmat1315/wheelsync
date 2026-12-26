//! Mix Coach storage (schema v7): practice sessions, their detected transitions, the
//! per-axis scores of each transition and the control-event log of the recording.
//!
//! The library stores plain rows; what the JSON columns hold is owned by
//! `wheelsync-coach` (its report model). Scores are `f32` 0..=100, `None` = the axis did
//! not apply to that transition.

use crate::db::{Library, LibraryError, Result, now};
use rusqlite::{OptionalExtension, Row, params};
use std::path::PathBuf;

/// Where a session is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    /// Recording now (or the app stopped while recording).
    Recording,
    /// Recorded, not analysed yet.
    Recorded,
    Analysed,
    /// Recording or analysis failed; `summary_json` may say why.
    Failed,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Recording => "recording",
            SessionStatus::Recorded => "recorded",
            SessionStatus::Analysed => "analysed",
            SessionStatus::Failed => "failed",
        }
    }

    fn parse(s: &str) -> SessionStatus {
        match s {
            "recorded" => SessionStatus::Recorded,
            "analysed" => SessionStatus::Analysed,
            "failed" => SessionStatus::Failed,
            _ => SessionStatus::Recording,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub id: i64,
    /// Unix seconds.
    pub started_at: i64,
    /// Directory holding `mix.wav` and the session's timeline.
    pub dir: PathBuf,
    pub duration_s: f64,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub status: SessionStatus,
    pub scoring_version: Option<u32>,
    pub overall_score: Option<f32>,
    pub transition_count: u32,
    pub analysed_at: Option<i64>,
    pub summary_json: Option<String>,
}

/// One logged control event of a recording.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEvent {
    /// Recording time, seconds.
    pub t_s: f64,
    /// Sent by a person (false: the Auto-DJ).
    pub human: bool,
    pub kind: String,
    pub payload_json: String,
}

/// One scoring axis of a transition.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisScoreRow {
    pub axis: String,
    pub score: Option<f32>,
    pub details_json: String,
}

/// One detected transition with its scores.
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionRow {
    pub idx: u32,
    pub start_s: f64,
    pub end_s: f64,
    pub crossover_s: f64,
    pub from_deck: u8,
    pub to_deck: u8,
    pub from_track_id: Option<i64>,
    pub to_track_id: Option<i64>,
    pub overall_score: Option<f32>,
    pub details_json: String,
    pub scores: Vec<AxisScoreRow>,
}

const SESSION_COLS: &str = "id, started_at, dir, duration_s, sample_rate, bit_depth, status, scoring_version, overall_score, transition_count, analysed_at, summary_json";

fn row_to_session(r: &Row) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: r.get(0)?,
        started_at: r.get(1)?,
        dir: PathBuf::from(r.get::<_, String>(2)?),
        duration_s: r.get(3)?,
        sample_rate: r.get(4)?,
        bit_depth: r.get(5)?,
        status: SessionStatus::parse(&r.get::<_, String>(6)?),
        scoring_version: r.get(7)?,
        overall_score: r.get::<_, Option<f64>>(8)?.map(|v| v as f32),
        transition_count: r.get(9)?,
        analysed_at: r.get(10)?,
        summary_json: r.get(11)?,
    })
}

fn finite(v: Option<f32>) -> bool {
    v.is_none_or(f32::is_finite)
}

impl Library {
    /// Start a session (status `recording`). Returns its id.
    pub fn create_session(
        &self,
        dir: &std::path::Path,
        sample_rate: u32,
        bit_depth: u16,
    ) -> Result<i64> {
        if !matches!(bit_depth, 16 | 24) {
            return Err(LibraryError::Invalid("bit depth must be 16 or 24"));
        }
        self.conn.execute(
            "INSERT INTO sessions (started_at, dir, sample_rate, bit_depth) VALUES (?1, ?2, ?3, ?4)",
            params![now(), dir.to_string_lossy(), sample_rate, bit_depth],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// The recording finished: store its length (status `recorded`).
    pub fn finish_session_recording(&self, id: i64, duration_s: f64) -> Result<()> {
        if !duration_s.is_finite() {
            return Err(LibraryError::Invalid("duration must be finite"));
        }
        let n = self.conn.execute(
            "UPDATE sessions SET duration_s = ?2, status = 'recorded' WHERE id = ?1",
            params![id, duration_s],
        )?;
        if n == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// Mark a session failed, with an optional reason in `summary_json`.
    pub fn mark_session_failed(&self, id: i64, summary_json: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET status = 'failed', summary_json = COALESCE(?2, summary_json)
             WHERE id = ?1",
            params![id, summary_json],
        )?;
        Ok(())
    }

    /// Append logged control events.
    pub fn add_session_events(&self, id: i64, events: &[SessionEvent]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO session_events (session_id, t_s, source, kind, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for e in events {
                if !e.t_s.is_finite() {
                    return Err(LibraryError::Invalid("event time must be finite"));
                }
                let source = if e.human { "human" } else { "auto" };
                st.execute(params![id, e.t_s, source, e.kind, e.payload_json])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A session's control-event log in time order.
    pub fn session_events(&self, id: i64) -> Result<Vec<SessionEvent>> {
        let mut st = self.conn.prepare_cached(
            "SELECT t_s, source, kind, payload_json FROM session_events
             WHERE session_id = ?1 ORDER BY t_s, id",
        )?;
        let rows = st.query_map([id], |r| {
            Ok(SessionEvent {
                t_s: r.get(0)?,
                human: r.get::<_, String>(1)? == "human",
                kind: r.get(2)?,
                payload_json: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Store an analysis (status `analysed`), replacing any earlier one of the session.
    pub fn store_session_report(
        &self,
        id: i64,
        scoring_version: u32,
        overall_score: Option<f32>,
        summary_json: &str,
        transitions: &[TransitionRow],
    ) -> Result<()> {
        let all_finite = finite(overall_score)
            && transitions.iter().all(|t| {
                [t.start_s, t.end_s, t.crossover_s]
                    .iter()
                    .all(|v| v.is_finite())
                    && finite(t.overall_score)
                    && t.scores.iter().all(|s| finite(s.score))
            });
        if !all_finite {
            return Err(LibraryError::Invalid("scores and times must be finite"));
        }
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE sessions SET status = 'analysed', scoring_version = ?2, overall_score = ?3,
                 transition_count = ?4, analysed_at = ?5, summary_json = ?6
             WHERE id = ?1",
            params![
                id,
                scoring_version,
                overall_score.map(|v| v as f64),
                transitions.len() as u32,
                now(),
                summary_json
            ],
        )?;
        if n == 0 {
            return Err(LibraryError::NotFound);
        }
        tx.execute(
            "DELETE FROM session_transitions WHERE session_id = ?1",
            [id],
        )?;
        for t in transitions {
            tx.execute(
                "INSERT INTO session_transitions (session_id, idx, start_s, end_s, crossover_s,
                     from_deck, to_deck, from_track_id, to_track_id, overall_score, details_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id,
                    t.idx,
                    t.start_s,
                    t.end_s,
                    t.crossover_s,
                    t.from_deck,
                    t.to_deck,
                    t.from_track_id,
                    t.to_track_id,
                    t.overall_score.map(|v| v as f64),
                    t.details_json
                ],
            )?;
            let tid = tx.last_insert_rowid();
            for s in &t.scores {
                tx.execute(
                    "INSERT INTO transition_scores (transition_id, axis, score, details_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![tid, s.axis, s.score.map(|v| v as f64), s.details_json],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Every session, newest first.
    pub fn list_sessions(&self) -> Result<Vec<SessionRow>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {SESSION_COLS} FROM sessions ORDER BY started_at DESC, id DESC"
        ))?;
        let rows = st.query_map([], row_to_session)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_session(&self, id: i64) -> Result<Option<SessionRow>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {SESSION_COLS} FROM sessions WHERE id = ?1"
        ))?;
        Ok(st.query_row([id], row_to_session).optional()?)
    }

    /// A session's transitions in order, each with its axis scores.
    pub fn session_transitions(&self, id: i64) -> Result<Vec<TransitionRow>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, idx, start_s, end_s, crossover_s, from_deck, to_deck, from_track_id,
                    to_track_id, overall_score, details_json
             FROM session_transitions WHERE session_id = ?1 ORDER BY idx",
        )?;
        let rows: Vec<(i64, TransitionRow)> = st
            .query_map([id], |r| {
                Ok((
                    r.get(0)?,
                    TransitionRow {
                        idx: r.get(1)?,
                        start_s: r.get(2)?,
                        end_s: r.get(3)?,
                        crossover_s: r.get(4)?,
                        from_deck: r.get(5)?,
                        to_deck: r.get(6)?,
                        from_track_id: r.get(7)?,
                        to_track_id: r.get(8)?,
                        overall_score: r.get::<_, Option<f64>>(9)?.map(|v| v as f32),
                        details_json: r.get(10)?,
                        scores: vec![],
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut sc = self.conn.prepare_cached(
            "SELECT axis, score, details_json FROM transition_scores
             WHERE transition_id = ?1 ORDER BY rowid",
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for (tid, mut t) in rows {
            t.scores = sc
                .query_map([tid], |r| {
                    Ok(AxisScoreRow {
                        axis: r.get(0)?,
                        score: r.get::<_, Option<f64>>(1)?.map(|v| v as f32),
                        details_json: r.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            out.push(t);
        }
        Ok(out)
    }

    /// Delete a session and everything stored for it (not its files). False if unknown.
    pub fn delete_session(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM sessions WHERE id = ?1", [id])?
            > 0)
    }

    /// Sessions the app stopped in the middle of recording become `failed` (their WAV
    /// may still be usable, but the event log is incomplete). Returns how many.
    pub fn fail_interrupted_sessions(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE sessions SET status = 'failed' WHERE status = 'recording'",
            [],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn transition(idx: u32, overall: Option<f32>) -> TransitionRow {
        TransitionRow {
            idx,
            start_s: 60.0 + idx as f64,
            end_s: 90.0,
            crossover_s: 75.0,
            from_deck: 0,
            to_deck: 1,
            from_track_id: Some(3),
            to_track_id: None,
            overall_score: overall,
            details_json: "{\"from\":\"A\"}".into(),
            scores: vec![
                AxisScoreRow {
                    axis: "dead_air".into(),
                    score: Some(100.0),
                    details_json: "{}".into(),
                },
                AxisScoreRow {
                    axis: "beat_drift".into(),
                    score: None,
                    details_json: "{\"why\":\"cut\"}".into(),
                },
            ],
        }
    }

    #[test]
    fn session_lifecycle_round_trips() {
        let lib = Library::open_in_memory().unwrap();
        let dir = std::path::Path::new("/data/sessions/s1");
        assert!(lib.create_session(dir, 48_000, 20).is_err());
        let id = lib.create_session(dir, 48_000, 24).unwrap();
        let s = lib.get_session(id).unwrap().unwrap();
        assert_eq!(s.status, SessionStatus::Recording);
        assert_eq!((s.sample_rate, s.bit_depth), (48_000, 24));
        assert_eq!(s.dir, dir);

        lib.add_session_events(
            id,
            &[
                SessionEvent {
                    t_s: 2.0,
                    human: false,
                    kind: "crossfader".into(),
                    payload_json: "{\"position\":0.5}".into(),
                },
                SessionEvent {
                    t_s: 1.0,
                    human: true,
                    kind: "jog".into(),
                    payload_json: "{}".into(),
                },
            ],
        )
        .unwrap();
        let ev = lib.session_events(id).unwrap();
        assert_eq!(ev.len(), 2);
        assert!(ev[0].human && ev[0].t_s == 1.0 && !ev[1].human);

        lib.finish_session_recording(id, 185.5).unwrap();
        assert_eq!(
            lib.get_session(id).unwrap().unwrap().status,
            SessionStatus::Recorded
        );
        lib.store_session_report(
            id,
            1,
            Some(72.5),
            "{}",
            &[transition(0, Some(80.0)), transition(1, None)],
        )
        .unwrap();
        // Re-analysis replaces, not appends.
        lib.store_session_report(id, 1, Some(70.0), "{\"v\":2}", &[transition(0, Some(70.0))])
            .unwrap();
        let s = lib.get_session(id).unwrap().unwrap();
        assert_eq!(s.status, SessionStatus::Analysed);
        assert_eq!(
            (s.scoring_version, s.overall_score, s.transition_count),
            (Some(1), Some(70.0), 1)
        );
        assert_eq!(s.summary_json.as_deref(), Some("{\"v\":2}"));
        let ts = lib.session_transitions(id).unwrap();
        assert_eq!(ts, vec![transition(0, Some(70.0))]);

        assert!(
            lib.store_session_report(id, 1, Some(f32::NAN), "{}", &[])
                .is_err()
        );
        assert!(matches!(
            lib.store_session_report(999, 1, None, "{}", &[]),
            Err(LibraryError::NotFound)
        ));

        let id2 = lib
            .create_session(std::path::Path::new("/s2"), 44_100, 16)
            .unwrap();
        assert_eq!(lib.list_sessions().unwrap().len(), 2);
        assert_eq!(lib.fail_interrupted_sessions().unwrap(), 1);
        assert_eq!(
            lib.get_session(id2).unwrap().unwrap().status,
            SessionStatus::Failed
        );
        // Deleting cascades to transitions, scores and events.
        assert!(lib.delete_session(id).unwrap());
        assert!(!lib.delete_session(id).unwrap());
        assert!(lib.session_transitions(id).unwrap().is_empty());
        assert!(lib.session_events(id).unwrap().is_empty());
        let orphans: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM transition_scores", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
        assert_eq!(SessionStatus::Analysed.as_str(), "analysed");
    }

    #[test]
    fn v6_library_migrates_to_v7_with_empty_coach_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lib.db");
        {
            let lib = Library::open(&db).unwrap();
            lib.add_track(&crate::NewTrack {
                title: "Kept".into(),
                artist: String::new(),
                duration_ms: 1,
                bpm: None,
                key: None,
                path: "/k.m4a".into(),
                source: wheelsync_core::TrackSource::Local,
                source_id: None,
            })
            .unwrap();
            // Wind it back to exactly what v6 had.
            lib.conn
                .execute_batch(
                    "DROP TABLE session_events; DROP TABLE transition_scores;
                     DROP TABLE session_transitions; DROP TABLE sessions;
                     PRAGMA user_version = 6;",
                )
                .unwrap();
        }
        let lib = Library::open(&db).unwrap();
        let v: i32 = lib
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, crate::db::SCHEMA_VERSION);
        assert_eq!(v, 7);
        assert_eq!(lib.count_tracks().unwrap(), 1);
        assert!(lib.list_sessions().unwrap().is_empty());
        lib.create_session(dir.path(), 48_000, 16).unwrap();
        let c = Connection::open(&db).unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }
}
