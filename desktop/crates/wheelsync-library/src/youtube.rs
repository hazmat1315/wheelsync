//! YouTube search + audio download via the `yt-dlp` CLI (spawned as a subprocess; yt-dlp
//! and ffmpeg are located by [`crate::tools`]). Everything goes through [`YouTubeBackend`] so tests use a
//! fake and other sources can be added later.
//!
//! Audio is extracted to **M4A (AAC)**: symphonia, our pure-Rust decoder, has no Opus
//! decoder, so YouTube's Opus/WebM streams are converted by ffmpeg when no native M4A
//! stream is available.
//!
//! **Instant play** ([`YouTubeBackend::resolve_stream`]) asks yt-dlp for the direct URL of
//! an audio format the engine can decode while it downloads — see [`STREAM_FORMAT`]. It is
//! the same `bestaudio[ext=m4a]` the download prefers, so the stream and the downloaded
//! file are normally the same bytes and the deck can switch between them sample-accurately.
//!
//! Downloads pass `--concurrent-fragments` ([`CONCURRENT_FRAGMENTS`]) so DASH/HLS formats
//! fetch several fragments at once, and can be cancelled ([`CancelToken`]): the yt-dlp
//! process is killed and its partial files removed.

use crate::tools::{self, NotFound, Resolution, Tool};
use serde_json::Value;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;

/// Fragments yt-dlp downloads in parallel (`--concurrent-fragments`). Only formats split into
/// fragments (DASH/HLS) benefit; single-file formats ignore it.
pub const CONCURRENT_FRAGMENTS: u32 = 8;

/// yt-dlp format selector for instant play. Only codecs the engine (symphonia, pure Rust)
/// decodes while streaming qualify: AAC in MP4/M4A first (YouTube itag 140, also what the
/// download keeps), then any AAC audio-only format, then MP3, and as a last resort a
/// progressive MP4 with AAC audio (it carries video bytes too, but plays). Opus/WebM —
/// YouTube's "bestaudio" for most videos — is *not* decodable here, so it is never picked.
pub const STREAM_FORMAT: &str =
    "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio[acodec=mp3]/best[ext=mp4][acodec^=mp4a]";

/// Format selector for library downloads (kept to M4A/AAC: see the module docs).
pub const DOWNLOAD_FORMAT: &str = "bestaudio[ext=m4a]/bestaudio/best";

#[derive(Debug, Clone, PartialEq)]
pub struct YtSearchResult {
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub uploader: String,
    pub duration_s: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct YtMetadata {
    pub video_id: String,
    pub title: String,
    pub uploader: String,
    /// Music metadata when YouTube provides it (Topic channels / YouTube Music).
    pub artist: Option<String>,
    pub track: Option<String>,
    pub duration_s: Option<f64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadEvent {
    /// Download progress, 0..=100.
    Progress {
        percent: f32,
        downloaded_bytes: Option<u64>,
        total_bytes: Option<u64>,
    },
    /// Download finished; ffmpeg is extracting/converting the audio.
    Converting,
}

/// A direct, playable URL for a video's audio (see [`YouTubeBackend::resolve_stream`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamInfo {
    /// Direct media URL (googlevideo.com for YouTube). Short-lived: resolve right before use.
    pub url: String,
    /// Headers yt-dlp says the request needs (User-Agent and friends).
    pub http_headers: Vec<(String, String)>,
    /// Container extension (`m4a`, `mp4`, `mp3`): the decoder's probe hint.
    pub ext: String,
    /// Audio codec as yt-dlp reports it (`mp4a.40.2`...).
    pub acodec: String,
    pub filesize: Option<u64>,
    pub meta: YtMetadata,
}

/// Cancels a download (or anything else that polls it). Cloning shares the flag; cancelling
/// twice is harmless.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Downloaded {
    pub path: PathBuf,
    pub meta: YtMetadata,
}

#[derive(Debug, Error)]
pub enum YtError {
    /// yt-dlp or ffmpeg is missing; the message lists every place searched.
    #[error("{0}")]
    NotInstalled(NotFound),
    #[error("yt-dlp failed (exit {code:?}): {stderr}")]
    Failed { code: Option<i32>, stderr: String },
    #[error("could not parse yt-dlp output: {0}")]
    Parse(String),
    #[error("not a YouTube URL or video id: {0}")]
    InvalidUrl(String),
    /// YouTube refuses this video here: age-restricted, region-blocked, private, removed or
    /// members-only. The message says which.
    #[error("{0}")]
    Restricted(String),
    /// No format the engine can decode while streaming (download it instead).
    #[error("no streamable audio format: {0}")]
    NoStreamableFormat(String),
    #[error("cancelled")]
    Cancelled,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Source of searchable/downloadable audio.
pub trait YouTubeBackend: Send + Sync {
    fn search(&self, query: &str, limit: usize) -> Result<Vec<YtSearchResult>, YtError>;
    fn metadata(&self, url: &str) -> Result<YtMetadata, YtError>;
    /// Download the audio of `url` into `dest_dir`; blocking, reports progress.
    fn download(
        &self,
        url: &str,
        dest_dir: &Path,
        progress: &mut dyn FnMut(DownloadEvent),
    ) -> Result<Downloaded, YtError>;

    /// [`Self::download`] that stops with [`YtError::Cancelled`] soon after `cancel` fires,
    /// leaving no partial files behind. The default only checks before starting.
    fn download_cancellable(
        &self,
        url: &str,
        dest_dir: &Path,
        progress: &mut dyn FnMut(DownloadEvent),
        cancel: &CancelToken,
    ) -> Result<Downloaded, YtError> {
        if cancel.is_cancelled() {
            return Err(YtError::Cancelled);
        }
        let r = self.download(url, dest_dir, progress);
        if cancel.is_cancelled() {
            return Err(YtError::Cancelled);
        }
        r
    }

    /// Direct URL of a streamable audio format of `url`, for instant play. Backends without
    /// streaming report [`YtError::NoStreamableFormat`].
    fn resolve_stream(&self, url: &str) -> Result<StreamInfo, YtError> {
        Err(YtError::NoStreamableFormat(format!(
            "this source cannot stream {url}"
        )))
    }
}

/// Turn yt-dlp's error output into a [`YtError`], recognising the "you can't watch this
/// here" cases so the user gets a clear reason instead of a stack of yt-dlp text.
pub fn classify_failure(code: Option<i32>, stderr: &str) -> YtError {
    let lower = stderr.to_lowercase();
    let reason = if lower.contains("confirm your age")
        || lower.contains("age-restricted")
        || lower.contains("inappropriate for some users")
    {
        Some("age-restricted on YouTube (needs a signed-in account)")
    } else if lower.contains("available in your country")
        || lower.contains("geo restrict")
        || lower.contains("geo-restrict")
        || lower.contains("blocked it in your country")
    {
        Some("not available in your country")
    } else if lower.contains("private video") {
        Some("this video is private")
    } else if lower.contains("members-only") || lower.contains("join this channel") {
        Some("members-only video")
    } else if lower.contains("video unavailable") || lower.contains("has been removed") {
        Some("video unavailable (removed or blocked)")
    } else if lower.contains("requested format is not available") {
        return YtError::NoStreamableFormat("no AAC/MP3 audio for this video (Opus only)".into());
    } else {
        None
    };
    match reason {
        Some(r) => YtError::Restricted(format!("{r}: {}", last_error_line(stderr))),
        None => YtError::Failed {
            code,
            stderr: stderr.trim().to_owned(),
        },
    }
}

fn last_error_line(stderr: &str) -> &str {
    stderr
        .lines()
        .rev()
        .find(|l| l.contains("ERROR"))
        .unwrap_or_else(|| stderr.trim())
        .trim()
}

/// Whether yt-dlp's chosen format can be decoded while streaming.
pub fn is_streamable(ext: &str, acodec: &str) -> bool {
    let a = acodec.to_ascii_lowercase();
    if a.starts_with("mp4a") || a == "aac" || a == "mp3" {
        return true;
    }
    // yt-dlp leaves acodec unset or "none" for some audio-only m4a/mp3 entries.
    (a.is_empty() || a == "none") && matches!(ext, "m4a" | "mp3")
}

/// Parse `--dump-json` output of a single-format selection into a [`StreamInfo`].
/// Falls back to the first of `requested_formats` when the top level has no URL.
pub fn parse_stream_json(json: &str) -> Result<StreamInfo, YtError> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| YtError::Parse(e.to_string()))?;
    let meta = meta_from_json(&v).ok_or_else(|| YtError::Parse("missing id".into()))?;
    let fmt = if str_field(&v, "url").is_some() {
        &v
    } else {
        v.get("requested_formats")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter()
                    .find(|f| str_field(f, "acodec").is_some_and(|c| c != "none"))
            })
            .ok_or_else(|| YtError::Parse("yt-dlp gave no stream URL".into()))?
    };
    let url = str_field(fmt, "url").ok_or_else(|| YtError::Parse("no url".into()))?;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(YtError::NoStreamableFormat(format!(
            "not a plain HTTP stream ({})",
            str_field(fmt, "protocol").unwrap_or_default()
        )));
    }
    let ext = str_field(fmt, "ext").unwrap_or_default();
    let acodec = str_field(fmt, "acodec").unwrap_or_default();
    if !is_streamable(&ext, &acodec) {
        return Err(YtError::NoStreamableFormat(format!("{ext}/{acodec}")));
    }
    let http_headers = fmt
        .get("http_headers")
        .and_then(Value::as_object)
        .map(|h| {
            h.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let filesize = ["filesize", "filesize_approx"]
        .iter()
        .find_map(|k| fmt.get(*k).and_then(Value::as_f64))
        .map(|f| f as u64);
    Ok(StreamInfo {
        url,
        http_headers,
        ext,
        acodec,
        filesize,
        meta,
    })
}

/// Extract an 11-character video id from a URL (watch, youtu.be, shorts, embed, music)
/// or accept a bare id.
pub fn parse_video_id(input: &str) -> Option<String> {
    let s = input.trim();
    let valid = |id: &str| {
        id.len() == 11
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if valid(s) {
        return Some(s.to_owned());
    }
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host
        .trim_start_matches("www.")
        .trim_start_matches("m.")
        .trim_start_matches("music.");
    let candidate = match host {
        "youtu.be" => path.split(['?', '&', '#', '/']).next(),
        "youtube.com" | "youtube-nocookie.com" => {
            if let Some(q) = path
                .strip_prefix("watch?")
                .or_else(|| path.split_once("watch?").map(|x| x.1))
            {
                q.split('&').find_map(|kv| kv.strip_prefix("v="))
            } else {
                ["shorts/", "embed/", "live/", "v/"]
                    .iter()
                    .find_map(|p| path.strip_prefix(p))
                    .and_then(|p| p.split(['?', '&', '#', '/']).next())
            }
        }
        _ => None,
    }?;
    let id = candidate.split(['#', '&']).next()?;
    valid(id).then(|| id.to_owned())
}

pub fn watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Parse one line of `--flat-playlist --dump-json` output.
pub fn parse_search_line(line: &str) -> Option<YtSearchResult> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let id = str_field(&v, "id")?;
    Some(YtSearchResult {
        url: watch_url(&id),
        title: str_field(&v, "title").unwrap_or_else(|| id.clone()),
        uploader: str_field(&v, "channel")
            .or_else(|| str_field(&v, "uploader"))
            .unwrap_or_default(),
        duration_s: v
            .get("duration")
            .and_then(Value::as_f64)
            .map(|d| d.round() as u32),
        video_id: id,
    })
}

fn meta_from_json(v: &Value) -> Option<YtMetadata> {
    let id = str_field(v, "id")?;
    Some(YtMetadata {
        title: str_field(v, "title").unwrap_or_else(|| id.clone()),
        uploader: str_field(v, "channel")
            .or_else(|| str_field(v, "uploader"))
            .unwrap_or_default(),
        artist: str_field(v, "artist").or_else(|| str_field(v, "creator")),
        track: str_field(v, "track"),
        duration_s: v.get("duration").and_then(Value::as_f64),
        url: str_field(v, "webpage_url").unwrap_or_else(|| watch_url(&id)),
        video_id: id,
    })
}

const PROGRESS_TAG: &str = "WSPROG ";
const DONE_TAG: &str = "WSDONE ";

/// Parse our `--progress-template` line:
/// `WSPROG <status> <downloaded_bytes> <total_bytes> <total_bytes_estimate>` (values may be `NA`).
pub fn parse_progress_line(line: &str) -> Option<DownloadEvent> {
    let rest = line.trim().strip_prefix(PROGRESS_TAG)?;
    let mut it = rest.split_whitespace();
    let status = it.next()?;
    let num = |s: Option<&str>| s.and_then(|s| s.parse::<f64>().ok()).map(|f| f as u64);
    let downloaded = num(it.next());
    let total = num(it.next()).or(num(it.next()));
    if status == "finished" {
        return Some(DownloadEvent::Converting);
    }
    let percent = match (downloaded, total) {
        (Some(d), Some(t)) if t > 0 => (d as f64 / t as f64 * 100.0).min(100.0) as f32,
        _ => 0.0,
    };
    Some(DownloadEvent::Progress {
        percent,
        downloaded_bytes: downloaded,
        total_bytes: total,
    })
}

/// Parse our `--print after_move:` line: `WSDONE {json with filepath + metadata}`.
pub fn parse_done_line(line: &str) -> Option<Downloaded> {
    let json = line.trim().strip_prefix(DONE_TAG)?;
    let v: Value = serde_json::from_str(json).ok()?;
    let path = PathBuf::from(str_field(&v, "filepath")?);
    Some(Downloaded {
        path,
        meta: meta_from_json(&v)?,
    })
}

/// Real backend: shells out to `yt-dlp`.
#[derive(Debug, Clone)]
pub struct YtDlp {
    pub binary: PathBuf,
    /// Passed as `--ffmpeg-location`, so yt-dlp doesn't have to find ffmpeg on its own PATH.
    pub ffmpeg_location: Option<PathBuf>,
    /// Where discovery looked for yt-dlp, for the error when it cannot be started.
    pub yt_dlp_searched: Vec<PathBuf>,
    /// Set when ffmpeg was not found: downloads fail up front with this instead of after
    /// the download, when yt-dlp wants to convert the audio.
    pub ffmpeg_missing: Option<NotFound>,
    /// PATH for the yt-dlp process (its own helpers, such as a JavaScript runtime, are
    /// looked up there).
    pub child_path: Option<OsString>,
    /// `--concurrent-fragments` for downloads.
    pub concurrent_fragments: u32,
}

impl Default for YtDlp {
    fn default() -> Self {
        YtDlp {
            binary: PathBuf::from("yt-dlp"),
            ffmpeg_location: None,
            yt_dlp_searched: vec![],
            ffmpeg_missing: None,
            child_path: None,
            concurrent_fragments: CONCURRENT_FRAGMENTS,
        }
    }
}

impl YtDlp {
    /// Backend using what [`tools::resolve_all`] found. A missing yt-dlp keeps the bare name
    /// (so it still works if it appears on PATH later) and reports `searched` on failure.
    pub fn from_resolutions(resolutions: &[Resolution]) -> YtDlp {
        let get = |t: Tool| resolutions.iter().find(|r| r.tool == t);
        let mut y = YtDlp::default();
        if let Some(r) = get(Tool::YtDlp) {
            match r.path() {
                Some(p) => y.binary = p.to_path_buf(),
                None => y.yt_dlp_searched = r.searched.clone(),
            }
        }
        if let Some(r) = get(Tool::Ffmpeg) {
            // The directory, so yt-dlp also finds the ffprobe installed next to ffmpeg.
            y.ffmpeg_location = r.path().and_then(Path::parent).map(Path::to_path_buf);
            y.ffmpeg_missing = r.not_found();
        }
        // The child's PATH: ours plus the directories the programs were found in.
        let mut dirs: Vec<PathBuf> = resolutions
            .iter()
            .filter_map(|r| r.path().and_then(Path::parent).map(Path::to_path_buf))
            .collect();
        dirs.extend(tools::split_path(std::env::var_os("PATH")));
        let mut seen = std::collections::HashSet::new();
        dirs.retain(|d| seen.insert(d.clone()));
        y.child_path = std::env::join_paths(dirs).ok();
        y
    }

    fn program(&self) -> Command {
        #[allow(unused_mut)]
        let mut c = Command::new(&self.binary);
        if let Some(p) = &self.child_path {
            c.env("PATH", p);
        }
        // The app has no console on Windows, so each yt-dlp would open a window of its own.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    }

    fn command(&self) -> Command {
        let mut c = self.program();
        // --ignore-config: user yt-dlp configs must not change our output format.
        c.args(["--ignore-config", "--no-warnings", "--no-color"]);
        if let Some(f) = &self.ffmpeg_location {
            c.arg("--ffmpeg-location").arg(f);
        }
        c.stdin(Stdio::null());
        c
    }

    fn spawn_err(&self, e: std::io::Error) -> YtError {
        if e.kind() == std::io::ErrorKind::NotFound {
            let searched = if self.yt_dlp_searched.is_empty() {
                vec![self.binary.clone()]
            } else {
                self.yt_dlp_searched.clone()
            };
            YtError::NotInstalled(NotFound {
                tool: Tool::YtDlp,
                searched,
            })
        } else {
            YtError::Io(e)
        }
    }

    fn run_capture(&self, mut cmd: Command) -> Result<String, YtError> {
        let out = cmd.output().map_err(|e| self.spawn_err(e))?;
        if !out.status.success() {
            return Err(classify_failure(
                out.status.code(),
                &String::from_utf8_lossy(&out.stderr),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `yt-dlp --version`, to check availability.
    pub fn version(&self) -> Result<String, YtError> {
        let mut c = self.program();
        c.arg("--version").stdin(Stdio::null());
        Ok(self.run_capture(c)?.trim().to_owned())
    }

    /// Arguments of a download (after the common ones from [`Self::command`]).
    pub fn download_args(&self, url: &str, dest_dir: &Path) -> Vec<OsString> {
        let mut a: Vec<OsString> = [
            "--no-playlist",
            "--newline",
            "--progress",
            "--concurrent-fragments",
            &self.concurrent_fragments.max(1).to_string(),
            "-f",
            DOWNLOAD_FORMAT,
            "--extract-audio",
            "--audio-format",
            "m4a",
            "--audio-quality",
            "0",
            "--progress-template",
            &format!(
                "download:{PROGRESS_TAG}%(progress.status)s %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"
            ),
            "--print",
            &format!("after_move:{DONE_TAG}%(.{{id,title,uploader,channel,artist,creator,track,duration,webpage_url,filepath}})j"),
            "-o",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        a.push(dest_dir.join("%(id)s.%(ext)s").into_os_string());
        a.push("--".into());
        a.push(url.into());
        a
    }

    /// Arguments of [`YouTubeBackend::resolve_stream`].
    pub fn resolve_args(url: &str) -> Vec<OsString> {
        [
            "--dump-json",
            "--no-playlist",
            "-f",
            STREAM_FORMAT,
            "--",
            url,
        ]
        .iter()
        .map(OsString::from)
        .collect()
    }

    fn checked_url(url: &str) -> Result<String, YtError> {
        parse_video_id(url)
            .map(|id| watch_url(&id))
            .ok_or_else(|| YtError::InvalidUrl(url.to_owned()))
    }
}

impl YouTubeBackend for YtDlp {
    fn search(&self, query: &str, limit: usize) -> Result<Vec<YtSearchResult>, YtError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(vec![]);
        }
        let mut c = self.command();
        c.args(["--flat-playlist", "--dump-json", "--"])
            .arg(format!("ytsearch{}:{query}", limit.clamp(1, 50)));
        let out = self.run_capture(c)?;
        Ok(out.lines().filter_map(parse_search_line).collect())
    }

    fn metadata(&self, url: &str) -> Result<YtMetadata, YtError> {
        let url = Self::checked_url(url)?;
        let mut c = self.command();
        c.args(["--dump-json", "--skip-download", "--no-playlist", "--"])
            .arg(&url);
        let out = self.run_capture(c)?;
        let v: Value =
            serde_json::from_str(out.trim()).map_err(|e| YtError::Parse(e.to_string()))?;
        meta_from_json(&v).ok_or_else(|| YtError::Parse("missing id".into()))
    }

    fn download(
        &self,
        url: &str,
        dest_dir: &Path,
        progress: &mut dyn FnMut(DownloadEvent),
    ) -> Result<Downloaded, YtError> {
        self.download_cancellable(url, dest_dir, progress, &CancelToken::new())
    }

    fn download_cancellable(
        &self,
        url: &str,
        dest_dir: &Path,
        progress: &mut dyn FnMut(DownloadEvent),
        cancel: &CancelToken,
    ) -> Result<Downloaded, YtError> {
        let url = Self::checked_url(url)?;
        if let Some(nf) = &self.ffmpeg_missing {
            return Err(YtError::NotInstalled(nf.clone()));
        }
        if cancel.is_cancelled() {
            return Err(YtError::Cancelled);
        }
        std::fs::create_dir_all(dest_dir)?;
        let mut c = self.command();
        c.args(self.download_args(&url, dest_dir))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| self.spawn_err(e))?;
        let mut stderr = child.stderr.take().expect("piped");
        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        // Lines arrive on a channel so the cancel flag is checked even while yt-dlp is quiet.
        let (tx, rx) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().expect("piped");
        let out_thread = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut done = None;
        let mut cancelled = false;
        loop {
            if cancel.is_cancelled() {
                cancelled = true;
                let _ = child.kill();
                break;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(line)) => {
                    if let Some(ev) = parse_progress_line(&line) {
                        progress(ev);
                    } else if let Some(d) = parse_done_line(&line) {
                        done = Some(d);
                    }
                }
                Ok(Err(e)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.into());
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = child.wait()?;
        let _ = out_thread.join();
        let stderr = err_thread.join().unwrap_or_default();
        if cancelled {
            if let Some(id) = parse_video_id(&url) {
                remove_partial_files(dest_dir, &id);
            }
            return Err(YtError::Cancelled);
        }
        if !status.success() {
            return Err(classify_failure(status.code(), &stderr));
        }
        done.ok_or_else(|| YtError::Parse("yt-dlp did not report the output file".into()))
    }

    fn resolve_stream(&self, url: &str) -> Result<StreamInfo, YtError> {
        let url = Self::checked_url(url)?;
        let mut c = self.command();
        c.args(Self::resolve_args(&url));
        let out = self.run_capture(c)?;
        match parse_stream_json(&out) {
            // Older yt-dlp builds sometimes leave the URL out of the JSON: ask for it alone.
            Err(YtError::Parse(why)) if out.trim_start().starts_with('{') => {
                tracing::warn!("stream JSON incomplete ({why}); asking yt-dlp for the URL");
                let mut c = self.command();
                c.args(["-g", "--no-playlist", "-f", STREAM_FORMAT, "--"])
                    .arg(&url);
                let direct = self.run_capture(c)?;
                let first = direct
                    .lines()
                    .map(str::trim)
                    .find(|l| l.starts_with("http"))
                    .ok_or_else(|| YtError::Parse("yt-dlp -g printed no URL".into()))?;
                let v: Value =
                    serde_json::from_str(out.trim()).map_err(|e| YtError::Parse(e.to_string()))?;
                let ext = str_field(&v, "ext").unwrap_or_else(|| "m4a".into());
                let acodec = str_field(&v, "acodec").unwrap_or_default();
                if !is_streamable(&ext, &acodec) {
                    return Err(YtError::NoStreamableFormat(format!("{ext}/{acodec}")));
                }
                Ok(StreamInfo {
                    url: first.to_owned(),
                    meta: meta_from_json(&v).ok_or(YtError::Parse(why))?,
                    ext,
                    acodec,
                    ..Default::default()
                })
            }
            r => r,
        }
    }
}

/// Remove what an interrupted yt-dlp leaves for `video_id` in `dir` (`.part`, `.ytdl`,
/// `.temp` files and unmerged `.fNNN.` format files). Finished files are kept.
pub fn remove_partial_files(dir: &Path, video_id: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(&format!("{video_id}.")) else {
            continue;
        };
        let partial = rest.ends_with(".part")
            || rest.ends_with(".ytdl")
            || rest.contains(".temp")
            || rest.contains(".part-Frag")
            || (rest.starts_with('f')
                && rest[1..]
                    .split('.')
                    .next()
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())));
        if partial {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_parsing() {
        let id = "dQw4w9WgXcQ";
        for u in [
            "dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?feature=share&v=dQw4w9WgXcQ&t=10",
            "http://m.youtube.com/watch?v=dQw4w9WgXcQ#t=5",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=RD",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/embed/dQw4w9WgXcQ",
        ] {
            assert_eq!(parse_video_id(u).as_deref(), Some(id), "{u}");
        }
        for bad in [
            "",
            "https://vimeo.com/123",
            "https://youtube.com/watch?v=short",
            "--exec rm",
            "ftp://youtu.be/dQw4w9WgXcQ",
        ] {
            assert_eq!(parse_video_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn search_line_parsing() {
        let line = r#"{"_type":"url","ie_key":"Youtube","id":"tKi9Z-f6qX4","url":"https://www.youtube.com/watch?v=tKi9Z-f6qX4","title":"deadmau5 - Strobe","duration":634.0,"channel":"deadmau5","uploader":null}"#;
        let r = parse_search_line(line).unwrap();
        assert_eq!(r.video_id, "tKi9Z-f6qX4");
        assert_eq!(r.title, "deadmau5 - Strobe");
        assert_eq!(r.uploader, "deadmau5");
        assert_eq!(r.duration_s, Some(634));
        assert_eq!(r.url, "https://www.youtube.com/watch?v=tKi9Z-f6qX4");
        assert!(parse_search_line("not json").is_none());
        assert!(parse_search_line(r#"{"title":"no id"}"#).is_none());
    }

    #[test]
    fn progress_line_parsing() {
        assert_eq!(
            parse_progress_line("WSPROG downloading 512 2048 NA"),
            Some(DownloadEvent::Progress {
                percent: 25.0,
                downloaded_bytes: Some(512),
                total_bytes: Some(2048)
            })
        );
        // Falls back to the estimate when the exact size is unknown.
        assert_eq!(
            parse_progress_line("WSPROG downloading 100 NA 400.5"),
            Some(DownloadEvent::Progress {
                percent: 25.0,
                downloaded_bytes: Some(100),
                total_bytes: Some(400)
            })
        );
        assert_eq!(
            parse_progress_line("WSPROG downloading NA NA NA"),
            Some(DownloadEvent::Progress {
                percent: 0.0,
                downloaded_bytes: None,
                total_bytes: None
            })
        );
        assert_eq!(
            parse_progress_line("WSPROG finished 2048 2048 NA"),
            Some(DownloadEvent::Converting)
        );
        assert_eq!(parse_progress_line("[download] 50%"), None);
    }

    #[test]
    fn done_line_parsing() {
        let line = r#"WSDONE {"id": "tKi9Z-f6qX4", "title": "Strobe (Radio Edit)", "uploader": "deadmau5", "channel": "deadmau5", "artist": "deadmau5", "track": "Strobe", "duration": 213, "webpage_url": "https://www.youtube.com/watch?v=tKi9Z-f6qX4", "filepath": "/tmp/lib/tKi9Z-f6qX4.m4a"}"#;
        let d = parse_done_line(line).unwrap();
        assert_eq!(d.path, PathBuf::from("/tmp/lib/tKi9Z-f6qX4.m4a"));
        assert_eq!(d.meta.track.as_deref(), Some("Strobe"));
        assert_eq!(d.meta.artist.as_deref(), Some("deadmau5"));
        assert_eq!(d.meta.duration_s, Some(213.0));
        assert!(
            parse_done_line(r#"WSDONE {"id":"x"}"#).is_none(),
            "filepath required"
        );
    }

    #[test]
    fn missing_binary_is_reported_clearly() {
        let y = YtDlp {
            binary: PathBuf::from("/nonexistent/yt-dlp-wheelsync"),
            ..Default::default()
        };
        assert!(matches!(y.version(), Err(YtError::NotInstalled(_))));
        assert!(matches!(y.search("x", 1), Err(YtError::NotInstalled(_))));
        assert!(matches!(
            y.download("not a url", Path::new("/tmp"), &mut |_| {}),
            Err(YtError::InvalidUrl(_))
        ));
    }

    #[test]
    fn discovery_results_configure_the_backend() {
        use crate::tools::Source;
        let found = |tool, p: &str| Resolution {
            tool,
            found: Some((PathBuf::from(p), Source::KnownLocation)),
            searched: vec![PathBuf::from(p)],
        };
        let missing = |tool, searched: &[&str]| Resolution {
            tool,
            found: None,
            searched: searched.iter().map(PathBuf::from).collect(),
        };

        let y = YtDlp::from_resolutions(&[
            found(Tool::YtDlp, "/opt/homebrew/bin/yt-dlp"),
            found(Tool::Ffmpeg, "/usr/local/bin/ffmpeg"),
        ]);
        assert_eq!(y.binary, PathBuf::from("/opt/homebrew/bin/yt-dlp"));
        assert_eq!(y.ffmpeg_location, Some(PathBuf::from("/usr/local/bin")));
        assert!(y.ffmpeg_missing.is_none());
        let child: Vec<PathBuf> = std::env::split_paths(y.child_path.as_ref().unwrap()).collect();
        assert_eq!(
            child[..2],
            [
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin")
            ]
        );

        // Neither found: both errors carry the searched paths.
        let mut y = YtDlp::from_resolutions(&[
            missing(
                Tool::YtDlp,
                &["/nonexistent/a/yt-dlp", "/nonexistent/b/yt-dlp"],
            ),
            missing(Tool::Ffmpeg, &["/nonexistent/a/ffmpeg"]),
        ]);
        // Missing yt-dlp keeps the bare name, which a test machine may well have on PATH.
        assert_eq!(y.binary, PathBuf::from("yt-dlp"));
        y.binary = PathBuf::from("/nonexistent/yt-dlp-wheelsync");
        match y.search("x", 1) {
            Err(YtError::NotInstalled(nf)) => {
                assert_eq!(nf.tool, Tool::YtDlp);
                assert_eq!(nf.searched.len(), 2);
            }
            other => panic!("unexpected {other:?}"),
        }
        match y.download("dQw4w9WgXcQ", Path::new("/nonexistent"), &mut |_| {}) {
            Err(e @ YtError::NotInstalled(_)) => {
                let msg = e.to_string();
                assert!(msg.starts_with("ffmpeg not found"), "{msg}");
                assert!(msg.contains("/nonexistent/a/ffmpeg"), "{msg}");
                assert!(msg.contains(tools::TROUBLESHOOTING_URL), "{msg}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Exercises the real yt-dlp process plumbing with a stand-in script that prints the
    /// same lines yt-dlp would (no network needed).
    #[cfg(unix)]
    #[test]
    fn download_plumbing_with_scripted_binary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let out_file = dir.path().join("dQw4w9WgXcQ.m4a");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho 'WSPROG downloading 10 100 NA'\necho 'WSPROG downloading 100 100 NA'\necho 'WSPROG finished 100 100 NA'\necho 'WSDONE {{\"id\":\"dQw4w9WgXcQ\",\"title\":\"A - B\",\"uploader\":\"U\",\"filepath\":\"{}\"}}'\n",
                out_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let y = YtDlp {
            binary: script,
            ..Default::default()
        };
        let mut events = vec![];
        let d = y
            .download("https://youtu.be/dQw4w9WgXcQ", dir.path(), &mut |e| {
                events.push(e)
            })
            .unwrap();
        assert_eq!(d.path, out_file);
        assert_eq!(d.meta.title, "A - B");
        assert_eq!(events.len(), 3);
        assert_eq!(events[2], DownloadEvent::Converting);

        // Failure exit code surfaces stderr.
        let bad = dir.path().join("bad-yt-dlp");
        std::fs::write(
            &bad,
            "#!/bin/sh\necho 'ERROR: [youtube] x: HTTP Error 500' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let y = YtDlp {
            binary: bad.clone(),
            ..Default::default()
        };
        match y.download("dQw4w9WgXcQ", dir.path(), &mut |_| {}) {
            Err(YtError::Failed {
                code: Some(1),
                stderr,
            }) => assert!(stderr.contains("HTTP Error 500")),
            other => panic!("unexpected {other:?}"),
        }
        // A video YouTube won't serve here gets a clear reason.
        std::fs::write(
            &bad,
            "#!/bin/sh\necho 'ERROR: [youtube] x: Video unavailable' >&2\nexit 1\n",
        )
        .unwrap();
        match y.download("dQw4w9WgXcQ", dir.path(), &mut |_| {}) {
            Err(YtError::Restricted(m)) => assert!(m.contains("unavailable"), "{m}"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn download_args_include_fragment_concurrency() {
        let y = YtDlp::default();
        let args: Vec<String> = y
            .download_args(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                Path::new("/lib"),
            )
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let i = args
            .iter()
            .position(|a| a == "--concurrent-fragments")
            .expect("flag present");
        assert_eq!(args[i + 1], CONCURRENT_FRAGMENTS.to_string());
        assert_eq!(CONCURRENT_FRAGMENTS, 8);
        let f = args.iter().position(|a| a == "-f").unwrap();
        assert_eq!(args[f + 1], DOWNLOAD_FORMAT);
        // The URL comes last, after "--", so it can never be read as an option.
        assert_eq!(args[args.len() - 2], "--");
        let y = YtDlp {
            concurrent_fragments: 3,
            ..Default::default()
        };
        let args = y.download_args("x", Path::new("/lib"));
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--concurrent-fragments" && w[1] == "3")
        );
    }

    /// The flag really reaches the yt-dlp process.
    #[cfg(unix)]
    #[test]
    fn scripted_binary_receives_the_fragment_flag() {
        let dir = tempfile::tempdir().unwrap();
        let argfile = dir.path().join("args");
        let out = dir.path().join("dQw4w9WgXcQ.m4a");
        let bin = script(
            dir.path(),
            "yt",
            &format!(
                "for a in \"$@\"; do echo \"$a\" >> '{}'; done\necho 'WSDONE {{\"id\":\"dQw4w9WgXcQ\",\"filepath\":\"{}\"}}'\n",
                argfile.display(),
                out.display()
            ),
        );
        let y = YtDlp {
            binary: bin,
            ..Default::default()
        };
        y.download("dQw4w9WgXcQ", dir.path(), &mut |_| {}).unwrap();
        let args = std::fs::read_to_string(&argfile).unwrap();
        let lines: Vec<&str> = args.lines().collect();
        let i = lines
            .iter()
            .position(|l| *l == "--concurrent-fragments")
            .unwrap();
        assert_eq!(lines[i + 1], "8");
    }

    const STREAM_JSON: &str = r#"{"id":"tKi9Z-f6qX4","title":"deadmau5 - Strobe","channel":"deadmau5","duration":634.0,"webpage_url":"https://www.youtube.com/watch?v=tKi9Z-f6qX4","format_id":"140","ext":"m4a","acodec":"mp4a.40.2","vcodec":"none","protocol":"https","filesize":10264573,"url":"https://rr1---sn-abc.googlevideo.com/videoplayback?itag=140&x=1","http_headers":{"User-Agent":"Mozilla/5.0","Accept":"*/*"}}"#;

    #[test]
    fn stream_json_parsing() {
        let s = parse_stream_json(STREAM_JSON).unwrap();
        assert!(s.url.starts_with("https://rr1---sn-abc.googlevideo.com/"));
        assert_eq!((s.ext.as_str(), s.acodec.as_str()), ("m4a", "mp4a.40.2"));
        assert_eq!(s.filesize, Some(10_264_573));
        assert_eq!(s.meta.video_id, "tKi9Z-f6qX4");
        assert_eq!(s.meta.duration_s, Some(634.0));
        assert!(
            s.http_headers
                .contains(&("User-Agent".into(), "Mozilla/5.0".into()))
        );

        // URL only under requested_formats (merged selections).
        let nested = r#"{"id":"tKi9Z-f6qX4","title":"t","requested_formats":[{"acodec":"none","url":"https://v"},{"ext":"m4a","acodec":"mp4a.40.2","url":"https://a"}]}"#;
        assert_eq!(parse_stream_json(nested).unwrap().url, "https://a");

        // Opus/WebM can't be decoded while streaming.
        let opus = STREAM_JSON
            .replace("\"ext\":\"m4a\"", "\"ext\":\"webm\"")
            .replace("mp4a.40.2", "opus");
        assert!(matches!(
            parse_stream_json(&opus),
            Err(YtError::NoStreamableFormat(_))
        ));
        // HLS manifests are not plain streams.
        let m3u8 = STREAM_JSON.replace("https://rr1", "m3u8://rr1");
        assert!(matches!(
            parse_stream_json(&m3u8),
            Err(YtError::NoStreamableFormat(_))
        ));
        assert!(matches!(parse_stream_json("nope"), Err(YtError::Parse(_))));
        assert!(is_streamable("mp3", ""));
        assert!(!is_streamable("webm", "vorbis"));
    }

    #[test]
    fn failures_are_classified() {
        let r = |e: &str| match classify_failure(Some(1), e) {
            YtError::Restricted(m) => m,
            other => panic!("{other:?}"),
        };
        assert!(r("ERROR: [youtube] x: Sign in to confirm your age. This video may be inappropriate for some users.").starts_with("age-restricted"));
        assert!(
            r("ERROR: [youtube] x: The uploader has not made this video available in your country")
                .starts_with("not available in your country")
        );
        assert!(
            r("ERROR: [youtube] x: Private video. Sign in if you've been granted access")
                .starts_with("this video is private")
        );
        assert!(
            r("ERROR: [youtube] x: Join this channel to get access to members-only content")
                .starts_with("members-only")
        );
        assert!(matches!(
            classify_failure(
                Some(1),
                "ERROR: [youtube] x: Requested format is not available"
            ),
            YtError::NoStreamableFormat(_)
        ));
        assert!(matches!(
            classify_failure(Some(2), "ERROR: network down"),
            YtError::Failed { code: Some(2), .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_stream_with_scripted_binary() {
        let dir = tempfile::tempdir().unwrap();
        let argfile = dir.path().join("args");
        let bin = script(
            dir.path(),
            "yt",
            &format!(
                "echo \"$@\" > '{}'\ncat <<'JSON'\n{STREAM_JSON}\nJSON\n",
                argfile.display()
            ),
        );
        let y = YtDlp {
            binary: bin,
            ..Default::default()
        };
        let s = y.resolve_stream("https://youtu.be/tKi9Z-f6qX4").unwrap();
        assert_eq!(s.ext, "m4a");
        let args = std::fs::read_to_string(&argfile).unwrap();
        assert!(args.contains(STREAM_FORMAT), "{args}");
        assert!(args.contains("--dump-json"), "{args}");

        // Age-restricted: a clear error, no panic, no stream.
        let bin = script(
            dir.path(),
            "yt-age",
            "echo 'ERROR: [youtube] x: Sign in to confirm your age' >&2\nexit 1\n",
        );
        let y = YtDlp {
            binary: bin,
            ..Default::default()
        };
        assert!(matches!(
            y.resolve_stream("tKi9Z-f6qX4"),
            Err(YtError::Restricted(_))
        ));
        assert!(matches!(
            y.resolve_stream("not a video"),
            Err(YtError::InvalidUrl(_))
        ));
    }

    /// Cancelling kills yt-dlp promptly, removes its partial files, and is idempotent.
    #[cfg(unix)]
    #[test]
    fn cancel_kills_the_download_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("dQw4w9WgXcQ.m4a.part");
        let keep = dir.path().join("otherVideo1.m4a.part");
        let done = dir.path().join("dQw4w9WgXcQ.m4a");
        std::fs::write(&keep, b"x").unwrap();
        std::fs::write(&done, b"finished earlier").unwrap();
        let bin = script(
            dir.path(),
            "yt",
            &format!(
                "echo partial > '{}'\necho 'WSPROG downloading 10 100 NA'\nexec sleep 30\n",
                part.display()
            ),
        );
        let y = YtDlp {
            binary: bin,
            ..Default::default()
        };
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        let t = std::time::Instant::now();
        let mut events = 0;
        let r = y.download_cancellable(
            "dQw4w9WgXcQ",
            dir.path(),
            &mut |_| {
                events += 1;
                c2.cancel();
                c2.cancel();
            },
            &cancel,
        );
        assert!(matches!(r, Err(YtError::Cancelled)), "{r:?}");
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "killed, not waited for"
        );
        assert_eq!(events, 1);
        assert!(!part.exists(), "partial file removed");
        assert!(keep.exists(), "other videos untouched");
        assert!(done.exists(), "finished files untouched");
        // Cancelled before starting: nothing runs.
        assert!(matches!(
            y.download_cancellable("dQw4w9WgXcQ", dir.path(), &mut |_| {}, &cancel),
            Err(YtError::Cancelled)
        ));
    }

    /// Cancelling kills a yt-dlp that is stuck printing nothing, and removes its partial file.
    #[cfg(unix)]
    #[test]
    fn cancelling_kills_the_download() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("slow-yt-dlp");
        let part = dir.path().join("dQw4w9WgXcQ.m4a.part");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ntouch '{}'\necho 'WSPROG downloading 10 100 NA'\nexec sleep 30\n",
                part.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let y = YtDlp {
            binary: script,
            ..Default::default()
        };
        let cancel = CancelToken::new();
        let flag = cancel.clone();
        let started = Instant::now();
        let mut events = 0;
        let r = y.download_cancellable(
            "dQw4w9WgXcQ",
            dir.path(),
            &mut |_| {
                events += 1;
                flag.cancel();
            },
            &cancel,
        );
        assert!(matches!(r, Err(YtError::Cancelled)), "{r:?}");
        assert_eq!(events, 1);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!part.exists(), "partial file left behind");
        // An already-cancelled flag never starts the program.
        let r = y.download_cancellable("dQw4w9WgXcQ", dir.path(), &mut |_| {}, &cancel);
        assert!(matches!(r, Err(YtError::Cancelled)));
    }

    /// Talks to the real YouTube via the installed yt-dlp + ffmpeg. Opt-in:
    /// `cargo test -p wheelsync-library -- --ignored real_yt_dlp`
    #[test]
    #[ignore = "network + yt-dlp required"]
    fn real_yt_dlp_search_and_download() {
        let y = YtDlp::default();
        let hits = y.search("me at the zoo", 3).unwrap();
        assert!(!hits.is_empty(), "no search results");
        assert!(hits.iter().all(|h| h.video_id.len() == 11));
        let dir = tempfile::tempdir().unwrap();
        let mut events = vec![];
        let d = y
            .download(
                "https://www.youtube.com/watch?v=jNQXAC9IVRw",
                dir.path(),
                &mut |e| events.push(e),
            )
            .unwrap();
        assert!(d.path.exists(), "{:?}", d.path);
        assert_eq!(d.path.extension().and_then(|e| e.to_str()), Some("m4a"));
        assert_eq!(d.meta.video_id, "jNQXAC9IVRw");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DownloadEvent::Progress { .. })),
            "{events:?}"
        );
        let m = y.metadata("jNQXAC9IVRw").unwrap();
        assert!(m.duration_s.unwrap() > 10.0);
        let s = y.resolve_stream("jNQXAC9IVRw").unwrap();
        assert!(s.url.starts_with("https://"), "{}", s.url);
        assert!(is_streamable(&s.ext, &s.acodec), "{} {}", s.ext, s.acodec);
    }
}
