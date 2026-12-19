//! Turning downloads into library tracks.

use crate::db::{DownloadStatus, Library, LibraryError, NewTrack, Track};
use crate::queue::DownloadQueue;
use crate::youtube::{
    CancelToken, DownloadEvent, Downloaded, YouTubeBackend, YtError, YtMetadata, parse_video_id,
};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;
use wheelsync_core::TrackSource;

#[derive(Debug, Error)]
pub enum FetchError {
    #[error(transparent)]
    YouTube(#[from] YtError),
    #[error(transparent)]
    Library(#[from] LibraryError),
}

const NOISE_SUFFIXES: &[&str] = &[
    "official music video",
    "official video",
    "official audio",
    "official lyric video",
    "lyric video",
    "lyrics",
    "audio",
    "visualizer",
    "visualiser",
    "hd",
    "hq",
    "4k",
];

/// Remove trailing "(Official Video)" / "[HD]" style decorations.
fn strip_noise(title: &str) -> String {
    let mut t = title.trim().to_owned();
    loop {
        let trimmed = t.trim_end();
        let Some(close) = trimmed.chars().last().filter(|c| *c == ')' || *c == ']') else {
            break;
        };
        let open = if close == ')' { '(' } else { '[' };
        let Some(start) = trimmed.rfind(open) else {
            break;
        };
        let inner = trimmed[start + 1..trimmed.len() - 1].trim().to_lowercase();
        if NOISE_SUFFIXES.iter().any(|n| inner == *n) {
            t = trimmed[..start].trim_end().to_owned();
        } else {
            break;
        }
    }
    t
}

/// Best-effort (artist, title) for a YouTube video:
/// 1. YouTube Music's `artist` + `track` fields when present;
/// 2. "Artist - Title" split of the video title;
/// 3. channel name (minus " - Topic") + title.
pub fn derive_artist_title(m: &YtMetadata) -> (String, String) {
    if let (Some(a), Some(t)) = (&m.artist, &m.track) {
        return (a.clone(), strip_noise(t));
    }
    for sep in [" - ", " – ", " — ", " -- "] {
        if let Some((a, t)) = m.title.split_once(sep) {
            let (a, t) = (a.trim(), strip_noise(t));
            if !a.is_empty() && !t.is_empty() {
                return (a.to_owned(), t);
            }
        }
    }
    let uploader = m.uploader.trim_end_matches(" - Topic").trim().to_owned();
    (m.artist.clone().unwrap_or(uploader), strip_noise(&m.title))
}

/// Library row for a finished download.
pub fn new_track_from(d: &Downloaded) -> NewTrack {
    let mut t = new_track_from_meta(&d.meta, d.path.clone());
    t.duration_ms = d.meta.duration_s.map_or(0, |s| (s * 1000.0).round() as u32);
    t
}

/// Library row for a video, before its file exists (instant play).
pub fn new_track_from_meta(meta: &YtMetadata, path: PathBuf) -> NewTrack {
    let (artist, title) = derive_artist_title(meta);
    NewTrack {
        title: if title.is_empty() {
            meta.video_id.clone()
        } else {
            title
        },
        artist,
        duration_ms: meta.duration_s.map_or(0, |s| (s * 1000.0).round() as u32),
        bpm: None,
        key: None,
        path,
        source: TrackSource::YouTube,
        source_id: Some(meta.video_id.clone()),
    }
}

/// How [`fetch_youtube_track_with`] runs.
pub struct FetchOptions<'a> {
    /// Concurrency limit shared with other downloads.
    pub queue: &'a DownloadQueue,
    pub cancel: CancelToken,
    /// Called once if the download has to wait for a free slot.
    pub on_queued: &'a mut dyn FnMut(),
}

/// Download (unless already in the library) and import a YouTube track.
///
/// The library mutex is only held for the quick lookups/inserts, never during the
/// download itself. Runs in the global [`DownloadQueue`] (at most
/// [`crate::MAX_CONCURRENT_DOWNLOADS`] at once).
pub fn fetch_youtube_track(
    backend: &dyn YouTubeBackend,
    library: &Mutex<Library>,
    url: &str,
    dest_dir: &Path,
    progress: &mut dyn FnMut(DownloadEvent),
) -> Result<Track, FetchError> {
    let opts = FetchOptions {
        queue: DownloadQueue::global(),
        cancel: CancelToken::new(),
        on_queued: &mut || {},
    };
    fetch_youtube_track_with(backend, library, url, dest_dir, progress, opts)
}

/// [`fetch_youtube_track`] that gives up with [`YtError::Cancelled`] once `cancel` fires
/// (in the global [`DownloadQueue`]).
pub fn fetch_youtube_track_cancellable(
    backend: &dyn YouTubeBackend,
    library: &Mutex<Library>,
    url: &str,
    dest_dir: &Path,
    progress: &mut dyn FnMut(DownloadEvent),
    cancel: &CancelToken,
) -> Result<Track, FetchError> {
    let opts = FetchOptions {
        queue: DownloadQueue::global(),
        cancel: cancel.clone(),
        on_queued: &mut || {},
    };
    fetch_youtube_track_with(backend, library, url, dest_dir, progress, opts)
}

/// [`fetch_youtube_track`] with an explicit queue and cancel token.
///
/// A row left by an earlier failed or cancelled download (instant play) is completed in
/// place, so it keeps its id and hot cues.
pub fn fetch_youtube_track_with(
    backend: &dyn YouTubeBackend,
    library: &Mutex<Library>,
    url: &str,
    dest_dir: &Path,
    progress: &mut dyn FnMut(DownloadEvent),
    opts: FetchOptions<'_>,
) -> Result<Track, FetchError> {
    let video_id = parse_video_id(url).ok_or_else(|| YtError::InvalidUrl(url.to_owned()))?;
    let existing = library
        .lock()
        .unwrap()
        .find_by_source_id(TrackSource::YouTube, &video_id)?;
    if let Some(t) = &existing
        && t.download_status == DownloadStatus::Complete
        && t.path.exists()
    {
        return Ok(t.clone());
    }
    std::fs::create_dir_all(dest_dir).map_err(YtError::Io)?;
    let _slot = opts.queue.acquire(&opts.cancel, opts.on_queued)?;
    let d = backend.download_cancellable(url, dest_dir, progress, &opts.cancel)?;
    let new = new_track_from(&d);
    let lib = library.lock().unwrap();
    let id = match existing {
        Some(t) => {
            lib.complete_download(t.id, &new)?;
            t.id
        }
        None => lib.add_track(&new)?,
    };
    Ok(lib.get_track(id)?.ok_or(LibraryError::NotFound)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::{YtSearchResult, watch_url};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fake backend: canned search results; "downloads" write a small file.
    struct FakeYt {
        downloads: AtomicUsize,
    }

    impl YouTubeBackend for FakeYt {
        fn search(&self, query: &str, limit: usize) -> Result<Vec<YtSearchResult>, YtError> {
            Ok((0..limit.min(3))
                .map(|i| YtSearchResult {
                    video_id: format!("vid{i:08}"),
                    url: watch_url(&format!("vid{i:08}")),
                    title: format!("{query} #{i}"),
                    uploader: "Fake".into(),
                    duration_s: Some(180),
                })
                .collect())
        }
        fn metadata(&self, url: &str) -> Result<YtMetadata, YtError> {
            let id = parse_video_id(url).ok_or_else(|| YtError::InvalidUrl(url.into()))?;
            Ok(YtMetadata {
                video_id: id.clone(),
                title: "Daft Punk - One More Time (Official Video)".into(),
                uploader: "Daft Punk".into(),
                duration_s: Some(320.4),
                url: watch_url(&id),
                ..Default::default()
            })
        }
        fn download(
            &self,
            url: &str,
            dest_dir: &Path,
            progress: &mut dyn FnMut(DownloadEvent),
        ) -> Result<Downloaded, YtError> {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            let meta = self.metadata(url)?;
            for p in [0.0, 50.0, 100.0] {
                progress(DownloadEvent::Progress {
                    percent: p,
                    downloaded_bytes: None,
                    total_bytes: None,
                });
            }
            progress(DownloadEvent::Converting);
            let path = dest_dir.join(format!("{}.m4a", meta.video_id));
            std::fs::write(&path, b"fake audio")?;
            Ok(Downloaded { path, meta })
        }
    }

    #[test]
    fn fetch_imports_once_and_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Mutex::new(Library::open_in_memory().unwrap());
        let yt = FakeYt {
            downloads: AtomicUsize::new(0),
        };
        let mut events = vec![];
        let t = fetch_youtube_track(
            &yt,
            &lib,
            "https://youtu.be/dQw4w9WgXcQ",
            dir.path(),
            &mut |e| events.push(e),
        )
        .unwrap();
        assert_eq!(t.artist, "Daft Punk");
        assert_eq!(t.title, "One More Time");
        assert_eq!(t.duration_ms, 320_400);
        assert_eq!(t.source, TrackSource::YouTube);
        assert_eq!(t.source_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert!(t.path.exists());
        assert_eq!(events.last(), Some(&DownloadEvent::Converting));
        // Second fetch of the same video: no new download, same track.
        let t2 = fetch_youtube_track(&yt, &lib, "dQw4w9WgXcQ", dir.path(), &mut |_| {}).unwrap();
        assert_eq!(t2.id, t.id);
        assert_eq!(yt.downloads.load(Ordering::SeqCst), 1);
        // If the file vanished, it is downloaded again (and the row updated in place).
        std::fs::remove_file(&t.path).unwrap();
        let t3 = fetch_youtube_track(&yt, &lib, "dQw4w9WgXcQ", dir.path(), &mut |_| {}).unwrap();
        assert_eq!(t3.id, t.id);
        assert_eq!(yt.downloads.load(Ordering::SeqCst), 2);
        assert_eq!(lib.lock().unwrap().search("one more", 0, 10).unwrap().1, 1);
        // Search goes through the trait.
        assert_eq!(yt.search("techno", 10).unwrap().len(), 3);
        // Invalid URL fails before any download.
        assert!(matches!(
            fetch_youtube_track(&yt, &lib, "https://example.com/x", dir.path(), &mut |_| {}),
            Err(FetchError::YouTube(YtError::InvalidUrl(_)))
        ));
    }

    fn meta(title: &str, uploader: &str) -> YtMetadata {
        YtMetadata {
            video_id: "x".into(),
            title: title.into(),
            uploader: uploader.into(),
            ..Default::default()
        }
    }

    #[test]
    fn artist_title_heuristics() {
        assert_eq!(
            derive_artist_title(&meta(
                "Eric Prydz - Opus (Official Audio) [HD]",
                "Eric Prydz"
            )),
            ("Eric Prydz".into(), "Opus".into())
        );
        assert_eq!(
            derive_artist_title(&meta("Opus", "Eric Prydz - Topic")),
            ("Eric Prydz".into(), "Opus".into())
        );
        assert_eq!(
            derive_artist_title(&meta("Strobe (Club Edit)", "deadmau5")),
            ("deadmau5".into(), "Strobe (Club Edit)".into()),
            "non-noise brackets are kept"
        );
        let mut m = meta("whatever - ignored", "chan");
        m.artist = Some("Real Artist".into());
        m.track = Some("Real Track (Lyrics)".into());
        assert_eq!(
            derive_artist_title(&m),
            ("Real Artist".into(), "Real Track".into())
        );
        let _ = PathBuf::new();
    }

    #[test]
    fn retry_completes_a_failed_instant_play_row_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Mutex::new(Library::open_in_memory().unwrap());
        let yt = FakeYt {
            downloads: AtomicUsize::new(0),
        };
        let meta = yt.metadata("dQw4w9WgXcQ").unwrap();
        let pending = new_track_from_meta(&meta, dir.path().join("dQw4w9WgXcQ.m4a"));
        let id = {
            let l = lib.lock().unwrap();
            let id = l.add_pending_download(&pending).unwrap();
            l.fail_download(id).unwrap();
            id
        };
        let t = fetch_youtube_track(&yt, &lib, "dQw4w9WgXcQ", dir.path(), &mut |_| {}).unwrap();
        assert_eq!(t.id, id, "same row, same hot cues");
        assert_eq!(t.download_status, DownloadStatus::Complete);
        assert_eq!(t.title, "One More Time");
        assert_eq!(lib.lock().unwrap().count_tracks().unwrap(), 1);
    }

    #[test]
    fn cancelled_fetch_never_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Mutex::new(Library::open_in_memory().unwrap());
        let yt = FakeYt {
            downloads: AtomicUsize::new(0),
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let q = DownloadQueue::new(3);
        let r = fetch_youtube_track_with(
            &yt,
            &lib,
            "dQw4w9WgXcQ",
            dir.path(),
            &mut |_| {},
            FetchOptions {
                queue: &q,
                cancel,
                on_queued: &mut || {},
            },
        );
        assert!(matches!(r, Err(FetchError::YouTube(YtError::Cancelled))));
        assert_eq!(yt.downloads.load(Ordering::SeqCst), 0);
        assert_eq!(q.active(), 0);
    }
}
