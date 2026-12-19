//! SQLite storage. Schema versioning uses `PRAGMA user_version`.

use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use wheelsync_core::{MusicalKey, TrackSource, TrackSummary};

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("not found")]
    NotFound,
    #[error("invalid input: {0}")]
    Invalid(&'static str),
}

pub type Result<T> = std::result::Result<T, LibraryError>;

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

const SCHEMA_VERSION: i32 = 1;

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

const TRACK_COLS: &str = "t.id, t.title, t.artist, t.duration_ms, t.bpm, t.musical_key, t.path, t.added_at, t.source, t.source_id";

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
    Ok(Track {
        id: r.get(0)?,
        title: r.get(1)?,
        artist: r.get(2)?,
        duration_ms: r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32,
        bpm: r.get::<_, Option<f64>>(4)?.map(|b| b as f32),
        key: key.and_then(|k| MusicalKey::parse_camelot(&k)),
        path: PathBuf::from(path),
        added_at: r.get(7)?,
        source: if source == "youtube" {
            TrackSource::YouTube
        } else {
            TrackSource::Local
        },
        source_id: r.get(9)?,
    })
}

fn now() -> i64 {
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
    conn: Connection,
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

    fn init(conn: Connection) -> Result<Library> {
        conn.pragma_update(None, "foreign_keys", true)?;
        // WAL lets the UI read while the link server writes. In-memory DBs ignore it.
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 {
            conn.execute_batch(&format!(
                "BEGIN; {SCHEMA_V1} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
            ))?;
        }
        Ok(Library { conn })
    }

    /// Insert a track, or update the metadata of the track already stored at that path.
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
                bpm = COALESCE(excluded.bpm, bpm), musical_key = COALESCE(excluded.musical_key, musical_key),
                source = excluded.source, source_id = excluded.source_id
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

    /// Store analysis results (BPM / key).
    pub fn update_analysis(
        &self,
        id: i64,
        bpm: Option<f32>,
        key: Option<MusicalKey>,
    ) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE tracks SET bpm = ?2, musical_key = ?3 WHERE id = ?1",
            params![id, bpm.map(|b| b as f64), key.map(|k| k.camelot())],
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
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))?)
    }

    /// All tracks, newest first.
    pub fn list_tracks(&self, offset: u32, limit: u32) -> Result<Vec<Track>> {
        let mut st = self
            .conn
            .prepare(&format!("SELECT {TRACK_COLS} FROM tracks t ORDER BY t.added_at DESC, t.id DESC LIMIT ?1 OFFSET ?2"))?;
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
            "SELECT COUNT(*) FROM tracks_fts WHERE tracks_fts MATCH ?1",
            [&q],
            |r| r.get(0),
        )?;
        let mut st = self.conn.prepare(&format!(
            "SELECT {TRACK_COLS} FROM tracks_fts f JOIN tracks t ON t.id = f.rowid
             WHERE tracks_fts MATCH ?1 ORDER BY bm25(tracks_fts, 2.0, 1.0), t.id LIMIT ?2 OFFSET ?3"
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

        lib.update_analysis(id, Some(126.5), None).unwrap();
        lib.update_metadata(id, "New", "Person").unwrap();
        let got = lib.get_track(id).unwrap().unwrap();
        assert_eq!(
            (got.title.as_str(), got.artist.as_str(), got.bpm, got.key),
            ("New", "Person", Some(126.5), None)
        );
        assert!(matches!(
            lib.update_analysis(999, None, None),
            Err(LibraryError::NotFound)
        ));

        // Same path upserts instead of duplicating, keeping analysis.
        let id2 = lib.add_track(&nt("Renamed", "Artist", "/x/a.m4a")).unwrap();
        assert_eq!(id, id2);
        assert_eq!(lib.count_tracks().unwrap(), 1);
        assert_eq!(lib.get_track(id).unwrap().unwrap().bpm, Some(126.5));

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
    fn fts_query_sanitises() {
        assert_eq!(fts_query("  "), None);
        assert_eq!(fts_query("a-b \"c\""), Some("\"a\"* \"b\"* \"c\"*".into()));
    }
}
