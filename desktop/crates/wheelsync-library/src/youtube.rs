//! YouTube search + audio download via the `yt-dlp` CLI (spawned as a subprocess; yt-dlp
//! and ffmpeg must be on PATH). Everything goes through [`YouTubeBackend`] so tests use a
//! fake and other sources can be added later.
//!
//! Audio is extracted to **M4A (AAC)**: symphonia, our pure-Rust decoder, has no Opus
//! decoder, so YouTube's Opus/WebM streams are converted by ffmpeg when no native M4A
//! stream is available.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use thiserror::Error;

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

#[derive(Debug, Clone, PartialEq)]
pub struct Downloaded {
    pub path: PathBuf,
    pub meta: YtMetadata,
}

#[derive(Debug, Error)]
pub enum YtError {
    #[error("yt-dlp not found ({0}); install yt-dlp and ffmpeg and make sure they are on PATH")]
    NotInstalled(String),
    #[error("yt-dlp failed (exit {code:?}): {stderr}")]
    Failed { code: Option<i32>, stderr: String },
    #[error("could not parse yt-dlp output: {0}")]
    Parse(String),
    #[error("not a YouTube URL or video id: {0}")]
    InvalidUrl(String),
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
    pub ffmpeg_location: Option<PathBuf>,
}

impl Default for YtDlp {
    fn default() -> Self {
        YtDlp {
            binary: PathBuf::from("yt-dlp"),
            ffmpeg_location: None,
        }
    }
}

impl YtDlp {
    fn program(&self) -> Command {
        #[allow(unused_mut)]
        let mut c = Command::new(&self.binary);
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
            YtError::NotInstalled(self.binary.display().to_string())
        } else {
            YtError::Io(e)
        }
    }

    fn run_capture(&self, mut cmd: Command) -> Result<String, YtError> {
        let out = cmd.output().map_err(|e| self.spawn_err(e))?;
        if !out.status.success() {
            return Err(YtError::Failed {
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `yt-dlp --version`, to check availability.
    pub fn version(&self) -> Result<String, YtError> {
        let mut c = self.program();
        c.arg("--version").stdin(Stdio::null());
        Ok(self.run_capture(c)?.trim().to_owned())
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
        let url = Self::checked_url(url)?;
        std::fs::create_dir_all(dest_dir)?;
        let template = dest_dir.join("%(id)s.%(ext)s");
        let mut c = self.command();
        c.args([
            "--no-playlist",
            "--newline",
            "--progress",
            "-f",
            "bestaudio[ext=m4a]/bestaudio/best",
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
        ])
        .arg(&template)
        .arg("--")
        .arg(&url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| self.spawn_err(e))?;
        let mut stderr = child.stderr.take().expect("piped");
        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let mut done = None;
        for line in BufReader::new(child.stdout.take().expect("piped")).lines() {
            let line = line?;
            if let Some(ev) = parse_progress_line(&line) {
                progress(ev);
            } else if let Some(d) = parse_done_line(&line) {
                done = Some(d);
            }
        }
        let status = child.wait()?;
        let stderr = err_thread.join().unwrap_or_default();
        if !status.success() {
            return Err(YtError::Failed {
                code: status.code(),
                stderr: stderr.trim().to_owned(),
            });
        }
        done.ok_or_else(|| YtError::Parse("yt-dlp did not report the output file".into()))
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
            ffmpeg_location: None,
        };
        assert!(matches!(y.version(), Err(YtError::NotInstalled(_))));
        assert!(matches!(y.search("x", 1), Err(YtError::NotInstalled(_))));
        assert!(matches!(
            y.download("not a url", Path::new("/tmp"), &mut |_| {}),
            Err(YtError::InvalidUrl(_))
        ));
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
            ffmpeg_location: None,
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
            "#!/bin/sh\necho 'ERROR: Video unavailable' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let y = YtDlp {
            binary: bad,
            ffmpeg_location: None,
        };
        match y.download("dQw4w9WgXcQ", dir.path(), &mut |_| {}) {
            Err(YtError::Failed {
                code: Some(1),
                stderr,
            }) => assert!(stderr.contains("unavailable")),
            other => panic!("unexpected {other:?}"),
        }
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
    }
}
