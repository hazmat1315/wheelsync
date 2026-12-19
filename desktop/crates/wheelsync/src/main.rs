//! `wheelsync` — desktop app entry point.
//!
//! ```text
//! wheelsync                 # UI + audio + Link server
//! wheelsync --headless      # audio + Link server only (no window), Ctrl-C to quit
//! wheelsync --headless --no-audio --no-mdns --port 0   # CI / test box
//! ```

// Release builds for Windows open no console window. See `console` for what that costs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod console;

use anyhow::{Context, Result};
use clap::Parser;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wheelsync_audio::engine::Engine;
use wheelsync_audio::output::NullOutput;
use wheelsync_audio::{EngineHandle, decode_file};
use wheelsync_core::{DEFAULT_LINK_PORT, TrackSource};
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
    /// Path to the yt-dlp executable.
    #[arg(long, default_value = "yt-dlp")]
    yt_dlp: PathBuf,
    /// Add local audio files to the library at startup.
    #[arg(long, value_name = "FILE")]
    import: Vec<PathBuf>,
    /// Fixed pairing PIN (testing only — do not use on shared networks).
    #[arg(long, hide = true)]
    pin: Option<String>,
}

enum AudioOut {
    #[cfg(feature = "audio-device")]
    Device(#[allow(dead_code)] wheelsync_audio::output::CpalOutput),
    Null(#[allow(dead_code)] NullOutput),
}

fn start_audio(no_audio: bool) -> (EngineHandle, AudioOut, String) {
    const FALLBACK_RATE: u32 = 48_000;
    #[cfg(feature = "audio-device")]
    if !no_audio {
        if let Some(sr) = wheelsync_audio::output::default_output_sample_rate() {
            let (engine, handle) = Engine::new(sr);
            match wheelsync_audio::output::CpalOutput::start(engine) {
                Ok(out) => {
                    let status = format!("device output, {sr} Hz, {} ch", out.channels);
                    return (handle, AudioOut::Device(out), status);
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
    let _ = no_audio;
    let (engine, handle) = Engine::new(FALLBACK_RATE);
    (
        handle,
        AudioOut::Null(NullOutput::start(engine, 256)),
        format!("silent null output, {FALLBACK_RATE} Hz"),
    )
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

    let data_dir = match &args.data_dir {
        Some(d) => d.clone(),
        None => directories::ProjectDirs::from("app", "Wheelsync", "Wheelsync")
            .context("cannot determine a data directory; pass --data-dir")?
            .data_dir()
            .to_path_buf(),
    };
    std::fs::create_dir_all(&data_dir).with_context(|| format!("create {}", data_dir.display()))?;
    init_logging(has_terminal, &data_dir)?;
    let music_dir = args
        .music_dir
        .clone()
        .unwrap_or_else(|| data_dir.join("music"));
    std::fs::create_dir_all(&music_dir)?;

    let library = Library::open(&data_dir.join("library.sqlite")).context("open library")?;
    import_files(&library, &args.import);
    let library = Arc::new(Mutex::new(library));
    let youtube = Arc::new(YtDlp {
        binary: args.yt_dlp.clone(),
        ffmpeg_location: None,
    });
    match youtube.version() {
        Ok(v) => tracing::info!("yt-dlp {v}"),
        Err(e) => tracing::warn!("{e} — YouTube search/download disabled until installed"),
    }

    let (engine, _audio, audio_status) = start_audio(args.no_audio);
    tracing::info!("audio: {audio_status}");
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

    let run_headless = |reason: Option<String>| -> Result<()> {
        if let Some(r) = reason {
            tracing::warn!("{r}; continuing headless");
        }
        let status = link.as_ref().map(|l| l.status_handle());
        rt.block_on(async {
            let mut last_pin = None;
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => break,
                    _ = tick.tick() => {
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

    if args.headless {
        tracing::info!("headless mode: '{server_name}' running, Ctrl-C to stop");
        run_headless(None)?;
    } else {
        let deps = wheelsync_ui::UiDeps {
            engine: engine.clone(),
            library: library.clone(),
            youtube,
            music_dir,
            link: link.as_ref().map(|l| l.status_handle()),
            audio_status,
        };
        if let Err(e) = wheelsync_ui::run(deps) {
            match e {
                wheelsync_ui::UiError::NoDisplay => run_headless(Some(e.to_string()))?,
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
