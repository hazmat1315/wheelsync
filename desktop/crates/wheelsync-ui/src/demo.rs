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

/// Two practice sessions and the newest one's report card (Coach tab).
pub fn coach_sessions() -> (
    Vec<wheelsync_library::SessionRow>,
    wheelsync_coach::SessionReport,
) {
    use wheelsync_coach::report::{AxisReport, Finding, MixedBy, TrackLabel, TransitionReport};
    use wheelsync_coach::{Axis, SessionReport};
    use wheelsync_library::{SessionRow, SessionStatus};
    let row = |id, started_at, duration_s, status, overall, n| SessionRow {
        id,
        started_at,
        dir: PathBuf::from(format!("/tmp/wheelsync-demo/session-{id}")),
        duration_s,
        sample_rate: 48_000,
        bit_depth: 16,
        status,
        scoring_version: Some(wheelsync_coach::SCORING_VERSION),
        overall_score: overall,
        transition_count: n,
        analysed_at: None,
        summary_json: None,
        kind: wheelsync_library::KIND_FREE.into(),
        drill_json: None,
        lesson_id: None,
    };
    let axis = |axis, score: f32, headline: &str, tip: Option<&str>| AxisReport {
        axis,
        score: Some(score),
        fault: tip.is_some(),
        headline: headline.into(),
        findings: vec![],
        tips: tip.into_iter().map(str::to_owned).collect(),
        metrics: Default::default(),
    };
    let mut drift = axis(
        Axis::BeatDrift,
        54.0,
        "Beats drifted up to 38 ms apart during the blend",
        Some("Tempos were 1.2% apart: match the pitch faders before bringing B in."),
    );
    drift.findings.push(Finding {
        at_s: 151.0,
        text: "Worst drift: 38 ms (deck B ahead)".into(),
    });
    drift.metrics = serde_json::json!({
        "p90_ms": 33.0, "max_ms": 38.0, "worst_at_s": 151.0,
        "start_offset_ms": 4.0, "end_offset_ms": 34.0, "accumulated_ms": 30.0, "notes": [],
    });
    let t = |index, start_s: f64, from: &str, to: &str, axes: Vec<AxisReport>, overall| {
        TransitionReport {
            index,
            start_s,
            end_s: start_s + 24.0,
            crossover_s: start_s + 12.0,
            from_deck: if index % 2 == 0 { DeckId::A } else { DeckId::B },
            to_deck: if index % 2 == 0 { DeckId::B } else { DeckId::A },
            from_track: TrackLabel {
                id: Some(1),
                label: from.into(),
            },
            to_track: TrackLabel {
                id: Some(2),
                label: to.into(),
            },
            blend: true,
            mixed_by: MixedBy::Human,
            axes,
            overall: Some(overall),
            key_warning: None,
            key_check: true,
            drift_point_s: None,
            from_position_s: Some(180.0),
            to_position_s: Some(0.0),
            attribution: wheelsync_coach::report::Attribution::Engine,
        }
    };
    let clean = |i| {
        vec![
            axis(Axis::DeadAir, 100.0, "No dead air", None),
            axis(Axis::GainMatch, 96.0, "Levels matched within 0.8 LU", None),
            axis(Axis::Clipping, 100.0, "No limiting", None),
            axis(Axis::BeatDrift, 92.0 - i as f32, "Beats within 6 ms", None),
            axis(Axis::PhraseAlignment, 100.0, "In on the phrase", None),
        ]
    };
    let mut second = t(
        1,
        140.0,
        "Night Drive – Kiko",
        "Glasshouse – Mera",
        vec![
            axis(Axis::DeadAir, 100.0, "No dead air", None),
            axis(
                Axis::GainMatch,
                62.0,
                "Incoming track 4.6 LU louder",
                Some("Trim deck B down about 4.5 dB before the blend."),
            ),
            axis(Axis::Clipping, 100.0, "No limiting", None),
            drift,
            axis(Axis::PhraseAlignment, 100.0, "In on the phrase", None),
        ],
        72.0,
    );
    second.drift_point_s = Some(151.0);
    second.axes[1].metrics = serde_json::json!({
        "outgoing_lufs": -14.0, "incoming_lufs": -9.4, "step_lu": 4.6, "blend_bump_lu": 0.4,
        "incoming_trim_db": 0.0, "incoming_gain_db": 0.0,
    });
    second.key_warning = Some("Likely key clash: 8A into 3A".into());
    let report = SessionReport {
        scoring_version: wheelsync_coach::SCORING_VERSION,
        duration_s: 412.0,
        transitions: vec![
            t(
                0,
                52.0,
                "Tidal – Orsa",
                "Night Drive – Kiko",
                clean(0),
                97.0,
            ),
            second,
            t(
                2,
                290.0,
                "Glasshouse – Mera",
                "Low Sun – Arro",
                clean(2),
                95.0,
            ),
        ],
        overall: Some(88.0),
        energy: (0..14)
            .map(|i| (i as f64 * 30.0, -12.0 + (i as f32 * 0.7).sin() * 2.5))
            .collect(),
        energy_notes: vec!["Energy dipped 3.1 LU around 4:00.".into()],
        notes: vec![],
        import: None,
    };
    let sessions = vec![
        row(
            2,
            1_766_700_000,
            412.0,
            SessionStatus::Analysed,
            Some(88.0),
            3,
        ),
        row(1, 1_766_600_000, 1_310.0, SessionStatus::Recorded, None, 0),
    ];
    (sessions, report)
}

/// A real imported session for the Phase 3 previews: a two-track synthetic mix (128 BPM
/// into a 124 BPM record pitched up, a 16 s blend) written to `dir` as if exported from
/// another DJ app, then imported and analysed — with both source tracks when `aligned`
/// (Tier 2), from the audio alone otherwise (Tier 1). Returns the session list (one row)
/// and its report, plus the mix and source file paths.
pub fn imported_session(
    dir: &Path,
    aligned: bool,
) -> (
    Vec<wheelsync_library::SessionRow>,
    wheelsync_coach::SessionReport,
    PathBuf,
    Vec<PathBuf>,
) {
    use wheelsync_audio::decode::write_wav_pcm16;
    use wheelsync_coach::testkit::{MixPart, Synth, fade, render_mix, synth_audio};
    std::fs::create_dir_all(dir).unwrap();
    let a = synth_audio(&Synth::new(128.0, 170.0).patterned(11));
    let b = {
        let mut s = Synth::new(124.0, 170.0).patterned(29);
        s.bass_hz = 73.42;
        s.level = 0.42;
        s.bright = true;
        synth_audio(&s)
    };
    let mix = render_mix(
        &[
            MixPart {
                audio: &a,
                at_s: 0.0,
                src_start_s: 0.0,
                speed: 1.0,
                gain: Box::new(fade(90.0, 106.0, false)),
            },
            MixPart {
                audio: &b,
                at_s: 45.0 * 4.0 * 60.0 / 128.0,
                src_start_s: 0.0,
                speed: 128.0 / 124.0,
                gain: Box::new(fade(90.0, 106.0, true)),
            },
        ],
        200.0,
    );
    let set = dir.join("Saturday warm-up (rekordbox export).wav");
    let (pa, pb) = (
        dir.join("Night Drive - Kiko.wav"),
        dir.join("Glasshouse - Mera.wav"),
    );
    write_wav_pcm16(&set, &mix).unwrap();
    write_wav_pcm16(&pa, &a).unwrap();
    write_wav_pcm16(&pb, &b).unwrap();
    let sources = vec![pa, pb];
    let library = Mutex::new(Library::open_in_memory().unwrap());
    let srcs = if aligned {
        sources
            .iter()
            .map(|p| wheelsync_coach::SourceTrack {
                path: p.clone(),
                library_id: None,
                title: p
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .replace(" - ", " – "),
                artist: String::new(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let (_, report) = wheelsync_coach::practice::import_mix(
        &library,
        &dir.join(if aligned {
            "sessions-t2"
        } else {
            "sessions-t1"
        }),
        &set,
        srcs,
        &wheelsync_coach::DEFAULT_WEIGHTS,
        &|_| {},
    )
    .expect("import the demo mix");
    let rows = library.lock().unwrap().list_sessions().unwrap();
    (rows, report, set, sources)
}

/// A few weeks of analysed practice (free mixes and drills over three track pairs) in
/// `lib`, ending at `now`, for the Coach progress dashboard and library filters.
pub fn seed_coach_history(lib: &Library, now: i64) {
    use wheelsync_coach::Axis;
    use wheelsync_library::{AxisScoreRow, TransitionRow};
    let pairs = [
        (1, "Tidal – Orsa", 2, "Night Drive – Kiko"),
        (2, "Night Drive – Kiko", 3, "Glasshouse – Mera"),
        (3, "Glasshouse – Mera", 4, "Low Sun – Arro"),
    ];
    // (days ago, kind, base score, phrase penalty)
    let plan: [(i64, &str, f32, f32); 10] = [
        (20, "free", 52.0, 30.0),
        (18, "guided", 58.0, 28.0),
        (17, "free", 61.0, 25.0),
        (12, "loop", 66.0, 22.0),
        (11, "loop", 70.0, 18.0),
        (6, "tempo_ladder", 72.0, 20.0),
        (3, "free", 76.0, 15.0),
        (2, "blind", 74.0, 14.0),
        (1, "free", 80.0, 12.0),
        (0, "loop", 84.0, 10.0),
    ];
    for (n, (ago, kind, base, phrase_pen)) in plan.into_iter().enumerate() {
        let Ok(id) = lib.create_session_kind(
            Path::new(&format!("/tmp/wheelsync-demo/history-{n}")),
            48_000,
            16,
            kind,
            None,
        ) else {
            continue;
        };
        let _ = lib.set_session_started_at(id, now - ago * 86_400 - 3_600);
        let _ = lib.finish_session_recording(id, 300.0 + 30.0 * n as f64);
        let trans: Vec<TransitionRow> = (0..3)
            .map(|i| {
                let (a, la, b, lb) = pairs[(n + i) % pairs.len()];
                let wob = ((n * 7 + i * 3) % 9) as f32 - 4.0;
                let scores = [
                    (Axis::DeadAir, (base + 18.0 + wob).min(100.0)),
                    (Axis::GainMatch, (base + 8.0 - wob).min(100.0)),
                    (Axis::Clipping, (base + 20.0).min(100.0)),
                    (Axis::BeatDrift, (base + wob).min(100.0)),
                    (Axis::PhraseAlignment, (base + 5.0 - phrase_pen).max(0.0)),
                ];
                let overall = scores.iter().map(|s| s.1).sum::<f32>() / 5.0;
                TransitionRow {
                    idx: i as u32,
                    start_s: 60.0 + 90.0 * i as f64,
                    end_s: 84.0 + 90.0 * i as f64,
                    crossover_s: 72.0 + 90.0 * i as f64,
                    from_deck: (i % 2) as u8,
                    to_deck: ((i + 1) % 2) as u8,
                    from_track_id: Some(a),
                    to_track_id: Some(b),
                    overall_score: Some(overall),
                    details_json: serde_json::json!({"from_label": la, "to_label": lb, "blend": true, "mixed_by": "human"}).to_string(),
                    scores: scores
                        .iter()
                        .map(|(ax, sc)| AxisScoreRow {
                            axis: ax.key().into(),
                            score: Some(*sc),
                            details_json: serde_json::json!({"fault": *sc < 60.0, "headline": "", "findings": [], "tips": [], "metrics": {}}).to_string(),
                        })
                        .collect(),
                }
            })
            .collect();
        let overall =
            trans.iter().filter_map(|t| t.overall_score).sum::<f32>() / trans.len() as f32;
        let _ = lib.store_session_report(
            id,
            wheelsync_coach::SCORING_VERSION,
            Some(overall),
            "{}",
            &trans,
        );
        // Each session practised a course lesson: grade it like the app does.
        let lesson = match kind {
            "guided" => "beatmatching.first_mix",
            "loop" => "beatmatching.start_on_the_beat",
            "tempo_ladder" => "beatmatching.tempo_ladder",
            "blind" => "beatmatching.blind_match",
            _ => "eq_mixing.gain_staging",
        };
        let _ = lib.set_session_lesson(id, Some(lesson));
        if let Ok(Some(row)) = lib.get_session(id)
            && let Ok(report) = wheelsync_coach::load_report(lib, &row)
        {
            let _ = wheelsync_coach::curriculum::record(lib, &row, &report);
        }
    }
    for read in [
        "beatmatching.hear_the_flam",
        "beatmatching.headphone_cueing",
        "phrasing.count_the_bar",
    ] {
        let _ = lib.mark_lesson_done(read);
    }
}
