//! Instant play: tap a YouTube result, hear it in about two seconds, and get the full file
//! in the library in the background.
//!
//! [`start_instant_play`] runs two independent jobs for one video:
//!
//! ```text
//!            ┌─ stream ──── resolve_stream (yt-dlp) → HttpFetcher → start_stream → wait for
//!  tap ──────┤              the buffer target → engine.load_stream + Play           ─┐
//!            └─ download ── DownloadQueue slot → yt-dlp download (M4A) → library row  │
//!                           complete → decode + analyse the file → engine.replace ◀───┘
//! ```
//!
//! * The library row is created up front with `download_status = downloading`, so the
//!   stream has a track id (hot cues set while streaming are saved against it) and the
//!   download has somewhere to land. It is hidden from listings until the file is in.
//! * When the download finishes while the deck still holds the stream, the deck switches
//!   to the file under the playhead ([`EngineHandle::replace`]): same position, a 5 ms
//!   crossfade, and the beat grid/key of the analysed file. The analysis runs on the local
//!   file and is stored, so the background analysis queue does not repeat it.
//! * The jobs fail independently: a failed or cancelled download leaves the stream playing to
//!   its end (the row is marked failed; downloading the video again completes it), and a
//!   stream that cannot start (age-restricted, Opus-only, network) still lets the download
//!   finish — the file is then loaded onto the deck, paused.
//!
//! Real network access is confined to [`HttpFetcher`] and yt-dlp; tests substitute both.

use crate::services::{LoadError, load_library_track, save_hot_cues};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use wheelsync_audio::analysis::Waveform;
use wheelsync_audio::stream::{
    FetchResponse, RangeFetcher, StreamOptions, StreamStatus, start_stream_with_status,
};
use wheelsync_audio::{AnalysisSource, EngineHandle, PreparedTrack, TrackMeta, prepare_track};
use wheelsync_core::{ControlEvent, DeckId, TrackSource, TransportAction};
use wheelsync_library::youtube::parse_video_id;
use wheelsync_library::{
    CancelToken, DownloadEvent, DownloadQueue, DownloadStatus, FetchOptions, Library, StreamInfo,
    YouTubeBackend, YtError, fetch_youtube_track_with, new_track_from, new_track_from_meta,
};

/// Longest wait for the first audio before instant play gives up on the stream.
pub const STREAM_START_TIMEOUT: Duration = Duration::from_secs(30);
/// HTTP: connect timeout, and the longest a read may wait for data before the connection is
/// treated as stalled and re-established (with a Range request) by the stream source.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const HTTP_STALL_TIMEOUT: Duration = Duration::from_secs(8);

// ------------------------------------------------------------------------------- HTTP

/// [`RangeFetcher`] over HTTP(S): `GET` with `Range: bytes=<offset>-`.
pub struct HttpFetcher {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
}

// rustls' `ring` provider is deprecated only for lacking post-quantum key exchange, which a
// public media download does not need; it spares every platform the aws-lc C/NASM build.
#[allow(deprecated)]
fn http_agent() -> ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            let tls = ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .unversioned_rustls_crypto_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .build();
            ureq::Agent::config_builder()
                .tls_config(tls)
                .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
                .timeout_recv_response(Some(HTTP_CONNECT_TIMEOUT))
                .timeout_per_read(Some(HTTP_STALL_TIMEOUT))
                // Statuses are handled below (206 vs 200 vs 416).
                .http_status_as_error(false)
                .build()
                .new_agent()
        })
        .clone()
}

impl HttpFetcher {
    pub fn new(url: impl Into<String>, headers: Vec<(String, String)>) -> HttpFetcher {
        HttpFetcher {
            agent: http_agent(),
            url: url.into(),
            headers,
        }
    }

    pub fn for_stream(info: &StreamInfo) -> HttpFetcher {
        HttpFetcher::new(info.url.clone(), info.http_headers.clone())
    }
}

/// `Content-Range: bytes 100-199/1000` → `(100, Some(1000))`; `*` totals are `None`.
pub fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let start = range.split_once('-')?.0.trim().parse().ok()?;
    Some((start, total.trim().parse().ok()))
}

impl RangeFetcher for HttpFetcher {
    fn open(&self, offset: u64) -> io::Result<FetchResponse> {
        let mut req = self.agent.get(&self.url);
        for (k, v) in &self.headers {
            // Compressed bodies would break byte offsets.
            if !k.eq_ignore_ascii_case("accept-encoding") && !k.eq_ignore_ascii_case("range") {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        let resp = req
            .header("Accept-Encoding", "identity")
            .header("Range", format!("bytes={offset}-"))
            .call()
            .map_err(io::Error::other)?;
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let status = resp.status().as_u16();
        let (start, total_len) = match status {
            206 => {
                let (start, total) = header("content-range")
                    .as_deref()
                    .and_then(parse_content_range)
                    .ok_or_else(|| io::Error::other("206 without a usable Content-Range"))?;
                (start, total)
            }
            200 => (0, header("content-length").and_then(|l| l.parse().ok())),
            416 => {
                // Asked for the end of the file: nothing left.
                let total = header("content-range")
                    .and_then(|v| v.rsplit('/').next().and_then(|t| t.trim().parse().ok()));
                return Ok(FetchResponse {
                    body: Box::new(io::empty()),
                    start: offset,
                    total_len: total.or(Some(offset)),
                });
            }
            s => {
                // 403 usually means the signed URL expired (they last a few hours).
                return Err(io::Error::other(format!("HTTP {s} from the stream server")));
            }
        };
        Ok(FetchResponse {
            body: Box::new(resp.into_body().into_reader()),
            start,
            total_len,
        })
    }
}

// ------------------------------------------------------------------------------- orchestration

/// What [`start_instant_play`] reports, in order (stream and download events interleave).
#[derive(Debug, Clone, PartialEq)]
pub enum InstantEvent {
    /// Asking yt-dlp for the stream URL.
    Resolving,
    /// URL known; filling the buffer. The library row exists from here on.
    Buffering {
        track_id: i64,
        title: String,
    },
    /// The deck is playing the stream.
    Playing {
        track_id: i64,
    },
    /// The video was already in the library: loaded and playing from the file.
    FromLibrary {
        track_id: i64,
    },
    /// The stream could not start (or broke before playing); the download goes on.
    StreamFailed(String),
    /// Waiting for a download slot.
    DownloadQueued,
    Download(DownloadEvent),
    /// The file is in the library and the deck now plays it (from the same position).
    Switched {
        track_id: i64,
    },
    /// The file is in the library (the deck had moved on, or the stream never played; then
    /// the file is loaded onto the deck, paused).
    DownloadDone {
        track_id: i64,
        loaded: bool,
    },
    /// The download failed; the stream keeps playing. Downloading again retries.
    DownloadFailed(String),
    DownloadCancelled,
}

/// Builds the byte source for a resolved stream (HTTP in the app, fakes in tests).
pub type FetcherFactory = Arc<dyn Fn(&StreamInfo) -> Arc<dyn RangeFetcher> + Send + Sync>;

/// Everything instant play needs.
#[derive(Clone)]
pub struct InstantDeps {
    pub engine: EngineHandle,
    pub library: Arc<Mutex<Library>>,
    pub youtube: Arc<dyn YouTubeBackend>,
    pub music_dir: PathBuf,
    pub fetcher: FetcherFactory,
    /// Buffer target, backoff... (`extension` and `expected_duration_s` are filled in).
    pub stream: StreamOptions,
    pub queue: &'static DownloadQueue,
}

impl InstantDeps {
    /// Deps using real HTTP and the global download queue.
    pub fn new(
        engine: EngineHandle,
        library: Arc<Mutex<Library>>,
        youtube: Arc<dyn YouTubeBackend>,
        music_dir: PathBuf,
    ) -> InstantDeps {
        InstantDeps {
            engine,
            library,
            youtube,
            music_dir,
            fetcher: Arc::new(|info| Arc::new(HttpFetcher::for_stream(info))),
            stream: StreamOptions::default(),
            queue: DownloadQueue::global(),
        }
    }
}

#[derive(Default)]
struct Shared {
    /// The deck was given the stream.
    stream_loaded: bool,
    /// The stream will never be loaded (failed or cancelled before playing).
    stream_gone: bool,
    /// The file arrived before the stream was loaded: load it instead.
    early_file: Option<PreparedTrack>,
    track_id: Option<i64>,
}

/// Handle on a running instant play. Stopping either job leaves the other running; both
/// stops are idempotent.
#[derive(Clone)]
pub struct InstantSession {
    deck: DeckId,
    engine: EngineHandle,
    stream: Arc<StreamStatus>,
    download: CancelToken,
    shared: Arc<Mutex<Shared>>,
    switched: Arc<AtomicBool>,
}

impl InstantSession {
    pub fn deck(&self) -> DeckId {
        self.deck
    }

    /// The library row, once created.
    pub fn track_id(&self) -> Option<i64> {
        self.shared.lock().unwrap().track_id
    }

    /// Stream state (buffering, reconnecting...), for display.
    pub fn stream_status(&self) -> &Arc<StreamStatus> {
        &self.stream
    }

    /// Stop streaming: no more network for the stream, and the deck pauses if it is still
    /// playing it. The download continues; when it completes the deck (if still on this
    /// track) switches to the file and can be played on from there.
    pub fn stop_stream(&self) {
        let first = !self.stream.is_cancelled();
        self.stream.cancel();
        let shared = self.shared.lock().unwrap();
        if first
            && shared.stream_loaded
            && !self.switched.load(Ordering::Acquire)
            && shared.track_id.map(|t| t as u64)
                == self.engine.track_meta(self.deck).map(|m| m.track_id)
        {
            self.engine.control(ControlEvent::Transport {
                deck: self.deck,
                action: TransportAction::Pause,
            });
        }
    }

    /// Stop the background download (the stream keeps playing to its end).
    pub fn cancel_download(&self) {
        self.download.cancel();
    }

    /// Both.
    pub fn stop(&self) {
        self.cancel_download();
        self.stop_stream();
    }
}

type Emit = Arc<dyn Fn(InstantEvent) + Send + Sync>;

/// Start instant play of `url` on `deck`. Returns at once; progress arrives through
/// `on_event` (from worker threads).
pub fn start_instant_play(
    deps: InstantDeps,
    deck: DeckId,
    url: String,
    on_event: impl Fn(InstantEvent) + Send + Sync + 'static,
) -> InstantSession {
    let session = InstantSession {
        deck,
        engine: deps.engine.clone(),
        stream: StreamStatus::new(),
        download: CancelToken::new(),
        shared: Arc::new(Mutex::new(Shared::default())),
        switched: Arc::new(AtomicBool::new(false)),
    };
    let s = session.clone();
    let emit: Emit = Arc::new(on_event);
    std::thread::Builder::new()
        .name("wheelsync-instant".into())
        .spawn(move || run(deps, s, url, emit))
        .expect("spawn instant play");
    session
}

fn run(deps: InstantDeps, s: InstantSession, url: String, emit: Emit) {
    emit(InstantEvent::Resolving);
    let info = match deps.youtube.resolve_stream(&url) {
        Ok(i) => i,
        Err(e) => {
            // No stream (age-restricted, Opus-only...): the download may still work.
            emit(InstantEvent::StreamFailed(e.to_string()));
            s.shared.lock().unwrap().stream_gone = true;
            download_only(&deps, &s, &url, &emit);
            return;
        }
    };

    // Already in the library: play the file.
    let existing = deps
        .library
        .lock()
        .unwrap()
        .find_by_source_id(TrackSource::YouTube, &info.meta.video_id)
        .ok()
        .flatten()
        .filter(|t| t.download_status == DownloadStatus::Complete && t.path.exists());
    if let Some(t) = existing {
        match load_library_track(&deps.engine, &deps.library, s.deck, t.id as u64) {
            Ok(_) => {
                play(&deps.engine, s.deck);
                s.shared.lock().unwrap().track_id = Some(t.id);
                emit(InstantEvent::FromLibrary { track_id: t.id });
            }
            Err(e) => emit(InstantEvent::StreamFailed(e.to_string())),
        }
        return;
    }

    let placeholder = new_track_from_meta(
        &info.meta,
        deps.music_dir.join(format!("{}.m4a", info.meta.video_id)),
    );
    let track_id = match deps
        .library
        .lock()
        .unwrap()
        .add_pending_download(&placeholder)
    {
        Ok(id) => id,
        Err(e) => {
            emit(InstantEvent::StreamFailed(format!("library: {e}")));
            return;
        }
    };
    s.shared.lock().unwrap().track_id = Some(track_id);
    emit(InstantEvent::Buffering {
        track_id,
        title: placeholder.title.clone(),
    });

    // The download runs alongside the stream.
    {
        let (deps, s, url, emit) = (deps.clone(), s.clone(), url.clone(), emit.clone());
        std::thread::Builder::new()
            .name("wheelsync-instant-dl".into())
            .spawn(move || download_and_switch(&deps, &s, &url, track_id, &emit))
            .expect("spawn download");
    }

    let opts = StreamOptions {
        extension: Some(info.ext.clone()).filter(|e| !e.is_empty()),
        expected_duration_s: info.meta.duration_s,
        ..deps.stream.clone()
    };
    let started = start_stream_with_status((deps.fetcher)(&info), &opts, s.stream.clone())
        .and_then(|h| {
            h.wait_buffered(opts.buffer_target_s, STREAM_START_TIMEOUT)
                .map(|()| h)
        });
    let handle = match started {
        Ok(h) => h,
        Err(e) => {
            s.stream.cancel();
            let file = {
                let mut sh = s.shared.lock().unwrap();
                sh.stream_gone = true;
                sh.early_file.take()
            };
            match file {
                // The file won the race: play it.
                Some(p) => load_file_and_play(&deps, &s, p, &emit),
                None => emit(InstantEvent::StreamFailed(e.to_string())),
            }
            return;
        }
    };

    let mut sh = s.shared.lock().unwrap();
    if let Some(p) = sh.early_file.take() {
        drop(sh);
        handle.cancel();
        load_file_and_play(&deps, &s, p, &emit);
        return;
    }
    let meta = TrackMeta {
        track_id: track_id as u64,
        title: placeholder.title.clone(),
        artist: placeholder.artist.clone(),
        duration_s: info
            .meta
            .duration_s
            .unwrap_or(handle.buffer.frames_hint() as f64 / handle.buffer.sample_rate() as f64),
        sample_rate: handle.buffer.sample_rate(),
        bpm: None,
        beat_offset_s: 0.0,
        key: None,
        // A stream is never analysed: it starts at 0. The downloaded file's start applies
        // to JumpToStart once it replaces the stream.
        start_offset_s: 0.0,
        detail: Waveform {
            samples_per_bin: 256,
            bins: vec![],
        },
        overview: Waveform {
            samples_per_bin: 256,
            bins: vec![],
        },
    };
    // A retried video keeps the cues set on an earlier attempt.
    let cues = deps
        .library
        .lock()
        .unwrap()
        .hot_cues(track_id)
        .unwrap_or_default();
    if deps
        .engine
        .load_stream(s.deck, meta, handle.buffer.clone(), cues)
    {
        play(&deps.engine, s.deck);
        sh.stream_loaded = true;
        drop(sh);
        emit(InstantEvent::Playing { track_id });
    } else {
        sh.stream_gone = true;
        drop(sh);
        handle.cancel();
        emit(InstantEvent::StreamFailed(LoadError::Engine.to_string()));
    }
    // The deck holds the buffer now; when it lets go, the decoder thread stops by itself.
}

fn play(engine: &EngineHandle, deck: DeckId) {
    engine.control(ControlEvent::Transport {
        deck,
        action: TransportAction::Play,
    });
}

fn load_file_and_play(deps: &InstantDeps, s: &InstantSession, p: PreparedTrack, emit: &Emit) {
    let id = p.meta.track_id as i64;
    if deps.engine.load(s.deck, p) {
        play(&deps.engine, s.deck);
        s.switched.store(true, Ordering::Release);
        emit(InstantEvent::Switched { track_id: id });
    }
}

/// Stream unavailable: plain download, then load the file (paused).
fn download_only(deps: &InstantDeps, s: &InstantSession, url: &str, emit: &Emit) {
    let e2 = emit.clone();
    let r = fetch_youtube_track_with(
        deps.youtube.as_ref(),
        &deps.library,
        url,
        &deps.music_dir,
        &mut |ev| e2(InstantEvent::Download(ev)),
        FetchOptions {
            queue: deps.queue,
            cancel: s.download.clone(),
            on_queued: &mut || emit(InstantEvent::DownloadQueued),
        },
    );
    match r {
        Ok(t) => {
            s.shared.lock().unwrap().track_id = Some(t.id);
            let loaded = load_library_track(&deps.engine, &deps.library, s.deck, t.id as u64)
                .map_err(|e| tracing::warn!("could not load downloaded track: {e}"))
                .is_ok();
            emit(InstantEvent::DownloadDone {
                track_id: t.id,
                loaded,
            });
        }
        Err(wheelsync_library::FetchError::YouTube(YtError::Cancelled)) => {
            emit(InstantEvent::DownloadCancelled)
        }
        Err(e) => emit(InstantEvent::DownloadFailed(e.to_string())),
    }
}

fn download_and_switch(
    deps: &InstantDeps,
    s: &InstantSession,
    url: &str,
    track_id: i64,
    emit: &Emit,
) {
    let result = (|| {
        let _slot = deps
            .queue
            .acquire(&s.download, &mut || emit(InstantEvent::DownloadQueued))?;
        deps.youtube.download_cancellable(
            url,
            &deps.music_dir,
            &mut |ev| emit(InstantEvent::Download(ev)),
            &s.download,
        )
    })();
    let d = match result {
        Ok(d) => d,
        Err(e) => {
            if let Err(le) = deps.library.lock().unwrap().fail_download(track_id) {
                tracing::warn!("could not mark download failed: {le}");
            }
            emit(match e {
                YtError::Cancelled => InstantEvent::DownloadCancelled,
                e => InstantEvent::DownloadFailed(e.to_string()),
            });
            return;
        }
    };
    let new = new_track_from(&d);
    if let Err(e) = deps
        .library
        .lock()
        .unwrap()
        .complete_download(track_id, &new)
    {
        emit(InstantEvent::DownloadFailed(format!("library: {e}")));
        return;
    }
    // Decode and analyse the local file (the stream is never analysed).
    let prepared = match prepare_track(
        &d.path,
        track_id as u64,
        &new.title,
        &new.artist,
        AnalysisSource::Detect {
            bpm: None,
            key: None,
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            // The file is in the library; the analysis queue will report it.
            tracing::warn!("could not decode the downloaded file: {e}");
            emit(InstantEvent::DownloadDone {
                track_id,
                loaded: false,
            });
            return;
        }
    };
    save_hot_cues(&deps.engine, &deps.library);
    {
        let lib = deps.library.lock().unwrap();
        if let Err(e) = lib.update_analysis(track_id, &prepared.meta.analysis()) {
            tracing::warn!("could not store analysis: {e}");
        }
    }

    let mut sh = s.shared.lock().unwrap();
    if sh.stream_loaded {
        drop(sh);
        if deps.engine.replace(s.deck, prepared) {
            s.switched.store(true, Ordering::Release);
            emit(InstantEvent::Switched { track_id });
        } else {
            emit(InstantEvent::DownloadDone {
                track_id,
                loaded: false,
            });
        }
    } else if sh.stream_gone {
        drop(sh);
        // Stream never played: put the file on the deck, paused.
        let mut p = prepared;
        if let Ok(c) = deps.library.lock().unwrap().hot_cues(track_id) {
            p.hot_cues = c;
        }
        let loaded = deps.engine.load(s.deck, p);
        emit(InstantEvent::DownloadDone { track_id, loaded });
    } else {
        // Still buffering: the stream job loads the file instead.
        sh.early_file = Some(prepared);
    }
}

/// Video id of a URL (for the UI to match rows).
pub fn video_id(url: &str) -> Option<String> {
    parse_video_id(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            parse_content_range("bytes 100-199/1000"),
            Some((100, Some(1000)))
        );
        assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    /// A tiny HTTP/1.1 server on loopback (no outside network), honouring `Range` when
    /// `ranges` is set.
    fn serve(data: Vec<u8>, ranges: bool, conns: usize) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in l.incoming().take(conns) {
                let mut s = stream.unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut range = None;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        range = v.trim().trim_end_matches('-').parse::<usize>().ok();
                    }
                }
                let (status, from) = match range {
                    Some(o) if ranges => ("206 Partial Content", o),
                    _ => ("200 OK", 0),
                };
                let body = &data[from.min(data.len())..];
                let mut head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                if from > 0 || (ranges && range.is_some()) {
                    head += &format!(
                        "Content-Range: bytes {from}-{}/{}\r\n",
                        data.len().saturating_sub(1),
                        data.len()
                    );
                }
                head += "\r\n";
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            }
        });
        format!("http://{addr}/audio.wav")
    }

    #[test]
    fn http_fetcher_uses_ranges() {
        let data: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        let f = HttpFetcher::new(serve(data.clone(), true, 2), vec![]);
        let mut r = f.open(0).unwrap();
        assert_eq!((r.start, r.total_len), (0, Some(10_000)));
        let mut all = vec![];
        io::Read::read_to_end(&mut r.body, &mut all).unwrap();
        assert_eq!(all, data);
        let mut r = f.open(4000).unwrap();
        assert_eq!((r.start, r.total_len), (4000, Some(10_000)));
        let mut rest = vec![];
        io::Read::read_to_end(&mut r.body, &mut rest).unwrap();
        assert_eq!(rest, data[4000..]);
    }

    #[test]
    fn http_fetcher_without_range_support_reports_start_zero() {
        let data = vec![7u8; 500];
        let f = HttpFetcher::new(serve(data, false, 1), vec![]);
        let r = f.open(100).unwrap();
        assert_eq!((r.start, r.total_len), (0, Some(500)));
    }

    #[test]
    fn http_stream_decodes_over_loopback() {
        use wheelsync_audio::stream::testing::ramp_wav;
        let (wav, src) = ramp_wav(8000, 8000);
        let url = serve(wav, true, 8);
        let status = StreamStatus::new();
        let h = start_stream_with_status(
            Arc::new(HttpFetcher::new(url, vec![])),
            &StreamOptions {
                extension: Some("wav".into()),
                ..Default::default()
            },
            status,
        )
        .unwrap();
        h.wait_buffered(0.9, Duration::from_secs(10)).unwrap();
        let (l, _) = h.buffer.read_frame(500.0).unwrap();
        assert!((l - src.samples[1000]).abs() < 1e-3);
    }

    // ------------------------------------------------------------ orchestration (fakes)

    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;
    use wheelsync_audio::Engine;
    use wheelsync_audio::stream::testing::{FakeFetcher, ramp_wav};
    use wheelsync_library::{Downloaded, YtMetadata, YtSearchResult};

    const SR: u32 = 8000;
    const SECONDS: usize = 30;
    const VIDEO: &str = "dQw4w9WgXcQ";

    /// Streams and "downloads" the same ramp WAV. The download blocks until the test
    /// releases it with an outcome, and honours cancellation.
    struct FakeYt {
        wav: Vec<u8>,
        release: Mutex<Option<Result<(), String>>>,
        resolve_error: Option<String>,
        downloads: AtomicUsize,
    }

    impl FakeYt {
        fn new() -> Arc<FakeYt> {
            Arc::new(FakeYt {
                wav: ramp_wav(SR, SR as usize * SECONDS).0,
                release: Mutex::new(None),
                resolve_error: None,
                downloads: AtomicUsize::new(0),
            })
        }
        fn release(&self, r: Result<(), String>) {
            *self.release.lock().unwrap() = Some(r);
        }
        fn meta() -> YtMetadata {
            YtMetadata {
                video_id: VIDEO.into(),
                title: "Artist - Song".into(),
                uploader: "Artist".into(),
                duration_s: Some(SECONDS as f64),
                url: format!("https://www.youtube.com/watch?v={VIDEO}"),
                ..Default::default()
            }
        }
    }

    impl YouTubeBackend for FakeYt {
        fn search(&self, _: &str, _: usize) -> Result<Vec<YtSearchResult>, YtError> {
            Ok(vec![])
        }
        fn metadata(&self, _: &str) -> Result<YtMetadata, YtError> {
            Ok(Self::meta())
        }
        fn download(
            &self,
            url: &str,
            dir: &std::path::Path,
            p: &mut dyn FnMut(DownloadEvent),
        ) -> Result<Downloaded, YtError> {
            self.download_cancellable(url, dir, p, &CancelToken::new())
        }
        fn download_cancellable(
            &self,
            _url: &str,
            dir: &std::path::Path,
            progress: &mut dyn FnMut(DownloadEvent),
            cancel: &CancelToken,
        ) -> Result<Downloaded, YtError> {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            progress(DownloadEvent::Progress {
                percent: 10.0,
                downloaded_bytes: None,
                total_bytes: None,
            });
            loop {
                if cancel.is_cancelled() {
                    return Err(YtError::Cancelled);
                }
                if let Some(r) = self.release.lock().unwrap().take() {
                    r.map_err(|stderr| YtError::Failed {
                        code: Some(1),
                        stderr,
                    })?;
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let path = dir.join(format!("{VIDEO}.wav"));
            std::fs::write(&path, &self.wav)?;
            Ok(Downloaded {
                path,
                meta: Self::meta(),
            })
        }
        fn resolve_stream(&self, _: &str) -> Result<StreamInfo, YtError> {
            if let Some(e) = &self.resolve_error {
                return Err(YtError::Restricted(e.clone()));
            }
            Ok(StreamInfo {
                url: "fake://stream".into(),
                ext: "wav".into(),
                acodec: "pcm".into(),
                meta: Self::meta(),
                ..Default::default()
            })
        }
    }

    struct Rig {
        engine: Engine,
        handle: EngineHandle,
        library: Arc<Mutex<Library>>,
        events: Arc<Mutex<Vec<InstantEvent>>>,
        _dir: tempfile::TempDir,
        deps: InstantDeps,
    }

    fn rig(yt: Arc<FakeYt>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let (engine, handle) = Engine::new(SR);
        let library = Arc::new(Mutex::new(Library::open_in_memory().unwrap()));
        let wav = yt.wav.clone();
        let deps = InstantDeps {
            engine: handle.clone(),
            library: library.clone(),
            youtube: yt,
            music_dir: dir.path().to_path_buf(),
            fetcher: Arc::new(move |_| Arc::new(FakeFetcher::new(wav.clone()))),
            stream: StreamOptions {
                buffer_target_s: 0.5,
                backoff_scale: 0.0,
                ..Default::default()
            },
            queue: Box::leak(Box::new(DownloadQueue::new(3))),
        };
        Rig {
            engine,
            handle,
            library,
            events: Arc::default(),
            _dir: dir,
            deps,
        }
    }

    impl Rig {
        fn start(&self) -> InstantSession {
            let ev = self.events.clone();
            start_instant_play(self.deps.clone(), DeckId::A, VIDEO.into(), move |e| {
                ev.lock().unwrap().push(e)
            })
        }
        /// Render (the "audio thread") until an event matches.
        fn until(&mut self, what: &str, f: impl Fn(&InstantEvent) -> bool) {
            let t = Instant::now();
            let mut buf = vec![0.0; 128];
            while !self.events.lock().unwrap().iter().any(&f) {
                assert!(
                    t.elapsed() < Duration::from_secs(15),
                    "no {what}: {:?}",
                    self.events.lock().unwrap()
                );
                self.engine.render(&mut buf);
                std::thread::sleep(Duration::from_millis(1));
            }
            self.engine.render(&mut buf);
        }
        fn render(&mut self, frames: usize) -> Vec<f32> {
            let mut buf = vec![0.0; frames * 2];
            self.engine.render(&mut buf);
            buf
        }
        fn deck(&self) -> wheelsync_core::DeckState {
            self.engine.snapshot().decks[0]
        }
        fn track(&self, id: i64) -> wheelsync_library::Track {
            self.library.lock().unwrap().get_track(id).unwrap().unwrap()
        }
        fn count(&self, f: impl Fn(&InstantEvent) -> bool) -> usize {
            self.events.lock().unwrap().iter().filter(|e| f(e)).count()
        }
    }

    fn playing_id(r: &Rig) -> i64 {
        r.events
            .lock()
            .unwrap()
            .iter()
            .find_map(|e| match e {
                InstantEvent::Playing { track_id } => Some(*track_id),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn streams_then_switches_to_the_downloaded_file() {
        let yt = FakeYt::new();
        let mut r = rig(yt.clone());
        let _s = r.start();
        r.until("Playing", |e| matches!(e, InstantEvent::Playing { .. }));
        let id = playing_id(&r);
        let d = r.deck();
        assert!(d.playing);
        assert_eq!(d.track_id, Some(id as u64));
        assert!((d.duration_s - SECONDS as f64).abs() < 1e-6);
        let t = r.track(id);
        assert_eq!(t.download_status, DownloadStatus::Downloading);
        assert_eq!(r.library.lock().unwrap().count_tracks().unwrap(), 0);

        r.render(SR as usize); // a second of streaming
        let before = r.deck().position_s;
        yt.release(Ok(()));
        r.until("Switched", |e| matches!(e, InstantEvent::Switched { .. }));
        let after = r.deck().position_s;
        assert!(
            after >= before && after - before < 0.5,
            "{before} → {after}"
        );
        assert!(r.deck().playing, "playback was not interrupted");
        let meta = r.handle.track_meta(DeckId::A).unwrap();
        assert!(!meta.detail.bins.is_empty(), "waveform of the local file");
        let t = r.track(id);
        assert_eq!(t.download_status, DownloadStatus::Complete);
        assert!(t.path.exists());
        assert_eq!(t.analysis_status, wheelsync_library::AnalysisStatus::Done);
        assert!(
            r.library
                .lock()
                .unwrap()
                .next_pending_analysis()
                .unwrap()
                .is_none()
        );
        assert_eq!(r.library.lock().unwrap().count_tracks().unwrap(), 1);
        // Playback continues from the file.
        let out = r.render(800);
        assert!(out.iter().any(|x| *x != 0.0));
        assert!(!r.engine.snapshot().stalled[0]);
    }

    #[test]
    fn failed_download_keeps_the_stream_playing() {
        let yt = FakeYt::new();
        let mut r = rig(yt.clone());
        let _s = r.start();
        r.until("Playing", |e| matches!(e, InstantEvent::Playing { .. }));
        let id = playing_id(&r);
        yt.release(Err("ERROR: HTTP Error 403".into()));
        r.until("DownloadFailed", |e| {
            matches!(e, InstantEvent::DownloadFailed(_))
        });
        let p0 = r.deck().position_s;
        let out = r.render(SR as usize / 2);
        assert!(r.deck().playing);
        assert!(r.deck().position_s > p0 + 0.4, "still advancing");
        assert!(out.iter().any(|x| *x != 0.0));
        assert_eq!(r.track(id).download_status, DownloadStatus::Failed);
        assert_eq!(r.count(|e| matches!(e, InstantEvent::Switched { .. })), 0);
    }

    #[test]
    fn cancelling_download_and_stream_is_independent_and_idempotent() {
        let yt = FakeYt::new();
        let mut r = rig(yt.clone());
        let s = r.start();
        r.until("Playing", |e| matches!(e, InstantEvent::Playing { .. }));
        let id = playing_id(&r);
        s.cancel_download();
        s.cancel_download();
        r.until("DownloadCancelled", |e| {
            matches!(e, InstantEvent::DownloadCancelled)
        });
        assert!(r.deck().playing, "stream unaffected");
        let p0 = r.deck().position_s;
        r.render(800);
        assert!(r.deck().position_s > p0);
        assert_eq!(r.track(id).download_status, DownloadStatus::Failed);

        s.stop_stream();
        s.stop_stream();
        s.stop();
        r.render(64);
        assert!(!r.deck().playing, "stopping the stream pauses its deck");
        assert_eq!(
            s.stream_status().state(),
            wheelsync_audio::StreamState::Cancelled
        );
        assert_eq!(r.count(|e| matches!(e, InstantEvent::DownloadCancelled)), 1);
        // Decoded audio stays on the deck and is still playable.
        r.handle.control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        r.render(64);
        assert!(r.deck().playing);
    }

    #[test]
    fn stopped_stream_still_switches_when_the_download_lands() {
        let yt = FakeYt::new();
        let mut r = rig(yt.clone());
        let s = r.start();
        r.until("Playing", |e| matches!(e, InstantEvent::Playing { .. }));
        s.stop_stream();
        yt.release(Ok(()));
        r.until("Switched", |e| matches!(e, InstantEvent::Switched { .. }));
        assert!(!r.deck().playing, "stays paused");
        r.handle.control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        r.render(SR as usize);
        assert!(r.deck().playing && !r.engine.snapshot().stalled[0]);
    }

    #[test]
    fn unstreamable_video_falls_back_to_download_then_loads() {
        let mut yt = FakeYt::new();
        Arc::get_mut(&mut yt).unwrap().resolve_error = Some("age-restricted".into());
        let mut r = rig(yt.clone());
        let _s = r.start();
        r.until("StreamFailed", |e| {
            matches!(e, InstantEvent::StreamFailed(_))
        });
        yt.release(Ok(()));
        r.until("DownloadDone", |e| {
            matches!(e, InstantEvent::DownloadDone { loaded: true, .. })
        });
        let d = r.deck();
        assert!(d.track_id.is_some());
        assert!(!d.playing, "loaded paused");
    }

    #[test]
    fn video_already_in_the_library_plays_from_the_file() {
        let yt = FakeYt::new();
        let mut r = rig(yt.clone());
        let path = r.deps.music_dir.join("in-library.wav");
        std::fs::write(&path, &yt.wav).unwrap();
        let mut t = new_track_from_meta(&FakeYt::meta(), path);
        t.title = "Song".into();
        let id = r.library.lock().unwrap().add_track(&t).unwrap();
        let _s = r.start();
        r.until("FromLibrary", |e| {
            matches!(e, InstantEvent::FromLibrary { .. })
        });
        assert_eq!(r.deck().track_id, Some(id as u64));
        assert!(r.deck().playing);
        assert_eq!(yt.downloads.load(Ordering::SeqCst), 0);
    }

    /// Real YouTube: resolve, stream two seconds over HTTPS, and decode them. Opt-in:
    /// `cargo test -p wheelsync-link -- --ignored real_instant`
    #[test]
    #[ignore = "network + yt-dlp required"]
    fn real_instant_stream() {
        let y = wheelsync_library::YtDlp::default();
        let t = Instant::now();
        let info = y.resolve_stream("jNQXAC9IVRw").unwrap();
        let resolved = t.elapsed();
        let h = start_stream_with_status(
            Arc::new(HttpFetcher::for_stream(&info)),
            &StreamOptions {
                extension: Some(info.ext.clone()),
                expected_duration_s: info.meta.duration_s,
                ..Default::default()
            },
            StreamStatus::new(),
        )
        .unwrap();
        h.wait_buffered(2.0, Duration::from_secs(30)).unwrap();
        eprintln!(
            "resolve {:?}, first 2 s of audio after {:?} total ({} Hz, {})",
            resolved,
            t.elapsed(),
            h.buffer.sample_rate(),
            info.acodec
        );
        let peak = (0..h.buffer.window().1)
            .filter_map(|k| h.buffer.read_frame(k as f64))
            .fold(0.0f32, |m, (l, _)| m.max(l.abs()));
        assert!(peak > 0.01, "decoded silence");

        // The downloaded file decodes to the same frames: the switch is sample-accurate.
        let dir = tempfile::tempdir().unwrap();
        let d = y.download("jNQXAC9IVRw", dir.path(), &mut |_| {}).unwrap();
        let file = wheelsync_audio::decode_file(&d.path).unwrap();
        assert_eq!(file.sample_rate, h.buffer.sample_rate());
        let n = h
            .buffer
            .window()
            .1
            .min(file.frames() as u64)
            .min(44_100 * 2);
        let max_diff = (0..n)
            .map(|k| {
                (h.buffer.read_frame(k as f64).unwrap().0 - file.samples[k as usize * 2]).abs()
            })
            .fold(0.0f32, f32::max);
        eprintln!("stream vs file, first {n} frames: max |diff| = {max_diff}");
        assert!(max_diff < 1e-6, "stream and file differ: {max_diff}");
        h.cancel();
    }
}
