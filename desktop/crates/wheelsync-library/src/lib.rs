//! Wheelsync library: tracks, playlists ("crates"), search and Mix Coach sessions in
//! SQLite, plus YouTube
//! search/download through `yt-dlp` (behind the [`youtube::YouTubeBackend`] trait so tests
//! and alternative sources can substitute it).

pub mod db;
pub mod import;
pub mod lessons;
pub mod queue;
pub mod sessions;
pub mod settings;
pub mod tools;
pub mod youtube;

pub use db::{AnalysisStatus, DownloadStatus, Library, LibraryError, NewTrack, Playlist, Track};
pub use import::{
    FetchError, FetchOptions, derive_artist_title, fetch_youtube_track,
    fetch_youtube_track_cancellable, fetch_youtube_track_with, new_track_from, new_track_from_meta,
};
pub use lessons::{LessonResultRow, NewLessonResult};
pub use queue::{DownloadQueue, DownloadSlot, MAX_CONCURRENT_DOWNLOADS};
pub use sessions::{
    AxisScoreRow, KIND_FREE, KIND_GUIDED, KIND_IMPORTED, ScoredTransition, SessionEvent, SessionFilter,
    SessionRow, SessionStatus, TransitionRow,
};
pub use settings::Settings;
pub use youtube::{
    CONCURRENT_FRAGMENTS, CancelToken, DownloadEvent, Downloaded, StreamInfo, YouTubeBackend,
    YtDlp, YtError, YtMetadata, YtSearchResult,
};
