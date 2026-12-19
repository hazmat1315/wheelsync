//! Wheelsync library: tracks, playlists ("crates") and search in SQLite, plus YouTube
//! search/download through `yt-dlp` (behind the [`youtube::YouTubeBackend`] trait so tests
//! and alternative sources can substitute it).

pub mod db;
pub mod import;
pub mod settings;
pub mod tools;
pub mod youtube;

pub use db::{AnalysisStatus, Library, LibraryError, NewTrack, Playlist, Track};
pub use import::{
    FetchError, derive_artist_title, fetch_youtube_track, fetch_youtube_track_cancellable,
};
pub use settings::Settings;
pub use youtube::{
    DownloadEvent, Downloaded, YouTubeBackend, YtDlp, YtError, YtMetadata, YtSearchResult,
};
