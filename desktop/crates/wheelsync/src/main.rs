//! `wheelsync` — desktop app entry point.
//!
//! ```text
//! wheelsync                 # UI + audio + Link server
//! wheelsync --headless      # audio + Link server only (no window), Ctrl-C to quit
//! wheelsync --headless --no-audio --no-mdns --port 0   # CI / test box
//! wheelsync --headless --autodj   # headless with Auto-DJ on (or WHEELSYNC_AUTODJ=1)
//! wheelsync --headless --record-practice   # record a practice mix until Ctrl-C, then
//!                                          # score it (Mix Coach) and write report.md
//! wheelsync doctor          # print version, OS and where yt-dlp/ffmpeg were found
//! ```

// Release builds for Windows open no console window. See `console` for what that costs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod console;
mod doctor;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wheelsync_audio::engine::Engine;
use wheelsync_audio::output::NullOutput;
use wheelsync_audio::{EngineHandle, decode_file};
use wheelsync_core::{DEFAULT_LINK_PORT, TrackSource};
use wheelsync_library::tools::{self, SearchEnv, Tool};
use wheelsync_library::{Library, NewTrack, YtDlp};
use wheelsync_link::services::{AnalysisQueue, HotCueSaver};
use wheelsync_link::{LinkConfig, LinkContext, LinkServer};

#[derive(Parser, Debug)]
#[command(
    name = "wheelsync",
    version,
    about = "Wheelsync desktop: two-deck DJ engine controlled from an iPad"
)]
struct Args {
    #[command(subcommand)]
    command: Option<Cmd>,
    /// Run engine + Link server without a window (Ctrl-C to stop).
    #[arg(long)]
    headless: bool,
    /// Link WebSocket port (0 = pick a free port).
    #[arg(long, default_value_t = DEFAULT_LINK_PORT)]
    port: u16,
    /// Address to bind the Link server to.
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
    bind: IpAddr,
    /// Name shown to controllers (defaults to the host name).
    #[arg(long)]
    name: Option<String>,
    /// Directory for the library database, pairings and server id.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Directory for downloaded audio (default: <data-dir>/music).
    #[arg(long)]
    music_dir: Option<PathBuf>,
    /// Don't announce over mDNS.
    #[arg(long)]
    no_mdns: bool,
    /// Don't start the Link server.
    #[arg(long)]
    no_link: bool,
    /// Don't open an audio device; render into a silent real-time sink.
    #[arg(long)]
    no_audio: bool,
    /// Path to the yt-dlp executable (default: searched for, see `wheelsync doctor`).
    #[arg(long)]
    yt_dlp: Option<PathBuf>,
    /// Path to the ffmpeg executable (default: searched for, see `wheelsync doctor`).
    #[arg(long)]
    ffmpeg: Option<PathBuf>,
    /// Add local audio files to the library at startup.
    #[arg(long, value_name = "FILE")]
    import: Vec<PathBuf>,
    /// Turn Auto-DJ on at startup, also with --headless (integration tests, unattended
    /// sets). Same as WHEELSYNC_AUTODJ=1.
    #[arg(long)]
    autodj: bool,
    /// With --headless: record a Mix Coach practice session until Ctrl-C (or the length
    /// limit in Settings), then analyse it and write `report.md` into the session folder.
    #[arg(long, requires = "headless")]
    record_practice: bool,
    /// Fixed pairing PIN (testing only — do not use on shared networks).
    #[arg(long, hide = true)]
    pin: Option<String>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Print the version, OS, and where yt-dlp, ffmpeg and ffprobe were found (or every
    /// place they were looked for), then exit.
    Doctor,
}

/// Name of the settings file, in the data directory: explicit program paths plus the
/// Settings screen's audio and colour choices.
const TOOLS_CONF: &str = wheelsync_library::settings::SETTINGS_FILE;

/// Is an environment flag (`WHEELSYNC_AUTODJ`) set to a true value?
fn env_flag(v: Option<&str>) -> bool {
    v.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

impl Args {
    /// `--autodj` or `WHEELSYNC_AUTODJ=1`.
    fn autodj_at_start(&self, env: Option<&str>) -> bool {
        self.autodj || env_flag(env)
    }

    fn data_dir(&self) -> Result<PathBuf> {
        Ok(match &self.data_dir {
            Some(d) => d.clone(),
            None => directories::ProjectDirs::from("app", "Wheelsync", "Wheelsync")
                .context("cannot determine a data directory; pass --data-dir")?
                .data_dir()
                .to_path_buf(),
        })
    }

    /// Where to look for the external programs: flags, then the environment and tools.conf.
    fn search_env(&self, data_dir: &Path) -> SearchEnv {
        let mut cli = vec![];
        if let Some(p) = &self.yt_dlp {
            cli.push((Tool::YtDlp, p.clone()));
        }
        if let Some(p) = &self.ffmpeg {
            cli.push((Tool::Ffmpeg, p.clone()));
        }
        let conf = std::fs::read_to_string(data_dir.join(TOOLS_CONF)).ok();
        SearchEnv::from_process(&cli, conf.as_deref())
    }
}

fn run_doctor(args: &Args) -> Result<()> {
    let data_dir = args.data_dir()?;
    let config_file = data_dir.join(TOOLS_CONF);
    let report = doctor::Report {
        version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        config_present: config_file.is_file(),
        config_file: &config_file,
        log_file: &data_dir.join("wheelsync.log"),
        sections: doctor::sections(&args.search_env(&data_dir)),
    };
    print!("{}", report.render());
    Ok(())
}

/// Shown in the window when YouTube can't work: what is missing and where it was looked for.
fn tools_notice(resolutions: &[tools::Resolution]) -> Option<String> {
    let lines: Vec<String> = resolutions
        .iter()
        .filter(|r| r.tool != Tool::Ffprobe)
        .filter_map(|r| r.not_found())
        .map(|nf| {
            format!(
                "{} not found. Searched: {}",
                nf.tool,
                tools::join_paths(&nf.searched)
            )
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

enum AudioOut {
    #[cfg(feature = "audio-device")]
    Device(#[allow(dead_code)] wheelsync_audio::output::CpalOutput),
    Null(#[allow(dead_code)] NullOutput),
}

/// Start the engine on the device the settings pick (or the default), falling back to a
/// silent paced output.
fn start_audio(
    no_audio: bool,
    opts: &wheelsync_audio::output::OutputOptions,
) -> (EngineHandle, AudioOut, wheelsync_ui::AudioInfo) {
    const FALLBACK_RATE: u32 = 48_000;
    #[cfg(feature = "audio-device")]
    if !no_audio {
        if let Some(sr) = wheelsync_audio::output::output_sample_rate(opts) {
            let (engine, handle) = Engine::new(sr);
            match wheelsync_audio::output::CpalOutput::start_with(engine, opts) {
                Ok(out) => {
                    let info = wheelsync_ui::AudioInfo {
                        status: format!("{}, {sr} Hz, {} ch", out.device_name, out.channels),
                        device: Some(out.device_name.clone()),
                        sample_rate: sr,
                        buffer_frames: out.buffer_frames,
                    };
                    return (handle, AudioOut::Device(out), info);
                }
                Err(e) => {
                    tracing::warn!("audio device failed ({e}); falling back to silent output")
                }
            }
        } else {
            tracing::warn!("no audio output device found; falling back to silent output");
        }
    }
    #[cfg(not(feature = "audio-device"))]
    let _ = (no_audio, opts);
    let (engine, handle) = Engine::new(FALLBACK_RATE);
    let info = wheelsync_ui::AudioInfo {
        status: format!("silent null output, {FALLBACK_RATE} Hz"),
        device: None,
        sample_rate: FALLBACK_RATE,
        buffer_frames: None,
    };
    (handle, AudioOut::Null(NullOutput::start(engine, 256)), info)
}

/// Output device names for the Settings screen (listed on demand: enumerating can be slow).
fn audio_device_lister() -> wheelsync_ui::DeviceLister {
    #[cfg(feature = "audio-device")]
    return std::sync::Arc::new(wheelsync_audio::output::output_device_names);
    #[cfg(not(feature = "audio-device"))]
    return std::sync::Arc::new(Vec::new);
}

fn default_name() -> String {
    std::env::var("WHEELSYNC_NAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "Wheelsync".into())
}

/// Stable server UUID persisted in the data dir (so iPads recognise this desktop).
fn server_id(data_dir: &Path) -> [u8; 16] {
    let path = data_dir.join("server_id");
    if let Ok(s) = std::fs::read_to_string(&path)
        && let Ok(u) = uuid::Uuid::parse_str(s.trim())
    {
        return *u.as_bytes();
    }
    let u = uuid::Uuid::new_v4();
    let _ = std::fs::write(&path, u.to_string());
    *u.as_bytes()
}

fn import_files(lib: &Library, files: &[PathBuf]) {
    for f in files {
        let path = match f.canonicalize() {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("import {}: {e}", f.display());
                continue;
            }
        };
        let duration_ms = match decode_file(&path) {
            Ok(b) => (b.duration_s() * 1000.0) as u32,
            Err(e) => {
                tracing::warn!("import {}: {e}", path.display());
                continue;
            }
        };
        let title = path
            .file_stem()
            .map_or("Untitled".into(), |s| s.to_string_lossy().into_owned());
        let new = NewTrack {
            title,
            artist: String::new(),
            duration_ms,
            bpm: None,
            key: None,
            path: path.clone(),
            source: TrackSource::Local,
            source_id: None,
        };
        match lib.add_track(&new) {
            Ok(id) => tracing::info!("imported #{id}: {}", path.display()),
            Err(e) => tracing::warn!("import {}: {e}", path.display()),
        }
    }
}

/// Log to stdout, or to `wheelsync.log` (last run only) when there is no terminal.
fn init_logging(has_terminal: bool, data_dir: &Path) -> Result<()> {
    let log = tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "info,wgpu=warn,winit=warn".into()),
    );
    if has_terminal {
        log.init();
    } else {
        let path = data_dir.join("wheelsync.log");
        let file =
            std::fs::File::create(&path).with_context(|| format!("create {}", path.display()))?;
        log.with_ansi(false).with_writer(Mutex::new(file)).init();
    }
    Ok(())
}

/// Mix Coach practice sessions, in the data directory (the Coach tab uses the same).
const SESSIONS_DIR: &str = "sessions";

/// Stop a headless practice recording, store it and write its report.
fn finish_practice(
    p: wheelsync_coach::practice::Practice,
    library: &Mutex<Library>,
    settings: &wheelsync_library::settings::CoachSettings,
) -> Result<()> {
    use wheelsync_coach::practice::{self, Finished};
    let (id, dir) = (p.id, p.recorder.dir().to_path_buf());
    let finished = practice::finish(p, library, settings).context("practice session")?;
    tracing::info!("{}", finished.message());
    println!("WHEELSYNC_COACH {}", finished.message());
    if let Finished::Analysed { report, .. } = &finished {
        let started_at = library
            .lock()
            .unwrap()
            .get_session(id)?
            .map_or(0, |r| r.started_at);
        let path = practice::export_markdown(&dir, started_at, report)
            .with_context(|| format!("write the report into {}", dir.display()))?;
        println!("WHEELSYNC_COACH_REPORT {}", path.display());
    }
    Ok(())
}

fn main() -> Result<()> {
    let has_terminal = console::attach();
    let result = run(has_terminal);
    if let Err(e) = &result
        && !has_terminal
    {
        console::show_error(&format!("Wheelsync has to close.\n\n{e:#}"));
    }
    result
}

fn run(has_terminal: bool) -> Result<()> {
    let args = Args::parse();
    if let Some(Cmd::Doctor) = args.command {
        return run_doctor(&args);
    }

    let data_dir = args.data_dir()?;
    std::fs::create_dir_all(&data_dir).with_context(|| format!("create {}", data_dir.display()))?;
    init_logging(has_terminal, &data_dir)?;
    let music_dir = args
        .music_dir
        .clone()
        .unwrap_or_else(|| data_dir.join("music"));
    std::fs::create_dir_all(&music_dir)?;

    let library = Library::open(&data_dir.join("library.sqlite")).context("open library")?;
    import_files(&library, &args.import);
    match library.fail_interrupted_sessions() {
        Ok(0) => {}
        Ok(n) => tracing::info!("{n} interrupted practice recording(s) marked failed"),
        Err(e) => tracing::warn!("could not check practice sessions: {e}"),
    }
    let library = Arc::new(Mutex::new(library));
    let resolutions = tools::resolve_all(&Tool::ALL, &args.search_env(&data_dir));
    tools::log_resolutions(&resolutions);
    let tools_notice = tools_notice(&resolutions);
    let youtube = Arc::new(YtDlp::from_resolutions(&resolutions));
    if resolutions[0].found.is_some() {
        match youtube.version() {
            Ok(v) => tracing::info!("yt-dlp {v}"),
            Err(e) => tracing::warn!("yt-dlp does not run: {e}"),
        }
    }

    let settings_file = data_dir.join(TOOLS_CONF);
    let settings = wheelsync_library::Settings::load(&settings_file);
    let output_opts = wheelsync_audio::output::OutputOptions {
        device: settings.audio_device.clone(),
        buffer_frames: settings.audio_buffer_frames,
    };
    let (engine, _audio, audio) = start_audio(args.no_audio, &output_opts);
    tracing::info!("audio: {}", audio.status);
    let hot_cue_saver = HotCueSaver::start(engine.clone(), library.clone());
    let _analysis = AnalysisQueue::start(library.clone());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("wheelsync-rt")
        .build()?;
    let server_name = args.name.clone().unwrap_or_else(default_name);
    let link = if args.no_link {
        None
    } else {
        let cfg = LinkConfig {
            bind: SocketAddr::new(args.bind, args.port),
            server_name: server_name.clone(),
            server_id: server_id(&data_dir),
            mdns: !args.no_mdns,
            pairing_file: Some(data_dir.join("pairings.json")),
            fixed_pin: args.pin.clone(),
            ..Default::default()
        };
        let ctx = LinkContext {
            engine: engine.clone(),
            library: library.clone(),
            youtube: youtube.clone(),
            music_dir: music_dir.clone(),
        };
        Some(
            rt.block_on(LinkServer::start(cfg, ctx))
                .context("start Link server")?,
        )
    };
    if let Some(l) = &link {
        // Machine-readable line for scripts/tests.
        println!("WHEELSYNC_LINK ws://{}", l.local_addr());
    }

    // `stop_early`: also stop (without Ctrl-C) once this says so.
    let run_headless = |reason: Option<String>, stop_early: &dyn Fn() -> bool| -> Result<()> {
        if let Some(r) = reason {
            tracing::warn!("{r}; continuing headless");
        }
        let status = link.as_ref().map(|l| l.status_handle());
        rt.block_on(async {
            let mut last_pin = None;
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            // One listener for the whole loop: a fresh ctrl_c() per iteration misses a
            // Ctrl-C that arrives between two iterations, and the process never stops.
            let ctrl_c = tokio::signal::ctrl_c();
            tokio::pin!(ctrl_c);
            loop {
                tokio::select! {
                    _ = &mut ctrl_c => break,
                    _ = tick.tick() => {
                        if stop_early() {
                            break;
                        }
                        if let Some(st) = &status {
                            let pin = st.status().pin_to_display;
                            if pin != last_pin {
                                if let Some(p) = &pin {
                                    tracing::info!("controller waiting to pair — PIN: {p}");
                                }
                                last_pin = pin;
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    };

    // Auto-DJ status reaches controllers as Notice toasts (PROTOCOL.md §6.3).
    let autodj_on = args.autodj_at_start(std::env::var("WHEELSYNC_AUTODJ").ok().as_deref());
    let start_autodj = || {
        let notify: Option<wheelsync_autodj::NoticeFn> = link.as_ref().map(|l| {
            let status = l.status_handle();
            let f: wheelsync_autodj::NoticeFn = Arc::new(move |text: &str, warning: bool| {
                use wheelsync_core::protocol::NoticeLevel;
                let level = if warning {
                    NoticeLevel::Warning
                } else {
                    NoticeLevel::Info
                };
                status.post_notice(level, text);
            });
            f
        });
        wheelsync_autodj::AutoDj::start(wheelsync_autodj::AutoDjConfig {
            engine: engine.clone(),
            library: library.clone(),
            settings_file: Some(data_dir.join(wheelsync_autodj::settings::SETTINGS_FILE)),
            notify,
            start_enabled: autodj_on,
        })
    };

    if args.headless {
        tracing::info!("headless mode: '{server_name}' running, Ctrl-C to stop");
        // Without a window there is nothing to turn Auto-DJ on with: only `--autodj`.
        let _autodj = autodj_on.then(|| {
            tracing::info!("Auto-DJ on (--autodj)");
            start_autodj()
        });
        let practice = if args.record_practice {
            let p = wheelsync_coach::practice::start(
                engine.clone(),
                &library,
                &data_dir.join(SESSIONS_DIR),
                &settings.coach,
            )
            .context("start practice recording")?;
            tracing::info!(
                "recording a practice mix into {} (Ctrl-C to stop, {} min limit)",
                p.recorder.dir().display(),
                settings.coach.sanitized().max_minutes
            );
            println!("WHEELSYNC_COACH_RECORDING {}", p.recorder.dir().display());
            Some(p)
        } else {
            None
        };
        let limit_reached = || {
            practice
                .as_ref()
                .is_some_and(|p| p.recorder.finished_by_itself())
        };
        run_headless(None, &limit_reached)?;
        if let Some(p) = practice {
            finish_practice(p, &library, &settings.coach)?;
        }
    } else {
        let autodj = start_autodj();
        // If there is no display after all, a `--autodj` set carries on headless.
        let _keep_autodj = autodj_on.then(|| autodj.clone());
        let deps = wheelsync_ui::UiDeps {
            autodj: Some(autodj),
            engine: engine.clone(),
            library: library.clone(),
            youtube,
            music_dir,
            link: link.as_ref().map(|l| l.status_handle()),
            audio,
            tools_notice,
            tools: resolutions,
            settings_file,
            list_audio_devices: audio_device_lister(),
        };
        if let Err(e) = wheelsync_ui::run(deps) {
            match e {
                wheelsync_ui::UiError::NoDisplay => run_headless(Some(e.to_string()), &|| false)?,
                other => return Err(other.into()),
            }
        }
    }

    if let Some(l) = link {
        rt.block_on(l.shutdown());
    }
    drop(hot_cue_saver); // saves the last edits
    tracing::info!("bye");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Args::command().debug_assert();
        let a =
            Args::try_parse_from(["wheelsync", "--headless", "--no-audio", "--port", "0"]).unwrap();
        assert!(a.headless && a.no_audio);
        assert_eq!(a.port, 0);
        assert!(!a.autodj_at_start(None));
        let a = Args::try_parse_from(["wheelsync", "--headless", "--autodj"]).unwrap();
        assert!(a.headless && a.autodj_at_start(None));
        let a = Args::try_parse_from(["wheelsync", "--headless"]).unwrap();
        assert!(a.autodj_at_start(Some("1")) && a.autodj_at_start(Some(" TRUE ")));
        assert!(!a.autodj_at_start(Some("0")) && !a.autodj_at_start(Some("")));
        let a = Args::try_parse_from(["wheelsync", "--headless", "--record-practice"]).unwrap();
        assert!(a.record_practice);
        // Recording needs the headless loop (the window has its own Coach tab).
        assert!(Args::try_parse_from(["wheelsync", "--record-practice"]).is_err());
        let a = Args::try_parse_from(["wheelsync", "--ffmpeg", "/x/ffmpeg", "doctor"]).unwrap();
        assert!(matches!(a.command, Some(Cmd::Doctor)));
        assert_eq!(a.ffmpeg, Some(PathBuf::from("/x/ffmpeg")));
        assert_eq!(a.yt_dlp, None);
    }

    #[test]
    fn notice_names_missing_tools_but_not_ffprobe() {
        use tools::{Resolution, Source};
        let r = |tool, found: bool| Resolution {
            tool,
            found: found.then(|| (PathBuf::from("/bin/x"), Source::Path)),
            searched: vec![PathBuf::from("/a/x"), PathBuf::from("/b/x")],
        };
        assert_eq!(
            tools_notice(&[
                r(Tool::YtDlp, true),
                r(Tool::Ffmpeg, true),
                r(Tool::Ffprobe, false)
            ]),
            None
        );
        assert_eq!(
            tools_notice(&[r(Tool::YtDlp, false), r(Tool::Ffmpeg, true)]).unwrap(),
            "yt-dlp not found. Searched: /a/x, /b/x"
        );
    }

    #[test]
    fn server_id_is_stable() {
        let dir = std::env::temp_dir().join(format!("ws-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = server_id(&dir);
        assert_eq!(a, server_id(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }
}
