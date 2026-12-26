//! Mix Coach curriculum storage (schema v9): which lesson a session practised, and one
//! result row per lesson attempt. What a lesson *is* (its pass rule, its skill) lives in
//! the content library and `wheelsync-coach::curriculum`; the library only stores plain
//! rows, so course progress and mastery are always recomputed from history.

use crate::db::{Library, LibraryError, Result, now};
use rusqlite::{Row, params};

/// One lesson attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct LessonResultRow {
    pub id: i64,
    /// Content id, `<pack>.<slug>`.
    pub lesson_id: String,
    /// The practice session evaluated (None: a reading lesson marked done, or the
    /// session was deleted later).
    pub session_id: Option<i64>,
    /// Unix seconds.
    pub at: i64,
    /// Mean of the lesson's targeted axis scores over the attempt (None: nothing scored).
    pub score: Option<f32>,
    pub passed: bool,
    /// Reps (drill) or transitions (free/guided) evaluated, and how many passed.
    pub units: u32,
    pub passed_units: u32,
    pub scoring_version: Option<u32>,
}

/// A new attempt to store.
#[derive(Debug, Clone, PartialEq)]
pub struct NewLessonResult<'a> {
    pub lesson_id: &'a str,
    pub session_id: Option<i64>,
    pub at: i64,
    pub score: Option<f32>,
    pub passed: bool,
    pub units: u32,
    pub passed_units: u32,
    pub scoring_version: Option<u32>,
}

const COLS: &str =
    "id, lesson_id, session_id, at, score, passed, units, passed_units, scoring_version";

fn row_to_result(r: &Row) -> rusqlite::Result<LessonResultRow> {
    Ok(LessonResultRow {
        id: r.get(0)?,
        lesson_id: r.get(1)?,
        session_id: r.get(2)?,
        at: r.get(3)?,
        score: r.get::<_, Option<f64>>(4)?.map(|v| v as f32),
        passed: r.get::<_, i64>(5)? != 0,
        units: r.get(6)?,
        passed_units: r.get(7)?,
        scoring_version: r.get(8)?,
    })
}

fn valid_lesson_id(id: &str) -> bool {
    let mut parts = id.splitn(2, '.');
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    matches!((parts.next(), parts.next()), (Some(p), Some(s)) if ok(p) && ok(s))
}

impl Library {
    /// Tag a session as practice for a curriculum lesson (None clears it).
    pub fn set_session_lesson(&self, id: i64, lesson_id: Option<&str>) -> Result<()> {
        if lesson_id.is_some_and(|l| !valid_lesson_id(l)) {
            return Err(LibraryError::Invalid("lesson id must be <pack>.<slug>"));
        }
        let n = self.conn.execute(
            "UPDATE sessions SET lesson_id = ?2 WHERE id = ?1",
            params![id, lesson_id],
        )?;
        if n == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// Store an attempt. An attempt for the same session and lesson replaces the old one
    /// (re-analysis re-evaluates). Returns the row id.
    pub fn record_lesson_result(&self, r: &NewLessonResult) -> Result<i64> {
        if !valid_lesson_id(r.lesson_id) {
            return Err(LibraryError::Invalid("lesson id must be <pack>.<slug>"));
        }
        if r.score.is_some_and(|s| !s.is_finite()) {
            return Err(LibraryError::Invalid("lesson score must be finite"));
        }
        let tx = self.conn.unchecked_transaction()?;
        if let Some(sid) = r.session_id {
            tx.execute(
                "DELETE FROM lesson_results WHERE session_id = ?1 AND lesson_id = ?2",
                params![sid, r.lesson_id],
            )?;
        }
        tx.execute(
            "INSERT INTO lesson_results
                 (lesson_id, session_id, at, score, passed, units, passed_units, scoring_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                r.lesson_id,
                r.session_id,
                r.at,
                r.score.map(f64::from),
                r.passed as i64,
                r.units,
                r.passed_units,
                r.scoring_version
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    /// A reading lesson (no scored practice) marked done by the learner.
    pub fn mark_lesson_done(&self, lesson_id: &str) -> Result<i64> {
        self.record_lesson_result(&NewLessonResult {
            lesson_id,
            session_id: None,
            at: now(),
            score: None,
            passed: true,
            units: 0,
            passed_units: 0,
            scoring_version: None,
        })
    }

    /// Undo [`Library::mark_lesson_done`]: removes the lesson's manual marks (rows with no
    /// session and no score). Session attempts are kept. Returns how many were removed.
    pub fn unmark_lesson_done(&self, lesson_id: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM lesson_results
             WHERE lesson_id = ?1 AND session_id IS NULL AND score IS NULL AND units = 0",
            [lesson_id],
        )?)
    }

    /// Every attempt, oldest first.
    pub fn lesson_results(&self) -> Result<Vec<LessonResultRow>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {COLS} FROM lesson_results ORDER BY at, id"
        ))?;
        let rows = st.query_map([], row_to_result)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The attempts recorded for one session.
    pub fn session_lesson_results(&self, session_id: i64) -> Result<Vec<LessonResultRow>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {COLS} FROM lesson_results WHERE session_id = ?1 ORDER BY at, id"
        ))?;
        let rows = st.query_map([session_id], row_to_result)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{KIND_GUIDED, TransitionRow};
    use std::path::Path;

    fn new<'a>(
        lesson: &'a str,
        session: Option<i64>,
        at: i64,
        score: Option<f32>,
        passed: bool,
    ) -> NewLessonResult<'a> {
        NewLessonResult {
            lesson_id: lesson,
            session_id: session,
            at,
            score,
            passed,
            units: 4,
            passed_units: if passed { 3 } else { 1 },
            scoring_version: Some(1),
        }
    }

    #[test]
    fn lesson_ids_are_pack_dot_slug() {
        assert!(valid_lesson_id("beatmatching.first_mix"));
        assert!(valid_lesson_id("first_gig_prep.full_run"));
        for bad in ["", "beatmatching", ".x", "x.", "Beat.x", "a.b c", "a.b-c"] {
            assert!(!valid_lesson_id(bad), "{bad}");
        }
    }

    #[test]
    fn session_lesson_tag_round_trips() {
        let lib = Library::open_in_memory().unwrap();
        let id = lib
            .create_session_kind(Path::new("/s"), 48_000, 16, KIND_GUIDED, None)
            .unwrap();
        assert_eq!(lib.get_session(id).unwrap().unwrap().lesson_id, None);
        lib.set_session_lesson(id, Some("beatmatching.first_mix"))
            .unwrap();
        assert_eq!(
            lib.get_session(id).unwrap().unwrap().lesson_id.as_deref(),
            Some("beatmatching.first_mix")
        );
        assert!(lib.set_session_lesson(id, Some("nope")).is_err());
        assert!(matches!(
            lib.set_session_lesson(999, None),
            Err(LibraryError::NotFound)
        ));
        lib.set_session_lesson(id, None).unwrap();
        assert_eq!(lib.get_session(id).unwrap().unwrap().lesson_id, None);
    }

    #[test]
    fn re_evaluating_a_session_replaces_its_attempt() {
        let lib = Library::open_in_memory().unwrap();
        let s = lib.create_session(Path::new("/s"), 48_000, 16).unwrap();
        lib.record_lesson_result(&new("phrasing.clean_exit", Some(s), 10, Some(60.0), false))
            .unwrap();
        lib.record_lesson_result(&new("phrasing.clean_exit", Some(s), 20, Some(90.0), true))
            .unwrap();
        // A different lesson on the same session is its own attempt.
        lib.record_lesson_result(&new("phrasing.long_blend", Some(s), 15, Some(50.0), false))
            .unwrap();
        let all = lib.lesson_results().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].lesson_id, "phrasing.long_blend");
        assert_eq!(
            (
                all[1].score,
                all[1].passed,
                all[1].units,
                all[1].passed_units
            ),
            (Some(90.0), true, 4, 3)
        );
        assert_eq!(lib.session_lesson_results(s).unwrap().len(), 2);
        assert!(
            lib.record_lesson_result(&new("phrasing.x", None, 1, Some(f32::NAN), true))
                .is_err()
        );
        assert!(
            lib.record_lesson_result(&new("bad", None, 1, None, true))
                .is_err()
        );
    }

    #[test]
    fn results_outlive_their_session() {
        let lib = Library::open_in_memory().unwrap();
        let s = lib.create_session(Path::new("/s"), 48_000, 16).unwrap();
        lib.store_session_report(s, 1, Some(80.0), "{}", &Vec::<TransitionRow>::new())
            .unwrap();
        lib.record_lesson_result(&new("phrasing.clean_exit", Some(s), 10, Some(90.0), true))
            .unwrap();
        assert!(lib.delete_session(s).unwrap());
        let all = lib.lesson_results().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].session_id, all[0].passed), (None, true));
    }

    #[test]
    fn manual_marks_can_be_undone_without_touching_attempts() {
        let lib = Library::open_in_memory().unwrap();
        lib.mark_lesson_done("phrasing.count_the_bar").unwrap();
        lib.mark_lesson_done("phrasing.count_the_bar").unwrap();
        let s = lib.create_session(Path::new("/s"), 48_000, 16).unwrap();
        lib.record_lesson_result(&new("phrasing.count_the_bar", Some(s), 5, Some(70.0), true))
            .unwrap();
        let marks = lib.lesson_results().unwrap();
        assert_eq!(marks.len(), 3);
        assert!(
            marks
                .iter()
                .filter(|r| r.session_id.is_none())
                .all(|r| r.passed)
        );
        assert_eq!(lib.unmark_lesson_done("phrasing.count_the_bar").unwrap(), 2);
        let left = lib.lesson_results().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].session_id, Some(s));
    }
}

#[cfg(test)]
mod migration_tests {
    use crate::db::Library;
    use rusqlite::Connection;

    /// A Phase 1 (v8) library with a guided session upgrades to v9 keeping the session,
    /// with no lesson tag and no results yet.
    #[test]
    fn v8_library_migrates_to_v9() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.db");
        {
            let lib = Library::open(&db).unwrap();
            lib.create_session_kind(dir.path(), 48_000, 16, crate::KIND_GUIDED, None)
                .unwrap();
        }
        {
            // Roll the file back to exactly v8: drop the v9 additions.
            let c = Connection::open(&db).unwrap();
            c.execute_batch(
                "DROP INDEX sessions_by_lesson; DROP TABLE lesson_results;
                 ALTER TABLE sessions DROP COLUMN lesson_id; PRAGMA user_version = 8;",
            )
            .unwrap();
        }
        let lib = Library::open(&db).unwrap();
        let s = lib.list_sessions().unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(
            (s[0].kind.as_str(), s[0].lesson_id.as_deref()),
            ("guided", None)
        );
        assert!(lib.lesson_results().unwrap().is_empty());
        lib.mark_lesson_done("beatmatching.hear_the_flam").unwrap();
        let v: i32 = Connection::open(&db)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 9);
    }
}
