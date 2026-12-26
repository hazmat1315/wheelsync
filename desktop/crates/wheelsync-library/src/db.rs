//! SQLite storage. Schema versioning uses `PRAGMA user_version`.

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use wheelsync_core::{
    EnergyProfile, Meter, MusicalKey, NUM_HOT_CUES, TrackAnalysis, TrackFeatures, TrackSource,
    TrackSummary,
};

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("not found")]
    NotFound,
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error(
        "library was written by a newer Wheelsync (schema v{0}, this version supports v{SCHEMA_VERSION})"
    )]
    NewerSchema(i32),
}

pub type Result<T> = std::result::Result<T, LibraryError>;

/// Where a track is in the background analysis (beat grid and key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisStatus {
    /// Waiting for, or in, analysis.
    Pending,
    Done,
    /// The file could not be analysed. Loading or importing the track tries again.
    Failed,
}

/// Whether a track's audio file is in the library yet.
///
/// Instant play creates the row as soon as playback starts (`Downloading`), so the download
/// has somewhere to land and hot cues set while streaming have a track id. Rows that are not
/// `Complete` are left out of listings, search and analysis until the file arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    Complete,
    /// Streaming while the file downloads in the background.
    Downloading,
    /// The download failed or was cancelled; downloading the video again completes the row.
    Failed,
}

impl DownloadStatus {
    fn parse(s: &str) -> DownloadStatus {
        match s {
            "downloading" => DownloadStatus::Downloading,
            "failed" => DownloadStatus::Failed,
            _ => DownloadStatus::Complete,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub duration_ms: u32,
    pub bpm: Option<f32>,
    pub key: Option<MusicalKey>,
    pub path: PathBuf,
    /// Unix seconds.
    pub added_at: i64,
    pub source: TrackSource,
    /// e.g. YouTube video id.
    pub source_id: Option<String>,
    /// Beat grid and key, if this track has been analysed by the current algorithms.
    /// When `None`, `bpm` and `key` may still hold values from elsewhere.
    pub analysis: Option<TrackAnalysis>,
    pub analysis_status: AnalysisStatus,
    pub download_status: DownloadStatus,
}

impl Track {
    pub fn summary(&self) -> TrackSummary {
        TrackSummary {
            id: self.id as u64,
            title: self.title.clone(),
            artist: self.artist.clone(),
            duration_ms: self.duration_ms,
            bpm: self.bpm,
            key: self.key,
            source: self.source,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewTrack {
    pub title: String,
    pub artist: String,
    pub duration_ms: u32,
    pub bpm: Option<f32>,
    pub key: Option<MusicalKey>,
    pub path: PathBuf,
    pub source: TrackSource,
    pub source_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub track_count: u32,
}

pub(crate) const SCHEMA_VERSION: i32 = 9;

/// Version of the analysis stored per track. Raise it when the algorithms improve enough
/// that tracks should be analysed again (known BPM and key values are kept).
const ANALYSIS_VERSION: i32 = 1;

/// Version of the stored [`TrackFeatures`] algorithms. Rows of another version are
/// ignored (and so recomputed lazily, see `track_features`).
const FEATURES_VERSION: i32 = 1;

const SCHEMA_V1: &str = r#"
CREATE TABLE tracks (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    title       TEXT NOT NULL,
    artist      TEXT NOT NULL DEFAULT '',
    duration_ms INTEGER NOT NULL DEFAULT 0,
    bpm         REAL,
    musical_key TEXT,
    path        TEXT NOT NULL UNIQUE,
    added_at    INTEGER NOT NULL,
    source      TEXT NOT NULL CHECK (source IN ('local', 'youtube')),
    source_id   TEXT
);
CREATE INDEX tracks_source_id ON tracks(source, source_id);

CREATE TABLE playlists (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);

CREATE TABLE playlist_tracks (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    track_id    INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, position)
);
CREATE INDEX playlist_tracks_track ON playlist_tracks(track_id);

CREATE VIRTUAL TABLE tracks_fts USING fts5(
    title, artist,
    content = 'tracks', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER tracks_ai AFTER INSERT ON tracks BEGIN
    INSERT INTO tracks_fts(rowid, title, artist) VALUES (new.id, new.title, new.artist);
END;
CREATE TRIGGER tracks_ad AFTER DELETE ON tracks BEGIN
    INSERT INTO tracks_fts(tracks_fts, rowid, title, artist) VALUES ('delete', old.id, old.title, old.artist);
END;
CREATE TRIGGER tracks_au AFTER UPDATE OF title, artist ON tracks BEGIN
    INSERT INTO tracks_fts(tracks_fts, rowid, title, artist) VALUES ('delete', old.id, old.title, old.artist);
    INSERT INTO tracks_fts(rowid, title, artist) VALUES (new.id, new.title, new.artist);
END;
"#;

/// v2: beat grid (with `tracks.bpm`), analysis marker, hot cues. Only adds to v1.
const SCHEMA_V2: &str = r#"
ALTER TABLE tracks ADD COLUMN beat_offset_s REAL NOT NULL DEFAULT 0;
-- 0 = never analysed, otherwise the ANALYSIS_VERSION that produced the values.
ALTER TABLE tracks ADD COLUMN analysis_version INTEGER NOT NULL DEFAULT 0;

CREATE TABLE hot_cues (
    track_id   INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    slot       INTEGER NOT NULL CHECK (slot BETWEEN 0 AND 7),
    position_s REAL NOT NULL CHECK (position_s >= 0),
    PRIMARY KEY (track_id, slot)
) WITHOUT ROWID;
"#;

/// v3: analysis status, so imports can be analysed in the background. A row whose
/// `analysis_version` is not current counts as pending, whatever its status says.
const SCHEMA_V3: &str = r#"
ALTER TABLE tracks ADD COLUMN analysis_status TEXT NOT NULL DEFAULT 'pending'
    CHECK (analysis_status IN ('pending', 'done', 'failed'));
UPDATE tracks SET analysis_status = 'done' WHERE analysis_version > 0;
"#;

/// v4: download status, for instant play (rows created before their file has arrived).
const SCHEMA_V4: &str = r#"
ALTER TABLE tracks ADD COLUMN download_status TEXT NOT NULL DEFAULT 'complete'
    CHECK (download_status IN ('complete', 'downloading', 'failed'));
"#;

/// v5: where the music starts (first downbeat), seconds. NULL = not computed yet: tracks
/// analysed before v5 get it on their next deck load (see `Library::fill_start_offset`).
const SCHEMA_V5: &str = r#"
ALTER TABLE tracks ADD COLUMN start_offset_s REAL;
"#;

/// v6: per-track features for the Auto-DJ — meter / downbeat (`beats_per_bar`,
/// `downbeat_offset_s`) and an energy profile — with the grid they were computed on. No
/// row (or a stale one) = not computed yet: filled lazily by analysis of new tracks, deck
/// loads and the Auto-DJ planner while it is active. A separate table so the `tracks`
/// row stays as it was.
const SCHEMA_V6: &str = r#"
CREATE TABLE track_features (
    track_id            INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    version             INTEGER NOT NULL,
    grid_bpm            REAL,
    grid_offset_s       REAL NOT NULL,
    beats_per_bar       INTEGER CHECK (beats_per_bar IN (3, 4, 6)),
    downbeat_offset_s   REAL,
    downbeat_confidence REAL,
    energy              REAL,
    loudness_db         REAL,
    centroid            REAL,
    onset_rate          REAL,
    band_low            REAL,
    band_mid            REAL,
    band_high           REAL
);
"#;

/// v7: Mix Coach practice sessions. A session is one recording (`dir` holds `mix.wav` and
/// its timeline); analysis fills `session_transitions` with one row per detected
/// transition and `transition_scores` with one row per scoring axis (`score` NULL = not
/// applicable, e.g. beat drift on a hard cut). `session_events` is the control-event log
/// of the recording, tagged human or Auto-DJ. Track ids are not foreign keys: a session
/// outlives the tracks it played.
const SCHEMA_V7: &str = r#"
CREATE TABLE sessions (
    id               INTEGER PRIMARY KEY,
    started_at       INTEGER NOT NULL,
    dir              TEXT NOT NULL,
    duration_s       REAL NOT NULL DEFAULT 0,
    sample_rate      INTEGER NOT NULL,
    bit_depth        INTEGER NOT NULL CHECK (bit_depth IN (16, 24)),
    status           TEXT NOT NULL DEFAULT 'recording'
                     CHECK (status IN ('recording', 'recorded', 'analysed', 'failed')),
    scoring_version  INTEGER,
    overall_score    REAL,
    transition_count INTEGER NOT NULL DEFAULT 0,
    analysed_at      INTEGER,
    summary_json     TEXT
);
CREATE TABLE session_transitions (
    id            INTEGER PRIMARY KEY,
    session_id    INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    idx           INTEGER NOT NULL,
    start_s       REAL NOT NULL,
    end_s         REAL NOT NULL,
    crossover_s   REAL NOT NULL,
    from_deck     INTEGER NOT NULL,
    to_deck       INTEGER NOT NULL,
    from_track_id INTEGER,
    to_track_id   INTEGER,
    overall_score REAL,
    details_json  TEXT NOT NULL,
    UNIQUE (session_id, idx)
);
CREATE TABLE transition_scores (
    transition_id INTEGER NOT NULL REFERENCES session_transitions(id) ON DELETE CASCADE,
    axis          TEXT NOT NULL,
    score         REAL,
    details_json  TEXT NOT NULL,
    PRIMARY KEY (transition_id, axis)
);
CREATE TABLE session_events (
    id           INTEGER PRIMARY KEY,
    session_id   INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    t_s          REAL NOT NULL,
    source       TEXT NOT NULL CHECK (source IN ('human', 'auto')),
    kind         TEXT NOT NULL,
    payload_json TEXT NOT NULL
);
CREATE INDEX session_events_by_time ON session_events (session_id, t_s);
"#;

/// v8: Mix Coach Phase 1. `kind` says what a session was (`free` practice, the `guided`
/// first mix, or a drill: `loop`, `tempo_ladder`, `blind`) and `drill_json` holds the
/// drill's plan and rep marks (owned by `wheelsync-coach`). Indexes back the recording
/// library's filters (date range, kind, track pair).
const SCHEMA_V8: &str = r#"
ALTER TABLE sessions ADD COLUMN kind TEXT NOT NULL DEFAULT 'free';
ALTER TABLE sessions ADD COLUMN drill_json TEXT;
CREATE INDEX sessions_by_start ON sessions (started_at);
CREATE INDEX session_transitions_by_pair ON session_transitions (from_track_id, to_track_id);
"#;

/// v9: Mix Coach Phase 2 (curriculum). `sessions.lesson_id` says which curriculum lesson a
/// session was practice for (NULL: none). `lesson_results` holds one row per lesson
/// attempt: an analysed session evaluated against its lesson's pass rule (`session_id`
/// set; re-analysis replaces the row), or a reading lesson the learner marked done
/// (`session_id` NULL). Results outlive their session (`ON DELETE SET NULL`): a passed
/// lesson stays passed when the recording is deleted. Lesson ids are content ids
/// (`<pack>.<slug>`), not foreign keys: content can be renamed without losing history.
const SCHEMA_V9: &str = r#"
ALTER TABLE sessions ADD COLUMN lesson_id TEXT;
CREATE TABLE lesson_results (
    id              INTEGER PRIMARY KEY,
    lesson_id       TEXT NOT NULL,
    session_id      INTEGER REFERENCES sessions(id) ON DELETE SET NULL,
    at              INTEGER NOT NULL,
    score           REAL,
    passed          INTEGER NOT NULL CHECK (passed IN (0, 1)),
    units           INTEGER NOT NULL DEFAULT 0,
    passed_units    INTEGER NOT NULL DEFAULT 0,
    scoring_version INTEGER
);
CREATE INDEX lesson_results_by_lesson ON lesson_results (lesson_id, at);
CREATE INDEX lesson_results_by_session ON lesson_results (session_id);
CREATE INDEX sessions_by_lesson ON sessions (lesson_id);
"#;

/// `MIGRATIONS[n]` upgrades schema version n to n + 1. Never edit a released entry.
const MIGRATIONS: [&str; SCHEMA_VERSION as usize] = [
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7, SCHEMA_V8,
    SCHEMA_V9,
];

const FEATURE_COLS: &str = "track_id, grid_bpm, grid_offset_s, beats_per_bar, downbeat_offset_s, downbeat_confidence, energy, loudness_db, centroid, onset_rate, band_low, band_mid, band_high";

fn row_to_features(r: &Row) -> rusqlite::Result<(i64, TrackFeatures)> {
    let f32_of = |i: usize| -> rusqlite::Result<Option<f32>> {
        Ok(r.get::<_, Option<f64>>(i)?.map(|v| v as f32))
    };
    let meter = match (r.get::<_, Option<u8>>(3)?, r.get::<_, Option<f64>>(4)?) {
        (Some(bpb), Some(off)) => Some(Meter {
            beats_per_bar: bpb,
            downbeat_offset_s: off,
            confidence: f32_of(5)?.unwrap_or(0.0),
        }),
        _ => None,
    };
    let energy = match (f32_of(6)?, f32_of(7)?, f32_of(8)?, f32_of(9)?) {
        (Some(energy), Some(loudness_db), Some(centroid), Some(onset_rate)) => {
            Some(EnergyProfile {
                energy,
                loudness_db,
                centroid,
                onset_rate,
                bands: [
                    f32_of(10)?.unwrap_or(0.0),
                    f32_of(11)?.unwrap_or(0.0),
                    f32_of(12)?.unwrap_or(0.0),
                ],
            })
        }
        _ => None,
    };
    Ok((
        r.get(0)?,
        TrackFeatures {
            grid_bpm: f32_of(1)?,
            grid_offset_s: r.get(2)?,
            meter,
            energy,
        },
    ))
}

const TRACK_COLS: &str = "t.id, t.title, t.artist, t.duration_ms, t.bpm, t.musical_key, t.path, t.added_at, t.source, t.source_id, t.beat_offset_s, t.analysis_version, t.analysis_status, t.download_status, t.start_offset_s";

fn source_str(s: TrackSource) -> &'static str {
    match s {
        TrackSource::Local => "local",
        TrackSource::YouTube => "youtube",
    }
}

fn row_to_track(r: &Row) -> rusqlite::Result<Track> {
    let key: Option<String> = r.get(5)?;
    let source: String = r.get(8)?;
    let path: String = r.get(6)?;
    let bpm = r.get::<_, Option<f64>>(4)?.map(|b| b as f32);
    let key = key.and_then(|k| MusicalKey::parse_camelot(&k));
    let beat_offset_s = r.get(10)?;
    let status: String = r.get(12)?;
    let analysis_status = match status.as_str() {
        _ if r.get::<_, i32>(11)? != ANALYSIS_VERSION => AnalysisStatus::Pending,
        "done" => AnalysisStatus::Done,
        "failed" => AnalysisStatus::Failed,
        _ => AnalysisStatus::Pending,
    };
    Ok(Track {
        id: r.get(0)?,
        title: r.get(1)?,
        artist: r.get(2)?,
        duration_ms: r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32,
        bpm,
        key,
        path: PathBuf::from(path),
        added_at: r.get(7)?,
        source: if source == "youtube" {
            TrackSource::YouTube
        } else {
            TrackSource::Local
        },
        source_id: r.get(9)?,
        analysis: (analysis_status == AnalysisStatus::Done).then_some(TrackAnalysis {
            bpm,
            beat_offset_s,
            key,
            start_offset_s: r.get(14)?,
        }),
        analysis_status,
        download_status: DownloadStatus::parse(&r.get::<_, String>(13)?),
    })
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Turn free text into a safe FTS5 query: every token must prefix-match (AND).
/// Quotes and FTS operators in user input are neutralised.
pub fn fts_query(input: &str) -> Option<String> {
    let tokens: Vec<String> = input
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect();
    (!tokens.is_empty()).then(|| tokens.join(" "))
}

pub struct Library {
    pub(crate) conn: Connection,
}

impl Library {
    pub fn open(path: &Path) -> Result<Library> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Library> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Library> {
        conn.pragma_update(None, "foreign_keys", true)?;
        // WAL lets the UI read while the link server writes. In-memory DBs ignore it.
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        Self::migrate(&mut conn)?;
        // A download that was running when the app stopped will never finish now.
        conn.execute(
            "UPDATE tracks SET download_status = 'failed' WHERE download_status = 'downloading'",
            [],
        )?;
        Ok(Library { conn })
    }

    /// Bring the schema up to date, all or nothing. The write lock is taken before reading
    /// the version, so two processes opening the same library can't both migrate it.
    fn migrate(conn: &mut Connection) -> Result<()> {
        let version = |c: &Connection| -> rusqlite::Result<i32> {
            c.query_row("PRAGMA user_version", [], |r| r.get(0))
        };
        if version(conn)? == SCHEMA_VERSION {
            return Ok(());
        }
        let tx = Transaction::new(conn, TransactionBehavior::Immediate)?;
        let from = version(&tx)?;
        if from > SCHEMA_VERSION {
            return Err(LibraryError::NewerSchema(from));
        }
        for sql in &MIGRATIONS[from.max(0) as usize..] {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    }

    /// Insert a track, or update the metadata of the track already stored at that path.
    /// It is left pending analysis, unless the stored analysis still applies.
    pub fn add_track(&self, t: &NewTrack) -> Result<i64> {
        if t.title.trim().is_empty() {
            return Err(LibraryError::Invalid("title must not be empty"));
        }
        let path = t.path.to_string_lossy();
        let id = self.conn.query_row(
            "INSERT INTO tracks (title, artist, duration_ms, bpm, musical_key, path, added_at, source, source_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(path) DO UPDATE SET
                title = excluded.title, artist = excluded.artist, duration_ms = excluded.duration_ms,
                analysis_status = CASE WHEN excluded.bpm IS NULL AND excluded.musical_key IS NULL
                    AND analysis_status = 'done' THEN 'done' ELSE 'pending' END,
                analysis_version = CASE WHEN excluded.bpm IS NULL AND excluded.musical_key IS NULL
                    AND analysis_status = 'done' THEN analysis_version ELSE 0 END,
                bpm = COALESCE(excluded.bpm, bpm), musical_key = COALESCE(excluded.musical_key, musical_key),
                source = excluded.source, source_id = excluded.source_id,
                download_status = 'complete'
             RETURNING id",
            params![
                t.title.trim(),
                t.artist.trim(),
                t.duration_ms as i64,
                t.bpm.map(|b| b as f64),
                t.key.map(|k| k.camelot()),
                path,
                now(),
                source_str(t.source),
                t.source_id
            ],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    /// Create (or reuse) the row of a track whose file is still downloading — instant play.
    /// An existing row for the same source id is reused and marked downloading again, so a
    /// retried download keeps the track id (and its hot cues).
    pub fn add_pending_download(&self, t: &NewTrack) -> Result<i64> {
        if let (src, Some(sid)) = (t.source, &t.source_id)
            && let Some(existing) = self.find_by_source_id(src, sid)?
        {
            self.conn.execute(
                "UPDATE tracks SET download_status = 'downloading' WHERE id = ?1",
                [existing.id],
            )?;
            return Ok(existing.id);
        }
        let id = self.add_track(t)?;
        self.conn.execute(
            "UPDATE tracks SET download_status = 'downloading' WHERE id = ?1",
            [id],
        )?;
        Ok(id)
    }

    /// The file of track `id` has arrived at `t.path`: store it (and the final metadata) and
    /// queue the track for analysis.
    pub fn complete_download(&self, id: i64, t: &NewTrack) -> Result<()> {
        if t.title.trim().is_empty() {
            return Err(LibraryError::Invalid("title must not be empty"));
        }
        let path = t.path.to_string_lossy();
        // Another row may already own that path (e.g. a plain download of the same video).
        if let Some(other) = self
            .conn
            .query_row(
                "SELECT id FROM tracks WHERE path = ?1 AND id <> ?2",
                params![path, id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            self.conn
                .execute("DELETE FROM tracks WHERE id = ?1", [other])?;
        }
        let n = self.conn.execute(
            "UPDATE tracks SET title = ?2, artist = ?3, duration_ms = ?4, path = ?5,
                source = ?6, source_id = ?7, download_status = 'complete',
                analysis_status = 'pending', analysis_version = 0
             WHERE id = ?1",
            params![
                id,
                t.title.trim(),
                t.artist.trim(),
                t.duration_ms as i64,
                path,
                source_str(t.source),
                t.source_id
            ],
        )?;
        if n == 0 {
            Err(LibraryError::NotFound)
        } else {
            Ok(())
        }
    }

    /// The download of track `id` failed or was cancelled (it can be retried).
    pub fn fail_download(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET download_status = 'failed' WHERE id = ?1 AND download_status <> 'complete'",
            [id],
        )?;
        Ok(())
    }

    /// The library track stored at `path`, if any (exact path match).
    pub fn track_id_by_path(&self, path: &Path) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM tracks WHERE path = ?1 ORDER BY id LIMIT 1",
                [path.to_string_lossy()],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn get_track(&self, id: i64) -> Result<Option<Track>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {TRACK_COLS} FROM tracks t WHERE t.id = ?1"),
                [id],
                row_to_track,
            )
            .optional()?)
    }

    pub fn find_by_source_id(&self, source: TrackSource, source_id: &str) -> Result<Option<Track>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {TRACK_COLS} FROM tracks t WHERE t.source = ?1 AND t.source_id = ?2"
                ),
                params![source_str(source), source_id],
                row_to_track,
            )
            .optional()?)
    }

    /// Store analysis results (beat grid and key) and mark the track as analysed.
    pub fn update_analysis(&self, id: i64, a: &TrackAnalysis) -> Result<()> {
        if !a.beat_offset_s.is_finite() {
            return Err(LibraryError::Invalid("beat offset must be finite"));
        }
        if a.start_offset_s.is_some_and(|s| !s.is_finite() || s < 0.0) {
            return Err(LibraryError::Invalid(
                "start offset must be finite and >= 0",
            ));
        }
        // A `None` start offset (e.g. after a grid edit) is stored as NULL and recomputed
        // from the new grid on the next load.
        let n = self.conn.execute(
            "UPDATE tracks SET bpm = ?2, musical_key = ?3, beat_offset_s = ?4,
                analysis_version = ?5, analysis_status = 'done', start_offset_s = ?6
             WHERE id = ?1",
            params![
                id,
                a.bpm.map(|b| b as f64),
                a.key.map(|k| k.camelot()),
                a.beat_offset_s,
                ANALYSIS_VERSION,
                a.start_offset_s
            ],
        )?;
        if n == 0 {
            Err(LibraryError::NotFound)
        } else {
            Ok(())
        }
    }

    /// Store the start offset computed on load for a track analysed before start offsets
    /// existed (lazy backfill). Only fills a missing value, and only while the stored grid
    /// is still the one `a` was computed from, so a grid edit made meanwhile wins. Returns
    /// whether it was stored.
    pub fn fill_start_offset(&self, id: i64, a: &TrackAnalysis) -> Result<bool> {
        let Some(start) = a.start_offset_s.filter(|s| s.is_finite() && *s >= 0.0) else {
            return Err(LibraryError::Invalid(
                "start offset must be finite and >= 0",
            ));
        };
        let n = self.conn.execute(
            "UPDATE tracks SET start_offset_s = ?2
             WHERE id = ?1 AND start_offset_s IS NULL AND analysis_status = 'done'
                AND analysis_version = ?3 AND bpm IS ?4 AND beat_offset_s = ?5",
            params![
                id,
                start,
                ANALYSIS_VERSION,
                a.bpm.map(|b| b as f64),
                a.beat_offset_s
            ],
        )?;
        Ok(n > 0)
    }

    /// Record that a track can't be analysed, so it isn't tried over and over. Known BPM and
    /// key values stay.
    pub fn mark_analysis_failed(&self, id: i64) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE tracks SET analysis_version = ?2, analysis_status = 'failed' WHERE id = ?1",
            params![id, ANALYSIS_VERSION],
        )?;
        if n == 0 {
            Err(LibraryError::NotFound)
        } else {
            Ok(())
        }
    }

    /// The next track to analyse: the newest one that is pending.
    pub fn next_pending_analysis(&self) -> Result<Option<Track>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {TRACK_COLS} FROM tracks t
             WHERE (t.analysis_status = 'pending' OR t.analysis_version <> ?1)
                AND t.download_status = 'complete'
             ORDER BY t.added_at DESC, t.id DESC LIMIT 1"
        ))?;
        Ok(st.query_row([ANALYSIS_VERSION], row_to_track).optional()?)
    }

    /// Store a track's features (replacing any). Non-finite values are refused.
    pub fn store_features(&self, id: i64, f: &TrackFeatures) -> Result<()> {
        let finite = f.grid_offset_s.is_finite()
            && f.grid_bpm.is_none_or(f32::is_finite)
            && f.meter.is_none_or(|m| {
                m.downbeat_offset_s.is_finite()
                    && m.confidence.is_finite()
                    && matches!(m.beats_per_bar, 3 | 4 | 6)
            })
            && f.energy.is_none_or(|e| {
                [e.energy, e.loudness_db, e.centroid, e.onset_rate]
                    .iter()
                    .chain(&e.bands)
                    .all(|v| v.is_finite())
            });
        if !finite {
            return Err(LibraryError::Invalid("features must be finite"));
        }
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM tracks WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(LibraryError::NotFound);
        }
        let m = f.meter;
        let e = f.energy;
        self.conn.execute(
            &format!(
                "INSERT OR REPLACE INTO track_features ({FEATURE_COLS}, version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
            ),
            params![
                id,
                f.grid_bpm.map(|b| b as f64),
                f.grid_offset_s,
                m.map(|m| m.beats_per_bar),
                m.map(|m| m.downbeat_offset_s),
                m.map(|m| m.confidence as f64),
                e.map(|e| e.energy as f64),
                e.map(|e| e.loudness_db as f64),
                e.map(|e| e.centroid as f64),
                e.map(|e| e.onset_rate as f64),
                e.map(|e| e.bands[0] as f64),
                e.map(|e| e.bands[1] as f64),
                e.map(|e| e.bands[2] as f64),
                FEATURES_VERSION,
            ],
        )?;
        Ok(())
    }

    /// A track's stored features (current algorithm version only). They may have been
    /// computed on an older grid: check [`TrackFeatures::matches_grid`].
    pub fn track_features(&self, id: i64) -> Result<Option<TrackFeatures>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {FEATURE_COLS} FROM track_features WHERE track_id = ?1 AND version = ?2"
        ))?;
        Ok(st
            .query_row(params![id, FEATURES_VERSION], row_to_features)
            .optional()?
            .map(|(_, f)| f))
    }

    /// Every stored feature row of the current version, by track id.
    pub fn all_track_features(&self) -> Result<HashMap<i64, TrackFeatures>> {
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT {FEATURE_COLS} FROM track_features WHERE version = ?1"
        ))?;
        let rows = st.query_map([FEATURES_VERSION], row_to_features)?;
        Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
    }

    /// Stored hot cues of a track, seconds. All empty for unknown tracks.
    pub fn hot_cues(&self, track_id: i64) -> Result<[Option<f64>; NUM_HOT_CUES]> {
        let mut st = self
            .conn
            .prepare_cached("SELECT slot, position_s FROM hot_cues WHERE track_id = ?1")?;
        let mut cues = [None; NUM_HOT_CUES];
        for row in st.query_map([track_id], |r| Ok((r.get::<_, u8>(0)?, r.get(1)?)))? {
            let (slot, position_s) = row?;
            if let Some(c) = cues.get_mut(slot as usize) {
                *c = Some(position_s);
            }
        }
        Ok(cues)
    }

    /// Store (or, with `None`, clear) one hot cue slot.
    pub fn set_hot_cue(&self, track_id: i64, slot: u8, position_s: Option<f64>) -> Result<()> {
        if slot as usize >= NUM_HOT_CUES {
            return Err(LibraryError::Invalid("hot cue slot out of range"));
        }
        let Some(p) = position_s else {
            self.conn.execute(
                "DELETE FROM hot_cues WHERE track_id = ?1 AND slot = ?2",
                params![track_id, slot],
            )?;
            return Ok(());
        };
        if !(p.is_finite() && p >= 0.0) {
            return Err(LibraryError::Invalid("hot cue position must be >= 0"));
        }
        // SELECT from tracks so a track deleted meanwhile is "not found", not an FK error.
        let n = self.conn.execute(
            "INSERT INTO hot_cues (track_id, slot, position_s)
             SELECT id, ?2, ?3 FROM tracks WHERE id = ?1
             ON CONFLICT(track_id, slot) DO UPDATE SET position_s = excluded.position_s",
            params![track_id, slot, p],
        )?;
        if n == 0 {
            Err(LibraryError::NotFound)
        } else {
            Ok(())
        }
    }

    pub fn update_metadata(&self, id: i64, title: &str, artist: &str) -> Result<()> {
        if title.trim().is_empty() {
            return Err(LibraryError::Invalid("title must not be empty"));
        }
        let n = self.conn.execute(
            "UPDATE tracks SET title = ?2, artist = ?3 WHERE id = ?1",
            params![id, title.trim(), artist.trim()],
        )?;
        if n == 0 {
            Err(LibraryError::NotFound)
        } else {
            Ok(())
        }
    }

    /// Remove a track from the library (the audio file is left on disk).
    pub fn delete_track(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM tracks WHERE id = ?1", [id])?
            > 0)
    }

    pub fn count_tracks(&self) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM tracks WHERE download_status = 'complete'",
            [],
            |r| r.get(0),
        )?)
    }

    /// All tracks, newest first.
    pub fn list_tracks(&self, offset: u32, limit: u32) -> Result<Vec<Track>> {
        let mut st = self
            .conn
            .prepare(&format!("SELECT {TRACK_COLS} FROM tracks t WHERE t.download_status = 'complete' ORDER BY t.added_at DESC, t.id DESC LIMIT ?1 OFFSET ?2"))?;
        let rows = st.query_map(params![limit, offset], row_to_track)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Prefix full-text search over title and artist, best matches first.
    /// Empty / punctuation-only queries list the whole library. Returns `(page, total)`.
    pub fn search(&self, query: &str, offset: u32, limit: u32) -> Result<(Vec<Track>, u32)> {
        let Some(q) = fts_query(query) else {
            return Ok((self.list_tracks(offset, limit)?, self.count_tracks()?));
        };
        let total: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM tracks_fts f JOIN tracks t ON t.id = f.rowid
             WHERE tracks_fts MATCH ?1 AND t.download_status = 'complete'",
            [&q],
            |r| r.get(0),
        )?;
        let mut st = self.conn.prepare(&format!(
            "SELECT {TRACK_COLS} FROM tracks_fts f JOIN tracks t ON t.id = f.rowid
             WHERE tracks_fts MATCH ?1 AND t.download_status = 'complete' ORDER BY bm25(tracks_fts, 2.0, 1.0), t.id LIMIT ?2 OFFSET ?3"
        ))?;
        let rows = st.query_map(params![q, limit, offset], row_to_track)?;
        Ok((rows.collect::<rusqlite::Result<_>>()?, total))
    }

    // -- playlists / crates ------------------------------------------------------------

    pub fn create_playlist(&self, name: &str) -> Result<i64> {
        let name = name.trim();
        if name.is_empty() {
            return Err(LibraryError::Invalid("playlist name must not be empty"));
        }
        Ok(self.conn.query_row(
            "INSERT INTO playlists (name, created_at) VALUES (?1, ?2) RETURNING id",
            params![name, now()],
            |r| r.get(0),
        )?)
    }

    pub fn rename_playlist(&self, id: i64, name: &str) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE playlists SET name = ?2 WHERE id = ?1",
            params![id, name.trim()],
        )?;
        if n == 0 {
            Err(LibraryError::NotFound)
        } else {
            Ok(())
        }
    }

    pub fn delete_playlist(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM playlists WHERE id = ?1", [id])?
            > 0)
    }

    pub fn list_playlists(&self) -> Result<Vec<Playlist>> {
        let mut st = self.conn.prepare(
            "SELECT p.id, p.name, (SELECT COUNT(*) FROM playlist_tracks pt WHERE pt.playlist_id = p.id)
             FROM playlists p ORDER BY p.name COLLATE NOCASE",
        )?;
        let rows = st.query_map([], |r| {
            Ok(Playlist {
                id: r.get(0)?,
                name: r.get(1)?,
                track_count: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Append a track to a playlist. Returns its position.
    pub fn add_to_playlist(&self, playlist_id: i64, track_id: i64) -> Result<u32> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM playlists WHERE id = ?1)",
            [playlist_id],
            |r| r.get(0),
        )?;
        if !exists || self.get_track(track_id)?.is_none() {
            return Err(LibraryError::NotFound);
        }
        Ok(self.conn.query_row(
            "INSERT INTO playlist_tracks (playlist_id, track_id, position)
             VALUES (?1, ?2, (SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1))
             RETURNING position",
            params![playlist_id, track_id],
            |r| r.get(0),
        )?)
    }

    /// Remove the entry at `position` and close the gap.
    pub fn remove_from_playlist(&self, playlist_id: i64, position: u32) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2",
            params![playlist_id, position],
        )?;
        if n == 0 {
            return Err(LibraryError::NotFound);
        }
        // Two-step renumber avoids transient PRIMARY KEY collisions.
        tx.execute(
            "UPDATE playlist_tracks SET position = -position WHERE playlist_id = ?1 AND position > ?2",
            params![playlist_id, position],
        )?;
        tx.execute(
            "UPDATE playlist_tracks SET position = -position - 1 WHERE playlist_id = ?1 AND position < 0",
            params![playlist_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Tracks of a playlist in order. Returns `(page, total)`.
    pub fn playlist_tracks(
        &self,
        playlist_id: i64,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Track>, u32)> {
        let total: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM playlist_tracks WHERE playlist_id = ?1",
            [playlist_id],
            |r| r.get(0),
        )?;
        let mut st = self.conn.prepare(&format!(
            "SELECT {TRACK_COLS} FROM playlist_tracks pt JOIN tracks t ON t.id = pt.track_id
             WHERE pt.playlist_id = ?1 ORDER BY pt.position LIMIT ?2 OFFSET ?3"
        ))?;
        let rows = st.query_map(params![playlist_id, limit, offset], row_to_track)?;
        Ok((rows.collect::<rusqlite::Result<_>>()?, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nt(title: &str, artist: &str, path: &str) -> NewTrack {
        NewTrack {
            title: title.into(),
            artist: artist.into(),
            duration_ms: 200_000,
            bpm: None,
            key: None,
            path: PathBuf::from(path),
            source: TrackSource::Local,
            source_id: None,
        }
    }

    fn seeded() -> Library {
        let lib = Library::open_in_memory().unwrap();
        lib.add_track(&nt("Strobe", "deadmau5", "/m/strobe.m4a"))
            .unwrap();
        lib.add_track(&nt("Ghosts 'n' Stuff", "deadmau5", "/m/ghosts.m4a"))
            .unwrap();
        lib.add_track(&nt("Opus", "Eric Prydz", "/m/opus.m4a"))
            .unwrap();
        lib.add_track(&nt("Café del Mar", "Energy 52", "/m/cafe.m4a"))
            .unwrap();
        lib
    }

    #[test]
    fn crud_roundtrip() {
        let lib = Library::open_in_memory().unwrap();
        let mut t = nt("Title", "Artist", "/x/a.m4a");
        t.bpm = Some(128.0);
        t.key = MusicalKey::parse_camelot("8A");
        t.source = TrackSource::YouTube;
        t.source_id = Some("abc123def45".into());
        let id = lib.add_track(&t).unwrap();
        let got = lib.get_track(id).unwrap().unwrap();
        assert_eq!(got.title, "Title");
        assert_eq!(got.bpm, Some(128.0));
        assert_eq!(got.key, t.key);
        assert_eq!(got.source, TrackSource::YouTube);
        assert!(got.added_at > 1_700_000_000);
        assert_eq!(
            lib.find_by_source_id(TrackSource::YouTube, "abc123def45")
                .unwrap()
                .unwrap()
                .id,
            id
        );

        assert_eq!(got.analysis, None, "a BPM alone is not an analysis");
        let analysis = TrackAnalysis {
            bpm: Some(126.5),
            beat_offset_s: 0.125,
            key: None,
            start_offset_s: Some(3.75),
        };
        lib.update_analysis(id, &analysis).unwrap();
        lib.update_metadata(id, "New", "Person").unwrap();
        let got = lib.get_track(id).unwrap().unwrap();
        assert_eq!(
            (got.title.as_str(), got.artist.as_str(), got.bpm, got.key),
            ("New", "Person", Some(126.5), None)
        );
        assert!(matches!(
            lib.update_analysis(999, &analysis),
            Err(LibraryError::NotFound)
        ));

        // Same path upserts instead of duplicating, keeping analysis.
        let id2 = lib.add_track(&nt("Renamed", "Artist", "/x/a.m4a")).unwrap();
        assert_eq!(id, id2);
        assert_eq!(lib.count_tracks().unwrap(), 1);
        let got = lib.get_track(id).unwrap().unwrap();
        assert_eq!((got.bpm, got.analysis), (Some(126.5), Some(analysis)));
        // …unless the import brings its own BPM: the old grid no longer fits.
        let mut t = nt("Renamed", "Artist", "/x/a.m4a");
        t.bpm = Some(63.25);
        lib.add_track(&t).unwrap();
        let got = lib.get_track(id).unwrap().unwrap();
        assert_eq!((got.bpm, got.analysis), (Some(63.25), None));

        assert!(lib.delete_track(id).unwrap());
        assert!(!lib.delete_track(id).unwrap());
        assert!(lib.get_track(id).unwrap().is_none());
        assert!(matches!(
            lib.add_track(&nt("  ", "a", "/y")),
            Err(LibraryError::Invalid(_))
        ));
    }

    #[test]
    fn search_prefix_and_ranking() {
        let lib = seeded();
        let (r, total) = lib.search("dead", 0, 10).unwrap();
        assert_eq!(total, 2);
        assert!(r.iter().all(|t| t.artist == "deadmau5"));
        let (r, _) = lib.search("strobe deadm", 0, 10).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].title, "Strobe");
        // Diacritics folded, punctuation harmless, FTS syntax neutralised.
        assert_eq!(
            lib.search("cafe", 0, 10).unwrap().0[0].title,
            "Café del Mar"
        );
        assert_eq!(lib.search("ghosts 'n'", 0, 10).unwrap().1, 1);
        assert_eq!(lib.search("\"opus\" OR NEAR(", 0, 10).unwrap().1, 0);
        assert_eq!(lib.search("opus)", 0, 10).unwrap().1, 1);
        // Empty → everything; paging.
        let (page, total) = lib.search("   ", 1, 2).unwrap();
        assert_eq!((page.len(), total), (2, 4));
        assert_eq!(lib.search("nomatch", 0, 10).unwrap().1, 0);
    }

    #[test]
    fn search_index_tracks_updates_and_deletes() {
        let lib = seeded();
        let opus = lib.search("opus", 0, 1).unwrap().0[0].id;
        lib.update_metadata(opus, "Pjanoo", "Eric Prydz").unwrap();
        assert_eq!(lib.search("opus", 0, 10).unwrap().1, 0);
        assert_eq!(lib.search("pjan", 0, 10).unwrap().1, 1);
        lib.delete_track(opus).unwrap();
        assert_eq!(lib.search("prydz", 0, 10).unwrap().1, 0);
    }

    #[test]
    fn playlists() {
        let lib = seeded();
        let all = lib.list_tracks(0, 100).unwrap();
        let p = lib.create_playlist("Warmup").unwrap();
        let q = lib.create_playlist("Peak").unwrap();
        assert!(lib.create_playlist("Warmup").is_err(), "names are unique");
        for t in &all[..3] {
            lib.add_to_playlist(p, t.id).unwrap();
        }
        lib.add_to_playlist(p, all[0].id).unwrap(); // duplicates allowed in a set list
        let pls = lib.list_playlists().unwrap();
        assert_eq!(
            pls.iter()
                .map(|p| (p.name.as_str(), p.track_count))
                .collect::<Vec<_>>(),
            vec![("Peak", 0), ("Warmup", 4)]
        );
        let (tracks, total) = lib.playlist_tracks(p, 0, 100).unwrap();
        assert_eq!(total, 4);
        assert_eq!(
            tracks.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![all[0].id, all[1].id, all[2].id, all[0].id]
        );
        lib.remove_from_playlist(p, 1).unwrap();
        let (tracks, _) = lib.playlist_tracks(p, 0, 100).unwrap();
        assert_eq!(
            tracks.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![all[0].id, all[2].id, all[0].id]
        );
        assert_eq!(
            lib.add_to_playlist(p, all[3].id).unwrap(),
            3,
            "positions stay dense"
        );
        assert!(matches!(
            lib.add_to_playlist(p, 9999),
            Err(LibraryError::NotFound)
        ));
        // Deleting a track removes it from playlists.
        lib.delete_track(all[0].id).unwrap();
        assert_eq!(lib.playlist_tracks(p, 0, 100).unwrap().1, 2);
        lib.rename_playlist(q, "Peak Time").unwrap();
        assert!(lib.delete_playlist(q).unwrap());
        assert_eq!(lib.list_playlists().unwrap().len(), 1);
    }

    #[test]
    fn persists_on_disk_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/library.sqlite");
        {
            let lib = Library::open(&path).unwrap();
            lib.add_track(&nt("Keep", "Me", "/k.m4a")).unwrap();
        }
        let lib = Library::open(&path).unwrap();
        assert_eq!(lib.search("keep", 0, 5).unwrap().1, 1);
    }

    #[test]
    fn hot_cues_and_grid_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite");
        let analysis = TrackAnalysis {
            bpm: Some(174.02),
            beat_offset_s: 0.0987654321,
            key: MusicalKey::parse_camelot("11B"),
            start_offset_s: Some(12.345678901),
        };
        let (a, b) = {
            let lib = Library::open(&path).unwrap();
            let a = lib.add_track(&nt("A", "", "/a.m4a")).unwrap();
            let b = lib.add_track(&nt("B", "", "/b.m4a")).unwrap();
            lib.update_analysis(a, &analysis).unwrap();
            for slot in 0..NUM_HOT_CUES as u8 {
                lib.set_hot_cue(a, slot, Some(slot as f64 * 1.5)).unwrap();
            }
            lib.set_hot_cue(a, 2, Some(77.123456789)).unwrap(); // overwrite
            lib.set_hot_cue(a, 5, None).unwrap();
            lib.set_hot_cue(a, 5, None).unwrap(); // clearing an empty slot is fine
            (a, b)
        };
        let lib = Library::open(&path).unwrap();
        assert_eq!(lib.get_track(a).unwrap().unwrap().analysis, Some(analysis));
        assert_eq!(
            lib.hot_cues(a).unwrap(),
            [
                Some(0.0),
                Some(1.5),
                Some(77.123456789),
                Some(4.5),
                Some(6.0),
                None,
                Some(9.0),
                Some(10.5)
            ]
        );
        assert_eq!(lib.hot_cues(b).unwrap(), [None; NUM_HOT_CUES]);

        for (slot, pos) in [(8, 1.0), (0, -1.0), (0, f64::NAN)] {
            assert!(matches!(
                lib.set_hot_cue(a, slot, Some(pos)),
                Err(LibraryError::Invalid(_))
            ));
        }
        assert!(matches!(
            lib.set_hot_cue(999, 0, Some(1.0)),
            Err(LibraryError::NotFound)
        ));
        lib.delete_track(a).unwrap();
        assert_eq!(lib.hot_cues(a).unwrap(), [None; NUM_HOT_CUES]);
    }

    #[test]
    fn migrates_a_v1_library_without_losing_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite");
        {
            // Exactly what the first release wrote.
            let c = Connection::open(&path).unwrap();
            c.execute_batch(&format!(
                "BEGIN; {SCHEMA_V1} PRAGMA user_version = 1; COMMIT;
                 INSERT INTO tracks (title, artist, duration_ms, bpm, path, added_at, source)
                 VALUES ('Old Song', 'Someone', 1000, 99.5, '/old.m4a', 1700000001, 'local');
                 INSERT INTO playlists (name, created_at) VALUES ('Crate', 1);
                 INSERT INTO playlist_tracks VALUES (1, 1, 0);"
            ))
            .unwrap();
        }
        for _ in 0..2 {
            // Second pass: opening an already migrated library changes nothing.
            let lib = Library::open(&path).unwrap();
            let t = &lib.search("old", 0, 5).unwrap().0[0];
            assert_eq!((t.bpm, t.analysis), (Some(99.5), None));
            assert_eq!(lib.playlist_tracks(1, 0, 5).unwrap().1, 1);
            lib.set_hot_cue(t.id, 0, Some(1.0)).unwrap();
            let v: i32 = lib
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(v, SCHEMA_VERSION);
        }
    }

    #[test]
    fn v6_track_features_round_trip_and_migrate_from_v5() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "BEGIN; {SCHEMA_V1} {SCHEMA_V2} {SCHEMA_V3} {SCHEMA_V4} {SCHEMA_V5}
                 PRAGMA user_version = 5; COMMIT;
                 INSERT INTO tracks (title, path, added_at, source) VALUES ('T', '/t', 1, 'local');"
            ))
            .unwrap();
        let lib = Library::open(&path).unwrap();
        assert_eq!(lib.track_features(1).unwrap(), None, "nothing computed yet");
        let f = TrackFeatures {
            grid_bpm: Some(124.0),
            grid_offset_s: 0.125,
            meter: Some(Meter {
                beats_per_bar: 3,
                downbeat_offset_s: 1.5,
                confidence: 1.25,
            }),
            energy: Some(EnergyProfile {
                energy: 0.5,
                loudness_db: -9.5,
                centroid: 0.25,
                onset_rate: 4.0,
                bands: [0.5, 0.375, 0.125],
            }),
        };
        lib.store_features(1, &f).unwrap();
        assert_eq!(lib.track_features(1).unwrap(), Some(f));
        let none = TrackFeatures {
            grid_bpm: None,
            grid_offset_s: 0.0,
            meter: None,
            energy: None,
        };
        lib.store_features(1, &none).unwrap();
        assert_eq!(lib.all_track_features().unwrap().get(&1), Some(&none));
        assert!(matches!(
            lib.store_features(99, &f),
            Err(LibraryError::NotFound)
        ));
        let bad = TrackFeatures {
            grid_offset_s: f64::NAN,
            ..f
        };
        assert!(matches!(
            lib.store_features(1, &bad),
            Err(LibraryError::Invalid(_))
        ));
        // Rows of another algorithm version are ignored; deleting the track drops them.
        lib.store_features(1, &f).unwrap();
        lib.conn
            .execute("UPDATE track_features SET version = 0", [])
            .unwrap();
        assert_eq!(lib.track_features(1).unwrap(), None);
        assert!(lib.all_track_features().unwrap().is_empty());
        lib.store_features(1, &f).unwrap();
        lib.delete_track(1).unwrap();
        let n: i64 = lib
            .conn
            .query_row("SELECT COUNT(*) FROM track_features", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn v2_analysis_results_migrate_as_done() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "BEGIN; {SCHEMA_V1} {SCHEMA_V2} PRAGMA user_version = 2; COMMIT;
                 INSERT INTO tracks (title, bpm, beat_offset_s, analysis_version, path, added_at, source)
                 VALUES ('Analysed', 120, 0.25, 1, '/a', 1, 'local'), ('New', NULL, 0, 0, '/b', 1, 'local');"
            ))
            .unwrap();
        let lib = Library::open(&path).unwrap();
        let a = lib.get_track(1).unwrap().unwrap();
        assert_eq!(a.analysis_status, AnalysisStatus::Done);
        assert_eq!(a.analysis.map(|a| a.beat_offset_s), Some(0.25));
        let b = lib.next_pending_analysis().unwrap().unwrap();
        assert_eq!(
            (b.title.as_str(), b.analysis_status),
            ("New", AnalysisStatus::Pending)
        );
    }

    #[test]
    fn analysis_status_lifecycle() {
        let lib = Library::open_in_memory().unwrap();
        let status = |id| lib.get_track(id).unwrap().unwrap().analysis_status;
        let next = || lib.next_pending_analysis().unwrap().map(|t| t.id);
        assert_eq!(next(), None);
        let a = lib.add_track(&nt("A", "", "/a")).unwrap();
        let b = lib.add_track(&nt("B", "", "/b")).unwrap();
        assert_eq!((status(a), next()), (AnalysisStatus::Pending, Some(b)));

        // Finding nothing still counts as analysed.
        lib.update_analysis(b, &TrackAnalysis::default()).unwrap();
        assert_eq!((status(b), next()), (AnalysisStatus::Done, Some(a)));
        lib.mark_analysis_failed(a).unwrap();
        assert_eq!((status(a), next()), (AnalysisStatus::Failed, None));
        assert_eq!(lib.get_track(a).unwrap().unwrap().analysis, None);

        // Importing again retries a failure and keeps a result.
        lib.add_track(&nt("A", "", "/a")).unwrap();
        lib.add_track(&nt("B", "", "/b")).unwrap();
        assert_eq!(
            (status(a), status(b)),
            (AnalysisStatus::Pending, AnalysisStatus::Done)
        );
        // Results of an older algorithm are pending again.
        lib.conn
            .execute("UPDATE tracks SET analysis_version = -1 WHERE id = ?1", [b])
            .unwrap();
        assert_eq!((status(b), next()), (AnalysisStatus::Pending, Some(b)));
        assert!(matches!(
            lib.mark_analysis_failed(999),
            Err(LibraryError::NotFound)
        ));
    }

    #[test]
    fn failed_migration_rolls_back_and_newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite");
        let c = Connection::open(&path).unwrap();
        // `hot_cues` already exists, so v2 fails after it has added the columns.
        c.execute_batch(&format!(
            "{SCHEMA_V1} PRAGMA user_version = 1; CREATE TABLE hot_cues (x);"
        ))
        .unwrap();
        assert!(matches!(Library::open(&path), Err(LibraryError::Sql(_))));
        let version: i32 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 1);
        c.execute_batch("DROP TABLE hot_cues").unwrap();
        Library::open(&path).unwrap();

        c.pragma_update(None, "user_version", 99).unwrap();
        assert!(matches!(
            Library::open(&path),
            Err(LibraryError::NewerSchema(99))
        ));
    }

    #[test]
    fn fts_query_sanitises() {
        assert_eq!(fts_query("  "), None);
        assert_eq!(fts_query("a-b \"c\""), Some("\"a\"* \"b\"* \"c\"*".into()));
    }

    #[test]
    fn download_status_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lib.db");
        let lib = Library::open(&db).unwrap();
        let mut yt = nt("Strobe", "deadmau5", "/music/tKi9Z-f6qX4.m4a");
        yt.source = TrackSource::YouTube;
        yt.source_id = Some("tKi9Z-f6qX4".into());
        let id = lib.add_pending_download(&yt).unwrap();
        let track = |id| lib.get_track(id).unwrap().unwrap();
        assert_eq!(track(id).download_status, DownloadStatus::Downloading);
        // Not listed, searchable or analysed until the file is in.
        assert_eq!(lib.count_tracks().unwrap(), 0);
        assert!(lib.list_tracks(0, 10).unwrap().is_empty());
        assert_eq!(lib.search("strobe", 0, 10).unwrap().1, 0);
        assert_eq!(lib.next_pending_analysis().unwrap(), None);
        // Hot cues can be set while streaming.
        lib.set_hot_cue(id, 0, Some(12.5)).unwrap();

        // Failure keeps the row (and cues) for a retry under the same id.
        lib.fail_download(id).unwrap();
        assert_eq!(track(id).download_status, DownloadStatus::Failed);
        assert_eq!(lib.add_pending_download(&yt).unwrap(), id);
        assert_eq!(track(id).download_status, DownloadStatus::Downloading);

        // An interrupted download (app quit) is failed on the next start.
        drop(lib);
        let lib = Library::open(&db).unwrap();
        let track = |id| lib.get_track(id).unwrap().unwrap();
        assert_eq!(track(id).download_status, DownloadStatus::Failed);

        // Completion: the real path and metadata, then analysis.
        yt.path = PathBuf::from("/music/tKi9Z-f6qX4.final.m4a");
        yt.duration_ms = 634_000;
        lib.complete_download(id, &yt).unwrap();
        let t = track(id);
        assert_eq!(t.download_status, DownloadStatus::Complete);
        assert_eq!(t.path, yt.path);
        assert_eq!(t.duration_ms, 634_000);
        assert_eq!(t.analysis_status, AnalysisStatus::Pending);
        assert_eq!(lib.next_pending_analysis().unwrap().map(|t| t.id), Some(id));
        assert_eq!(lib.search("strobe", 0, 10).unwrap().1, 1);
        assert_eq!(lib.hot_cues(id).unwrap()[0], Some(12.5));
        // Completed rows are never marked failed afterwards.
        lib.fail_download(id).unwrap();
        assert_eq!(track(id).download_status, DownloadStatus::Complete);
        assert!(matches!(
            lib.complete_download(999, &yt),
            Err(LibraryError::NotFound)
        ));
    }

    #[test]
    fn v3_library_migrates_to_complete_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lib.db");
        {
            let c = Connection::open(&db).unwrap();
            c.execute_batch(&format!(
                "BEGIN; {SCHEMA_V1} {SCHEMA_V2} {SCHEMA_V3} PRAGMA user_version = 3;
                 INSERT INTO tracks (title, artist, duration_ms, path, added_at, source)
                 VALUES ('Old', 'A', 1000, '/old.m4a', 1, 'local'); COMMIT;"
            ))
            .unwrap();
        }
        let lib = Library::open(&db).unwrap();
        let (tracks, n) = lib.search("", 0, 10).unwrap();
        assert_eq!(n, 1);
        assert_eq!(tracks[0].download_status, DownloadStatus::Complete);
    }

    #[test]
    fn v4_library_migrates_to_unknown_start_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lib.db");
        {
            // Exactly what v4 (instant play) wrote: one analysed track, one pending.
            let c = Connection::open(&db).unwrap();
            c.execute_batch(&format!(
                "BEGIN; {SCHEMA_V1} {SCHEMA_V2} {SCHEMA_V3} {SCHEMA_V4} PRAGMA user_version = 4;
                 INSERT INTO tracks (title, bpm, beat_offset_s, analysis_version, analysis_status,
                     path, added_at, source)
                 VALUES ('Old', 128, 0.25, 1, 'done', '/old.m4a', 1, 'local'),
                        ('New', NULL, 0, 0, 'pending', '/new.m4a', 2, 'local');
                 INSERT INTO hot_cues VALUES (1, 0, 9.5);
                 COMMIT;"
            ))
            .unwrap();
        }
        let lib = Library::open(&db).unwrap();
        let v: i32 = lib
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let old = lib.get_track(1).unwrap().unwrap();
        // Still analysed (not re-queued), grid intact, start unknown until the next load.
        assert_eq!(old.analysis_status, AnalysisStatus::Done);
        assert_eq!(
            old.analysis,
            Some(TrackAnalysis {
                bpm: Some(128.0),
                beat_offset_s: 0.25,
                key: None,
                start_offset_s: None,
            })
        );
        assert_eq!(lib.hot_cues(1).unwrap()[0], Some(9.5));
        assert_eq!(lib.next_pending_analysis().unwrap().map(|t| t.id), Some(2));
    }

    #[test]
    fn start_offset_backfill_only_fills_a_missing_value_for_the_same_grid() {
        let lib = Library::open_in_memory().unwrap();
        let id = lib.add_track(&nt("A", "", "/a")).unwrap();
        let start = |lib: &Library| {
            lib.get_track(id)
                .unwrap()
                .unwrap()
                .analysis
                .and_then(|a| a.start_offset_s)
        };
        let legacy = TrackAnalysis {
            bpm: Some(120.0),
            beat_offset_s: 0.1,
            key: None,
            start_offset_s: None,
        };
        let computed = TrackAnalysis {
            start_offset_s: Some(2.1),
            ..legacy
        };
        // Not analysed yet: nothing to fill (the load path stores a full analysis instead).
        assert!(!lib.fill_start_offset(id, &computed).unwrap());
        lib.update_analysis(id, &legacy).unwrap();
        assert_eq!(start(&lib), None);
        assert!(lib.fill_start_offset(id, &computed).unwrap());
        assert_eq!(start(&lib), Some(2.1));
        // Never overwrites a known start.
        let other = TrackAnalysis {
            start_offset_s: Some(5.0),
            ..legacy
        };
        assert!(!lib.fill_start_offset(id, &other).unwrap());
        assert_eq!(start(&lib), Some(2.1));
        // A grid edit clears the start; a start computed from the old grid is then refused.
        let edited = TrackAnalysis {
            beat_offset_s: 0.3,
            ..legacy
        };
        lib.update_analysis(id, &edited).unwrap();
        assert_eq!(start(&lib), None);
        assert!(!lib.fill_start_offset(id, &computed).unwrap());
        assert_eq!(start(&lib), None);
        for bad in [None, Some(-1.0), Some(f64::NAN)] {
            let a = TrackAnalysis {
                start_offset_s: bad,
                ..edited
            };
            assert!(matches!(
                lib.fill_start_offset(id, &a),
                Err(LibraryError::Invalid(_))
            ));
        }
        assert!(matches!(
            lib.update_analysis(
                id,
                &TrackAnalysis {
                    start_offset_s: Some(f64::INFINITY),
                    ..edited
                }
            ),
            Err(LibraryError::Invalid(_))
        ));
    }
}
