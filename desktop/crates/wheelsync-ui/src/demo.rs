//! A scripted, fully offline scene for screenshots and headless UI tests: an in-memory
//! library of made-up tracks, two decks with synthetic audio (deck A playing), a fake
//! YouTube backend and a pretend connected iPad. Compiled for tests and with the `demo`
//! feature only.

use crate::{AudioInfo, UiDeps, WheelsyncApp};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use wheelsync_audio::engine::{AnalysisSource, Engine, prepare_buffer};
use wheelsync_audio::output::{MemorySink, render_offline};
use wheelsync_audio::{AudioBuffer, EngineHandle};
use wheelsync_core::*;
use wheelsync_library::tools::{Resolution, Source, Tool};
use wheelsync_library::{
    DownloadEvent, Downloaded, Library, NewTrack, YouTubeBackend, YtError, YtMetadata,
    YtSearchResult,
};
use wheelsync_link::{ClientInfo, LinkStatus};

const SR: u32 = 22_050;

/// Canned YouTube results; downloads fail (nothing is fetched in the demo).
pub struct FakeYouTube;

impl YouTubeBackend for FakeYouTube {
    fn search(&self, query: &str, _limit: usize) -> Result<Vec<YtSearchResult>, YtError> {
        Ok(youtube_results(query))
    }
    fn metadata(&self, _url: &str) -> Result<YtMetadata, YtError> {
        Err(YtError::Parse("demo".into()))
    }
    fn download(
        &self,
        _url: &str,
        _dest: &Path,
        _progress: &mut dyn FnMut(DownloadEvent),
    ) -> Result<Downloaded, YtError> {
        Err(YtError::Parse("demo: downloads are disabled".into()))
    }
}

pub fn youtube_results(_query: &str) -> Vec<YtSearchResult> {
    [
        ("Night Drive (Extended Mix)", "Lumen Avenue", 412),
        ("Night Drive", "Lumen Avenue - Topic", 236),
        (
            "Night Drive (Live at Harbour Hall)",
            "Harbour Hall Sessions",
            498,
        ),
        ("Night Drive – Analog Rework", "Kestrel", 371),
        ("Night Drive (Radio Edit)", "Lumen Avenue", 198),
    ]
    .iter()
    .enumerate()
    .map(|(i, (t, u, d))| YtSearchResult {
        video_id: format!("demo{i:07}"),
        url: format!("https://www.youtube.com/watch?v=demo{i:07}"),
        title: (*t).into(),
        uploader: (*u).into(),
        duration_s: Some(*d),
    })
    .collect()
}

/// Deterministic pseudo-random noise.
struct Lcg(u32);
impl Lcg {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
    }
}

/// A little electronic track: kick, hats, bass and a pad, with an intro, a breakdown and
/// a drop, so the waveform has shape.
pub fn synth_track(bpm: f32, seconds: f32, root_hz: f32, seed: u32) -> AudioBuffer {
    let frames = (seconds * SR as f32) as usize;
    let beat = 60.0 / bpm;
    let mut noise = Lcg(seed);
    let mut samples = Vec::with_capacity(frames * 2);
    for n in 0..frames {
        let t = n as f32 / SR as f32;
        let bar = (t / (beat * 4.0)) as u32;
        let tb = t % beat; // time since the beat
        let section = match bar {
            0..=7 => 0,   // intro: kick + hats
            8..=23 => 1,  // groove: + bass
            24..=31 => 2, // breakdown: pad only
            _ => 3,       // drop: everything
        };
        let kick = if section != 2 {
            let f = 50.0 + 90.0 * (-tb * 30.0).exp();
            (std::f32::consts::TAU * f * tb).sin() * (-tb * 7.0).exp() * 0.9
        } else {
            0.0
        };
        let off = (t + beat / 2.0) % beat;
        let hat = if section != 2 {
            noise.next() * (-off * 60.0).exp() * 0.22
        } else {
            0.0
        };
        let bass = if section == 1 || section == 3 {
            let env = (-(off) * 4.0).exp();
            (std::f32::consts::TAU * root_hz * t).sin().signum() * 0.18 * env
        } else {
            0.0
        };
        let pad = if section >= 2 {
            let swell = if section == 2 {
                (t % (beat * 32.0)) / (beat * 32.0)
            } else {
                0.6
            };
            [1.0, 1.25, 1.5]
                .iter()
                .map(|m| (std::f32::consts::TAU * root_hz * 4.0 * m * t).sin())
                .sum::<f32>()
                * 0.07
                * swell
        } else {
            0.0
        };
        let s = (kick + hat + bass + pad).clamp(-1.0, 1.0);
        samples.push(s);
        samples.push(s);
    }
    AudioBuffer {
        sample_rate: SR,
        samples,
    }
}

/// Title, artist, BPM, Camelot key, duration (ms).
type DemoTrack = (
    &'static str,
    &'static str,
    Option<f32>,
    Option<&'static str>,
    u32,
);

const LIBRARY: &[DemoTrack] = &[
    (
        "Midnight Transit",
        "Aurelia Vance",
        Some(124.0),
        Some("8A"),
        372_000,
    ),
    (
        "Glass Horizon",
        "Northwake",
        Some(126.0),
        Some("9A"),
        405_000,
    ),
    (
        "Low Tide Motion",
        "Kestrel",
        Some(122.0),
        Some("5A"),
        338_000,
    ),
    (
        "Signal Bloom",
        "Marlowe & Ives",
        Some(128.0),
        Some("10B"),
        291_000,
    ),
    (
        "Parallel Lines (Club Mix)",
        "Studio Meridian",
        Some(125.0),
        Some("7A"),
        447_000,
    ),
    (
        "Copper Sky",
        "Ines Calder",
        Some(118.0),
        Some("3B"),
        263_000,
    ),
    (
        "Afterglow Systems",
        "Northwake",
        Some(127.0),
        Some("8B"),
        356_000,
    ),
    (
        "Quiet Machines",
        "Halden",
        Some(120.0),
        Some("12A"),
        318_000,
    ),
    (
        "Harbour Lights",
        "Lumen Avenue",
        Some(123.0),
        Some("6A"),
        384_000,
    ),
    (
        "Night Drive (Extended Mix)",
        "Lumen Avenue",
        None,
        None,
        412_000,
    ),
];

/// What the scene contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    /// Both decks loaded, deck A playing, library full, iPad connected.
    Performing,
    /// Fresh install: empty library, nothing connected, decks empty.
    FirstRun,
}

pub struct Demo {
    pub deps: UiDeps,
    pub engine: Engine,
    pub link: LinkStatus,
}

fn resolutions() -> Vec<Resolution> {
    vec![
        Resolution {
            tool: Tool::YtDlp,
            found: Some((PathBuf::from("/usr/local/bin/yt-dlp"), Source::Path)),
            searched: vec![],
        },
        Resolution {
            tool: Tool::Ffmpeg,
            found: Some((
                PathBuf::from("/usr/local/bin/ffmpeg"),
                Source::KnownLocation,
            )),
            searched: vec![],
        },
        Resolution {
            tool: Tool::Ffprobe,
            found: Some((
                PathBuf::from("/usr/local/bin/ffprobe"),
                Source::KnownLocation,
            )),
            searched: vec![],
        },
    ]
}

fn run(engine: &mut Engine, h: &EngineHandle, ev: ControlEvent, frames: usize) {
    h.control(ev);
    render_offline(engine, frames, &mut MemorySink::default());
}

/// Build the scene. `settings_file` may not exist yet.
pub fn build(scene: Scene, settings_file: PathBuf) -> Demo {
    let (mut engine, handle) = Engine::new(48_000);
    let library = Library::open_in_memory().expect("in-memory library");
    let mut link = LinkStatus {
        mdns_active: true,
        local_addr: Some(SocketAddr::from((
            Ipv4Addr::new(192, 168, 1, 23),
            DEFAULT_LINK_PORT,
        ))),
        ..Default::default()
    };
    if scene == Scene::Performing {
        for (title, artist, bpm, key, ms) in LIBRARY {
            library
                .add_track(&NewTrack {
                    title: (*title).into(),
                    artist: (*artist).into(),
                    duration_ms: *ms,
                    bpm: *bpm,
                    key: key.and_then(MusicalKey::parse_camelot),
                    path: PathBuf::from(format!("/music/{title}.m4a")),
                    source: TrackSource::YouTube,
                    source_id: None,
                })
                .expect("add track");
        }
        let decks = [
            (DeckId::A, 1u64, 124.0f32, "8A", 55.0f32, 0u32),
            (DeckId::B, 2, 126.0, "9A", 61.0, 7),
        ];
        for (deck, id, bpm, key, root, seed) in decks {
            let (title, artist, ..) = LIBRARY[id as usize - 1];
            let audio = synth_track(bpm, 96.0, root, seed);
            let analysis = TrackAnalysis {
                bpm: Some(bpm),
                beat_offset_s: 0.0,
                key: MusicalKey::parse_camelot(key),
                start_offset_s: Some(0.0),
            };
            let prepared =
                prepare_buffer(audio, id, title, artist, AnalysisSource::Stored(analysis));
            handle.load(deck, prepared);
        }
        render_offline(&mut engine, 512, &mut MemorySink::default());
        let sr = 48_000usize;
        // Deck B: cue + hot cues placed, parked at the second hot cue.
        for (n, t) in [(0u8, 7.62f64), (1, 30.48), (2, 45.71), (3, 60.95)] {
            run(
                &mut engine,
                &handle,
                ControlEvent::Seek {
                    deck: DeckId::B,
                    position_s: t,
                },
                64,
            );
            run(
                &mut engine,
                &handle,
                ControlEvent::HotCue {
                    deck: DeckId::B,
                    index: n,
                    action: HotCueAction::Jump,
                },
                64,
            );
        }
        run(
            &mut engine,
            &handle,
            ControlEvent::Seek {
                deck: DeckId::B,
                position_s: 30.48,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::Transport {
                deck: DeckId::B,
                action: TransportAction::CueDown,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::Transport {
                deck: DeckId::B,
                action: TransportAction::CueUp,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::Pitch {
                deck: DeckId::B,
                position: -0.2,
                range_pct: 8,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::HeadphoneCue {
                deck: DeckId::B,
                enabled: true,
            },
            64,
        );
        // Deck A: hot cues, then playing in the groove section, nudged up a little.
        for (n, t) in [(0u8, 0.0f64), (1, 15.48), (2, 46.45)] {
            run(
                &mut engine,
                &handle,
                ControlEvent::Seek {
                    deck: DeckId::A,
                    position_s: t,
                },
                64,
            );
            run(
                &mut engine,
                &handle,
                ControlEvent::HotCue {
                    deck: DeckId::A,
                    index: n,
                    action: HotCueAction::Jump,
                },
                64,
            );
        }
        run(
            &mut engine,
            &handle,
            ControlEvent::Pitch {
                deck: DeckId::A,
                position: 0.12,
                range_pct: 8,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::Seek {
                deck: DeckId::A,
                position_s: 66.0,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::Sync {
                deck: DeckId::A,
                action: SyncAction::Enable,
            },
            64,
        );
        run(
            &mut engine,
            &handle,
            ControlEvent::Fx {
                deck: DeckId::A,
                kind: FxKind::Echo,
                action: FxAction::On,
                amount: 0.35,
                beats: 0.75,
            },
            64,
        );
        for ev in [
            ControlEvent::Eq {
                deck: DeckId::A,
                band: EqBand::High,
                gain_db: -4.0,
            },
            ControlEvent::Eq {
                deck: DeckId::B,
                band: EqBand::Low,
                gain_db: -26.0,
            },
            ControlEvent::Filter {
                deck: DeckId::B,
                value: 0.22,
            },
            ControlEvent::ChannelFader {
                deck: DeckId::B,
                value: 0.72,
            },
            ControlEvent::Crossfader { position: -0.35 },
            ControlEvent::Transport {
                deck: DeckId::A,
                action: TransportAction::Play,
            },
        ] {
            run(&mut engine, &handle, ev, 64);
        }
        // Play a little so the meters and playhead move.
        render_offline(&mut engine, sr / 3, &mut MemorySink::default());
        link.clients.push(ClientInfo {
            session_id: 1,
            client_id: [7; 16],
            device_name: "Studio iPad".into(),
            addr: SocketAddr::from((Ipv4Addr::new(192, 168, 1, 41), 50_112)),
            paired: true,
            active: true,
        });
    }
    let deps = UiDeps {
        engine: handle,
        library: Arc::new(Mutex::new(library)),
        youtube: Arc::new(FakeYouTube),
        music_dir: PathBuf::from("/music"),
        link: None,
        audio: AudioInfo {
            status: "MacBook Pro Speakers, 48000 Hz, 2 ch".into(),
            device: Some("MacBook Pro Speakers".into()),
            sample_rate: 48_000,
            buffer_frames: Some(256),
        },
        tools_notice: None,
        tools: resolutions(),
        settings_file,
        list_audio_devices: Arc::new(|| {
            vec![
                "MacBook Pro Speakers".into(),
                "USB Audio CODEC".into(),
                "AirPods Pro".into(),
            ]
        }),
        autodj: None,
    };
    Demo { deps, engine, link }
}

/// Auto-DJ in the middle of an EQ-swap blend, with a planned queue.
pub fn autodj_status() -> wheelsync_autodj::AutoDjStatus {
    use wheelsync_autodj::{AutoDjSettings, AutoDjStatus, MixStatus, Phase, QueueItem, Style};
    let q =
        |id, title: &str, artist: &str, bpm: f32, key: &str, energy: f32, why: &str| QueueItem {
            id,
            title: title.into(),
            artist: artist.into(),
            bpm: Some(bpm),
            key: MusicalKey::parse_camelot(key),
            energy: Some(energy),
            duration_s: 360.0,
            why: why.into(),
            pinned: id == 12,
        };
    AutoDjStatus {
        phase: Phase::Mixing,
        main: Some(DeckId::B),
        mix: Some(MixStatus {
            title: "Kerri Chandler – Rain".into(),
            style: Some(Style::EqSwap),
            total_bars: 16,
            bars_until_start: None,
            bars_left: Some(9),
            progress_pct: 44,
            on_phrase: true,
        }),
        queue: vec![
            q(
                12,
                "Strings of Life",
                "Rhythim Is Rhythim",
                125.0,
                "9A",
                0.71,
                "8A→9A · tempo +0.8% · energy 0.71 (aim 0.68)",
            ),
            q(
                7,
                "Spastik",
                "Plastikman",
                126.0,
                "9A",
                0.84,
                "9A→9A · tempo +0.8% · energy 0.84 (aim 0.72)",
            ),
            q(
                31,
                "Can You Feel It",
                "Mr. Fingers",
                122.0,
                "10A",
                0.55,
                "9A→10A · tempo −3.2% · energy 0.55 (aim 0.74)",
            ),
            q(
                4,
                "Night Drive (Extended Mix)",
                "Lumen",
                124.0,
                "10B",
                0.62,
                "10A→10B · tempo +1.6% · energy 0.62 (aim 0.76)",
            ),
        ],
        message: None,
        settings: AutoDjSettings::default(),
        played: 6,
    }
}

/// The app for a scene, with its pretend Link status applied.
pub fn app(demo: &Demo, ctx: &eframe::egui::Context) -> WheelsyncApp {
    let mut app = WheelsyncApp::with_context(ctx, demo.deps.clone());
    app.preview_link_status(demo.link.clone());
    app
}
