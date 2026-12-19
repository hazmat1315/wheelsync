//! Headless end-to-end test: real engine (null output), real SQLite library, real
//! WebSocket server on localhost, and a client speaking the binary protocol.

use futures_util::{SinkExt, StreamExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as Ws;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use wheelsync_audio::AudioBuffer;
use wheelsync_audio::decode::write_wav_pcm16;
use wheelsync_audio::engine::Engine;
use wheelsync_audio::output::NullOutput;
use wheelsync_core::protocol::*;
use wheelsync_core::*;
use wheelsync_library::youtube::watch_url;
use wheelsync_library::*;
use wheelsync_link::services::{AnalysisQueue, HotCueSaver};
use wheelsync_link::{LinkConfig, LinkContext, LinkServer};

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PIN: &str = "424242";
const TIMEOUT: Duration = Duration::from_secs(10);

fn click_wav(path: &Path, bpm: f64, seconds: f64) {
    let sr = 44_100u32;
    let frames = (seconds * sr as f64) as usize;
    let mut samples = vec![0.0f32; frames * 2];
    let beat = (60.0 / bpm * sr as f64) as usize;
    for start in (0..frames).step_by(beat) {
        for i in 0..2000.min(frames - start) {
            let v = (-(i as f32) / 400.0).exp() * (i as f32 * 0.05).sin() * 0.8;
            samples[(start + i) * 2] = v;
            samples[(start + i) * 2 + 1] = v;
        }
    }
    write_wav_pcm16(
        path,
        &AudioBuffer {
            sample_rate: sr,
            samples,
        },
    )
    .unwrap();
}

/// C major triad in the octave above middle C, each note at amplitude [`CHORD_AMP`].
const CHORD_HZ: [f64; 3] = [523.251, 659.255, 783.991];
const CHORD_AMP: f64 = 0.2;

fn chord_wav(path: &Path, seconds: f64) {
    let sr = 44_100u32;
    let samples = (0..(seconds * sr as f64) as usize)
        .flat_map(|i| {
            let t = i as f64 / sr as f64;
            let v: f64 = CHORD_HZ
                .iter()
                .map(|f| CHORD_AMP * (std::f64::consts::TAU * f * t).sin())
                .sum();
            [v as f32, v as f32]
        })
        .collect();
    write_wav_pcm16(
        path,
        &AudioBuffer {
            sample_rate: sr,
            samples,
        },
    )
    .unwrap();
}

/// Fake YouTube: search returns canned hits; download writes a WAV.
struct FakeYt;

impl YouTubeBackend for FakeYt {
    fn search(&self, query: &str, _limit: usize) -> Result<Vec<YtSearchResult>, YtError> {
        Ok(vec![YtSearchResult {
            video_id: "aaaaaaaaaaa".into(),
            url: watch_url("aaaaaaaaaaa"),
            title: format!("{query} result"),
            uploader: "Channel".into(),
            duration_s: Some(5),
        }])
    }
    fn metadata(&self, _url: &str) -> Result<YtMetadata, YtError> {
        unimplemented!("not used")
    }
    fn download(
        &self,
        url: &str,
        dest: &Path,
        progress: &mut dyn FnMut(DownloadEvent),
    ) -> Result<Downloaded, YtError> {
        let id = youtube::parse_video_id(url).unwrap();
        for p in [10.0, 60.0, 100.0] {
            progress(DownloadEvent::Progress {
                percent: p,
                downloaded_bytes: None,
                total_bytes: None,
            });
        }
        progress(DownloadEvent::Converting);
        let path = dest.join(format!("{id}.wav"));
        click_wav(&path, 120.0, 12.0);
        Ok(Downloaded {
            path,
            meta: YtMetadata {
                video_id: id.clone(),
                title: "Fake Artist - Fake Song (Official Audio)".into(),
                uploader: "Fake Artist".into(),
                duration_s: Some(12.0),
                url: watch_url(&id),
                ..Default::default()
            },
        })
    }
}

struct Harness {
    server: LinkServer,
    engine: wheelsync_audio::EngineHandle,
    _audio: NullOutput,
    track_id: u64,
    chord_id: u64,
    library: Arc<Mutex<Library>>,
    _saver: HotCueSaver,
    dir: tempfile::TempDir,
}

async fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("click.wav");
    click_wav(&wav, 128.0, 12.0);
    let lib = Library::open(&dir.path().join("lib.sqlite")).unwrap();
    let track_id = lib
        .add_track(&NewTrack {
            title: "Click Track".into(),
            artist: "Test".into(),
            duration_ms: 12_000,
            bpm: None,
            key: None,
            path: wav,
            source: TrackSource::Local,
            source_id: None,
        })
        .unwrap() as u64;
    let wav = dir.path().join("chord.wav");
    chord_wav(&wav, 30.0);
    let chord_id = lib
        .add_track(&NewTrack {
            title: "Chord".into(),
            artist: "Test".into(),
            duration_ms: 30_000,
            bpm: None,
            key: None,
            path: wav,
            source: TrackSource::Local,
            source_id: None,
        })
        .unwrap() as u64;
    let library = Arc::new(Mutex::new(lib));
    let (engine, handle) = Engine::new(48_000);
    let audio = NullOutput::start(engine, 256);
    let cfg = LinkConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        server_name: "Test Desk".into(),
        mdns: false,
        fixed_pin: Some(PIN.into()),
        pairing_file: Some(dir.path().join("pairings.json")),
        // This test client doesn't run a 1 Hz ping task; heartbeat expiry is covered by
        // `silent_client_times_out_and_lockout_after_wrong_pins`.
        heartbeat_timeout: Duration::from_secs(120),
        ..Default::default()
    };
    let ctx = LinkContext {
        engine: handle.clone(),
        library: library.clone(),
        youtube: Arc::new(FakeYt),
        music_dir: dir.path().join("music"),
    };
    let server = LinkServer::start(cfg, ctx).await.unwrap();
    Harness {
        server,
        _saver: HotCueSaver::start(handle.clone(), library.clone()),
        engine: handle,
        _audio: audio,
        track_id,
        chord_id,
        library,
        dir,
    }
}

async fn connect(h: &Harness) -> Client {
    connect_async(format!("ws://{}/", h.server.local_addr()))
        .await
        .unwrap()
        .0
}

async fn send(c: &mut Client, seq: u32, m: Message) {
    c.send(Ws::binary(encode(seq, &m).unwrap())).await.unwrap();
}

/// Receive frames until `pred` returns Some, failing after TIMEOUT.
async fn until<T>(c: &mut Client, mut pred: impl FnMut(&Message) -> Option<T>) -> T {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            match c
                .next()
                .await
                .expect("connection closed")
                .expect("ws error")
            {
                Ws::Binary(b) => {
                    let f = decode(&b).expect("server sent undecodable frame");
                    if std::env::var("WS_TRACE").is_ok() {
                        eprintln!("<- {:?}", f.msg);
                    }
                    if let Some(t) = pred(&f.msg) {
                        return t;
                    }
                }
                Ws::Close(_) => panic!("server closed connection"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for message")
}

fn hello(client_id: u8, token: &str) -> Message {
    Message::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        client_id: [client_id; 16],
        device_name: "Test iPad".into(),
        app_version: "test".into(),
        pairing_token: token.into(),
    })
}

/// Pair a fresh client and return (client, token).
async fn pair(h: &Harness, client_id: u8) -> (Client, String) {
    let mut c = connect(h).await;
    send(&mut c, 1, hello(client_id, "")).await;
    let status = until(&mut c, |m| match m {
        Message::HelloAck(a) => Some(a.status),
        _ => None,
    })
    .await;
    assert_eq!(status, HelloStatus::PinRequired);
    send(&mut c, 2, Message::PairPin { pin: PIN.into() }).await;
    let token = until(&mut c, |m| match m {
        Message::PairResult {
            success: true,
            token,
            ..
        } => Some(token.clone()),
        Message::PairResult { success: false, .. } => panic!("pairing rejected"),
        _ => None,
    })
    .await;
    (c, token)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_session_controls_the_engine() {
    let h = start().await;

    // --- Pairing: wrong PIN, then right PIN; desktop status shows the PIN meanwhile.
    let mut c = connect(&h).await;
    send(&mut c, 1, hello(1, "")).await;
    until(&mut c, |m| {
        matches!(m, Message::HelloAck(a) if a.status == HelloStatus::PinRequired).then_some(())
    })
    .await;
    // Controls are refused before pairing.
    send(
        &mut c,
        2,
        Message::Control(ControlEvent::Crossfader { position: 1.0 }),
    )
    .await;
    let (code, ref_seq) = until(&mut c, |m| match m {
        Message::Error { code, ref_seq, .. } => Some((*code, *ref_seq)),
        _ => None,
    })
    .await;
    assert_eq!((code, ref_seq), (ErrorCode::NotPaired, 2));
    assert_eq!(
        h.server.status_handle().status().pin_to_display.as_deref(),
        Some(PIN)
    );
    send(
        &mut c,
        3,
        Message::PairPin {
            pin: "000000".into(),
        },
    )
    .await;
    let remaining = until(&mut c, |m| match m {
        Message::PairResult {
            success: false,
            attempts_remaining,
            ..
        } => Some(*attempts_remaining),
        _ => None,
    })
    .await;
    assert_eq!(remaining, 4);
    send(&mut c, 4, Message::PairPin { pin: PIN.into() }).await;
    let token = until(&mut c, |m| match m {
        Message::PairResult {
            success: true,
            token,
            ..
        } => Some(token.clone()),
        _ => None,
    })
    .await;
    assert_eq!(token.len(), 32);

    // --- Initial state push after pairing.
    until(&mut c, |m| {
        matches!(m, Message::MixerState(_)).then_some(())
    })
    .await;

    // --- Heartbeat.
    send(
        &mut c,
        5,
        Message::Ping {
            client_time_us: 777,
        },
    )
    .await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Pong {
                client_time_us: 777,
                ..
            }
        )
        .then_some(())
    })
    .await;

    // --- Library browse.
    send(
        &mut c,
        6,
        Message::LibraryQuery {
            request_id: 11,
            query: "click".into(),
            offset: 0,
            limit: 0,
        },
    )
    .await;
    let tracks = until(&mut c, |m| match m {
        Message::LibraryResults {
            request_id: 11,
            tracks,
            total,
            ..
        } => {
            assert_eq!(*total, 1);
            Some(tracks.clone())
        }
        _ => None,
    })
    .await;
    assert_eq!(tracks[0].id, h.track_id);
    assert_eq!(tracks[0].title, "Click Track");

    // --- Load onto deck A: DeckState and TrackInfo follow, BPM is analysed.
    send(
        &mut c,
        7,
        Message::LoadTrack {
            deck: DeckId::A,
            track_id: h.track_id,
        },
    )
    .await;
    let ds = until(&mut c, |m| match m {
        Message::DeckState(s) if s.deck == DeckId::A && s.track_id == Some(h.track_id) => Some(*s),
        Message::Error { message, .. } => panic!("load failed: {message}"),
        _ => None,
    })
    .await;
    let bpm = ds.original_bpm.expect("bpm analysed");
    assert!((bpm - 128.0).abs() < 0.5, "bpm {bpm}");
    assert!((ds.duration_s - 12.0).abs() < 0.01);
    until(&mut c, |m| match m {
        Message::TrackInfo {
            deck: DeckId::A,
            track: Some(t),
            ..
        } => {
            assert_eq!(t.title, "Click Track");
            Some(())
        }
        _ => None,
    })
    .await;

    // --- Transport + mixer controls are reflected by the engine and echoed back.
    send(
        &mut c,
        8,
        Message::Control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        }),
    )
    .await;
    send(
        &mut c,
        9,
        Message::Control(ControlEvent::Crossfader { position: -0.5 }),
    )
    .await;
    send(
        &mut c,
        10,
        Message::Control(ControlEvent::Eq {
            deck: DeckId::A,
            band: EqBand::Low,
            gain_db: -26.0,
        }),
    )
    .await;
    send(
        &mut c,
        11,
        Message::Control(ControlEvent::Pitch {
            deck: DeckId::A,
            position: 0.5,
            range_pct: 8,
        }),
    )
    .await;
    // Position updates and the mixer echo may arrive in any order.
    let (mut pos, mut mixer_ok) = (None, false);
    until(&mut c, |m| {
        match m {
            Message::DeckPosition {
                deck: DeckId::A,
                playing: true,
                position_s,
                effective_tempo,
                ..
            } if *position_s > 0.2 => {
                assert!((effective_tempo - 1.04).abs() < 1e-4);
                pos = Some(*position_s);
            }
            Message::MixerState(ms)
                if ms.crossfader == -0.5 && ms.channels[0].eq_db[0] == -26.0 =>
            {
                mixer_ok = true
            }
            _ => {}
        }
        (pos.is_some() && mixer_ok).then_some(())
    })
    .await;
    assert!(pos.unwrap() < 5.0);
    let snap = h.engine.snapshot();
    assert!(snap.decks[0].playing);
    assert_eq!(snap.mixer.crossfader, -0.5);
    // Meters are per-block peaks and the click track is mostly silence: watch ≥1 beat.
    let mut peak = 0.0f32;
    for _ in 0..60 {
        peak = peak.max(h.engine.snapshot().meters.master_l);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(peak > 0.01, "audio is flowing (peak {peak})");

    // --- Hot cue + loop.
    send(
        &mut c,
        12,
        Message::Control(ControlEvent::HotCue {
            deck: DeckId::A,
            index: 2,
            action: HotCueAction::Set,
        }),
    )
    .await;
    send(
        &mut c,
        13,
        Message::Control(ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::AutoBeat,
            beats: 4.0,
        }),
    )
    .await;
    until(&mut c, |m| match m {
        Message::DeckState(s)
            if s.deck == DeckId::A && s.hot_cues[2].is_some() && s.loop_active =>
        {
            Some(())
        }
        _ => None,
    })
    .await;

    // --- Waveforms for the loaded track.
    send(
        &mut c,
        14,
        Message::WaveformRequest {
            request_id: 21,
            track_id: h.track_id,
            kind: WaveformKind::Overview,
            start_bin: 0,
            bin_count: 0,
        },
    )
    .await;
    let (n, total) = until(&mut c, |m| match m {
        Message::WaveformData {
            request_id: 21,
            bins,
            total_bins,
            ..
        } => Some((bins.len(), *total_bins)),
        _ => None,
    })
    .await;
    assert!(n > 0 && n as u32 == total && n <= 2048);
    send(
        &mut c,
        15,
        Message::WaveformRequest {
            request_id: 22,
            track_id: h.track_id,
            kind: WaveformKind::Detail,
            start_bin: 100,
            bin_count: 50,
        },
    )
    .await;
    until(&mut c, |m| match m {
        Message::WaveformData {
            request_id: 22,
            bins,
            start_bin: 100,
            samples_per_bin: 256,
            ..
        } if bins.len() == 50 => Some(()),
        _ => None,
    })
    .await;

    // --- A client that only takes Opus gets it, and can stop it again.
    for enable in [true, false] {
        let request = Message::CueStreamRequest {
            enable,
            codec: CueCodec::Opus,
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: 128,
            accept_codecs: 0,
            request_id: 0,
        };
        send(&mut c, 16, request).await;
        until(&mut c, |m| {
            matches!(m, Message::CueStreamConfig(cfg) if cfg.accepted == enable).then_some(())
        })
        .await;
    }

    // --- YouTube search + download through the (fake) backend.
    send(
        &mut c,
        17,
        Message::YouTubeSearch {
            request_id: 31,
            query: "techno".into(),
            limit: 5,
        },
    )
    .await;
    until(&mut c, |m| match m {
        Message::YouTubeResults {
            request_id: 31,
            results,
        } if results[0].title == "techno result" => Some(()),
        _ => None,
    })
    .await;
    send(
        &mut c,
        18,
        Message::YouTubeDownload {
            request_id: 32,
            url: "https://youtu.be/bbbbbbbbbbb".into(),
        },
    )
    .await;
    let mut states = vec![];
    let new_id = until(&mut c, |m| match m {
        Message::DownloadProgress {
            request_id: 32,
            state,
            track_id,
            message,
            ..
        } => {
            states.push(*state);
            match state {
                DownloadState::Done => Some(track_id.expect("track id on done")),
                DownloadState::Failed => panic!("download failed: {message}"),
                _ => None,
            }
        }
        _ => None,
    })
    .await;
    assert!(
        states.contains(&DownloadState::Downloading) && states.contains(&DownloadState::Converting)
    );
    send(
        &mut c,
        19,
        Message::LibraryQuery {
            request_id: 41,
            query: "fake song".into(),
            offset: 0,
            limit: 10,
        },
    )
    .await;
    until(&mut c, |m| match m {
        Message::LibraryResults {
            request_id: 41,
            tracks,
            ..
        } if tracks.len() == 1 => {
            assert_eq!(tracks[0].id, new_id);
            assert_eq!(tracks[0].artist, "Fake Artist");
            assert_eq!(tracks[0].source, TrackSource::YouTube);
            Some(())
        }
        _ => None,
    })
    .await;

    // --- Bad download URL is rejected up front.
    send(
        &mut c,
        23,
        Message::YouTubeDownload {
            request_id: 33,
            url: "https://example.com/x".into(),
        },
    )
    .await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Error {
                code: ErrorCode::OutOfRange,
                ref_seq: 23,
                ..
            }
        )
        .then_some(())
    })
    .await;

    // --- Errors: unknown track, server-only message from client; unknown type ignored.
    send(
        &mut c,
        20,
        Message::LoadTrack {
            deck: DeckId::B,
            track_id: 9999,
        },
    )
    .await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Error {
                code: ErrorCode::TrackNotFound,
                ref_seq: 20,
                ..
            }
        )
        .then_some(())
    })
    .await;
    c.send(Ws::binary(vec![0xEE, 0x7E, 0, 0, 21, 0, 0, 0, 1, 2, 3]))
        .await
        .unwrap();
    send(&mut c, 22, Message::Meters(Meters::default())).await;
    until(&mut c, |m| match m {
        Message::Error { code, ref_seq, .. } => {
            // The unknown 0x7EEE frame (seq 21) must have been ignored silently.
            assert_eq!((*code, *ref_seq), (ErrorCode::UnknownMessage, 22));
            Some(())
        }
        _ => None,
    })
    .await;

    // --- Reconnect with the token: accepted without PIN; old session is replaced.
    let mut c2 = connect(&h).await;
    send(&mut c2, 1, hello(1, &token)).await;
    until(&mut c2, |m| {
        matches!(m, Message::HelloAck(a) if a.status == HelloStatus::Accepted).then_some(())
    })
    .await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Goodbye {
                reason: GoodbyeReason::Replaced,
                ..
            }
        )
        .then_some(())
    })
    .await;
    // A wrong token for a different device still needs the PIN.
    let mut c3 = connect(&h).await;
    send(&mut c3, 1, hello(9, &token)).await;
    until(&mut c3, |m| {
        matches!(m, Message::HelloAck(a) if a.status == HelloStatus::PinRequired).then_some(())
    })
    .await;

    h.server.shutdown().await;
    until(&mut c2, |m| {
        matches!(
            m,
            Message::Goodbye {
                reason: GoodbyeReason::ServerShutdown,
                ..
            }
        )
        .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn version_mismatch_and_bad_first_frame_are_rejected() {
    let h = start().await;
    let mut c = connect(&h).await;
    let mut m = hello(2, "");
    if let Message::Hello(h) = &mut m {
        h.protocol_version = 99;
        h.min_protocol_version = 99;
    }
    send(&mut c, 1, m).await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Error {
                code: ErrorCode::IncompatibleVersion,
                ..
            }
        )
        .then_some(())
    })
    .await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Goodbye {
                reason: GoodbyeReason::ProtocolError,
                ..
            }
        )
        .then_some(())
    })
    .await;

    let mut c = connect(&h).await;
    send(&mut c, 1, Message::Ping { client_time_us: 1 }).await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Error {
                code: ErrorCode::Malformed,
                ..
            }
        )
        .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_client_times_out_and_lockout_after_wrong_pins() {
    let mut h = start().await;
    // Short heartbeat for this test: restart with a 300 ms timeout.
    h.server.shutdown().await;
    let (engine, handle) = Engine::new(48_000);
    let _audio = NullOutput::start(engine, 256);
    let cfg = LinkConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        mdns: false,
        fixed_pin: Some(PIN.into()),
        heartbeat_timeout: Duration::from_millis(300),
        ..Default::default()
    };
    let ctx = LinkContext {
        engine: handle,
        library: Arc::new(Mutex::new(Library::open_in_memory().unwrap())),
        youtube: Arc::new(FakeYt),
        music_dir: std::env::temp_dir(),
    };
    h.server = LinkServer::start(cfg, ctx).await.unwrap();

    let (mut c, _) = pair(&h, 3).await;
    until(&mut c, |m| {
        matches!(
            m,
            Message::Goodbye {
                reason: GoodbyeReason::Timeout,
                ..
            }
        )
        .then_some(())
    })
    .await;

    let mut c = connect(&h).await;
    send(&mut c, 1, hello(4, "")).await;
    for i in 0..5 {
        send(
            &mut c,
            2 + i,
            Message::PairPin {
                pin: "999999".into(),
            },
        )
        .await;
    }
    until(&mut c, |m| {
        matches!(
            m,
            Message::Error {
                code: ErrorCode::PairingLocked,
                ..
            }
        )
        .then_some(())
    })
    .await;
    h.server.shutdown().await;
}

/// Load a track on `deck` and wait until the engine reports it.
async fn load(c: &mut Client, seq: u32, deck: DeckId, track_id: u64) -> DeckState {
    send(c, seq, Message::LoadTrack { deck, track_id }).await;
    until(c, |m| match m {
        Message::DeckState(s) if s.deck == deck && s.track_id == Some(track_id) => Some(*s),
        Message::Error { message, .. } => panic!("load failed: {message}"),
        _ => None,
    })
    .await
}

async fn control(c: &mut Client, seq: u32, ev: ControlEvent) {
    send(c, seq, Message::Control(ev)).await;
}

async fn request_cue(
    c: &mut Client,
    seq: u32,
    codec: CueCodec,
    channels: u8,
    accept_codecs: u8,
) -> CueStreamConfig {
    let request = Message::CueStreamRequest {
        enable: true,
        codec,
        sample_rate: 48_000,
        channels,
        bitrate_kbps: 1536,
        accept_codecs,
        request_id: 0,
    };
    send(c, seq, request).await;
    until(c, |m| match m {
        Message::CueStreamConfig(cfg) => Some(cfg.clone()),
        Message::Error { message, .. } => panic!("cue request failed: {message}"),
        _ => None,
    })
    .await
}

/// Receive the first `count` CueAudio payloads of a stream, checking their headers.
async fn collect_packets(c: &mut Client, cfg: &CueStreamConfig, count: usize) -> Vec<Vec<u8>> {
    let mut packets = vec![];
    until(c, |m| {
        if let Message::CueAudio {
            stream_id,
            seq,
            pts_samples,
            payload,
        } = m
        {
            let next = packets.len() as u64;
            assert_eq!(*stream_id, cfg.stream_id);
            assert_eq!(*seq as u64, next, "no packet lost");
            assert_eq!(*pts_samples, next * cfg.frames_per_packet as u64);
            packets.push(payload.clone());
        }
        (packets.len() == count).then_some(())
    })
    .await;
    packets
}

/// The first `count` packets of a PCM stream.
async fn collect_cue(c: &mut Client, cfg: &CueStreamConfig, count: usize) -> Vec<u8> {
    let packets = collect_packets(c, cfg, count).await;
    let size = cfg.frames_per_packet as usize * cfg.channels as usize * 2;
    assert!(packets.iter().all(|p| p.len() == size));
    packets.concat()
}

/// Amplitude of the `hz` component of `x`.
fn amplitude(x: &[f64], hz: f64, rate: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, v) in x.iter().enumerate() {
        let (s, c) = (std::f64::consts::TAU * hz * i as f64 / rate).sin_cos();
        re += v * c;
        im += v * s;
    }
    2.0 * re.hypot(im) / x.len() as f64
}

/// Deck A (clicks) is on air; deck B (chord) is cued with the crossfader fully on A.
async fn play_a_and_cue_b(c: &mut Client, h: &Harness) {
    load(c, 10, DeckId::A, h.track_id).await;
    load(c, 11, DeckId::B, h.chord_id).await;
    control(c, 12, ControlEvent::Crossfader { position: -1.0 }).await;
    let cue_b = ControlEvent::HeadphoneCue {
        deck: DeckId::B,
        enabled: true,
    };
    control(c, 13, cue_b).await;
    for deck in DeckId::ALL {
        let action = TransportAction::Play;
        control(c, 14, ControlEvent::Transport { deck, action }).await;
    }
    until(c, |m| {
        matches!(m, Message::DeckPosition { deck: DeckId::B, position_s, .. } if *position_s > 0.1)
            .then_some(())
    })
    .await;
}

/// `left` (48 kHz) is deck B's chord and nothing else.
fn assert_is_chord(left: &[f64]) {
    for hz in CHORD_HZ {
        let a = amplitude(left, hz, 48_000.0);
        assert!((a - CHORD_AMP).abs() < 0.01, "{hz} Hz amplitude {a}");
    }
    let power = left.iter().map(|x| x * x).sum::<f64>() / left.len() as f64;
    let chord_power = 3.0 * CHORD_AMP * CHORD_AMP / 2.0;
    assert!((power / chord_power - 1.0).abs() < 0.02, "power {power}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pcm_cue_stream_carries_the_cued_deck() {
    let h = start().await;
    let (mut c, _) = pair(&h, 1).await;

    play_a_and_cue_b(&mut c, &h).await;

    let started = std::time::Instant::now();
    let cfg = request_cue(&mut c, 21, CueCodec::PcmS16, 2, 0).await;
    assert!(cfg.accepted, "{}", cfg.reason);
    assert_eq!(cfg.codec, CueCodec::PcmS16);
    assert_eq!((cfg.sample_rate, cfg.channels), (48_000, 2));
    assert_eq!((cfg.bitrate_kbps, cfg.frames_per_packet), (1536, 480));
    assert!(cfg.codec_config.is_empty() && cfg.stream_id != 0);

    // One second of audio is exactly rate × channels × 2 bytes and takes about a second.
    let pcm = collect_cue(&mut c, &cfg, 100).await;
    assert_eq!(pcm.len(), 48_000 * 2 * 2);
    let elapsed = started.elapsed().as_secs_f64();
    assert!((0.7..3.0).contains(&elapsed), "1 s took {elapsed} s");

    // It is deck B's chord at the declared rate, and nothing of deck A.
    let left: Vec<f64> = pcm
        .as_chunks::<4>()
        .0
        .iter()
        .map(|f| i16::from_le_bytes([f[0], f[1]]) as f64 / 32767.0)
        .collect();
    assert_is_chord(&left);

    // Another request replaces the stream. Mono works too.
    let mono = request_cue(&mut c, 22, CueCodec::PcmS16, 1, 0).await;
    assert!(mono.accepted && mono.stream_id != cfg.stream_id);
    assert_eq!((mono.channels, mono.bitrate_kbps), (1, 768));
    let pcm = collect_cue(&mut c, &mono, 10).await;
    assert!(pcm.iter().any(|b| *b != 0));

    // Stop: confirmed, and no audio follows.
    let stop = Message::CueStreamRequest {
        enable: false,
        codec: CueCodec::PcmS16,
        sample_rate: 48_000,
        channels: 2,
        bitrate_kbps: 0,
        accept_codecs: 0,
        request_id: 0,
    };
    send(&mut c, 23, stop).await;
    until(&mut c, |m| {
        matches!(m, Message::CueStreamConfig(cfg) if !cfg.accepted).then_some(())
    })
    .await;
    let mut positions = 0;
    until(&mut c, |m| {
        assert!(!matches!(m, Message::CueAudio { .. }), "audio after stop");
        positions += matches!(m, Message::DeckPosition { .. }) as u32;
        (positions == 10).then_some(())
    })
    .await;
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opus_cue_stream_decodes_to_the_cued_deck() {
    let h = start().await;
    let (mut c, _) = pair(&h, 1).await;
    play_a_and_cue_b(&mut c, &h).await;

    let pcm_bit = CueCodec::PcmS16.accept_bit();
    let cfg = request_cue(&mut c, 20, CueCodec::Opus, 2, pcm_bit).await;
    assert!(cfg.accepted, "{}", cfg.reason);
    assert_eq!(cfg.codec, CueCodec::Opus, "preferred over PCM");
    assert_eq!((cfg.sample_rate, cfg.channels), (48_000, 2));
    assert_eq!(cfg.frames_per_packet, 480);
    assert_eq!(cfg.bitrate_kbps, 256, "clamped to the codec's range");
    let head = &cfg.codec_config;
    assert_eq!((head.len(), &head[..10]), (19, &b"OpusHead\x01\x02"[..]));
    let pre_skip = u16::from_le_bytes([head[10], head[11]]) as usize;

    // One second, plus the encoder's delay and 100 ms for the codec to settle.
    let packets = collect_packets(&mut c, &cfg, 120).await;
    let bytes: usize = packets.iter().map(Vec::len).sum();
    assert!(bytes < 120 * 480, "compressed at least 4:1, got {bytes}");
    let mut decoder = opus::Decoder::new(cfg.sample_rate, opus::Channels::Stereo).unwrap();
    let mut left = vec![];
    for p in &packets {
        let mut pcm = [0.0f32; 960];
        assert_eq!(decoder.decode_float(p, &mut pcm, false).unwrap(), 480);
        left.extend(pcm.as_chunks::<2>().0.iter().map(|f| f[0] as f64));
    }
    assert_is_chord(&left[pre_skip + 4800..][..48_000]);

    // Switching back to PCM works on the same connection.
    let pcm = request_cue(&mut c, 21, CueCodec::PcmS16, 2, 0).await;
    assert!(pcm.accepted && pcm.codec == CueCodec::PcmS16);
    assert!(pcm.stream_id != cfg.stream_id);
    collect_cue(&mut c, &pcm, 5).await;
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_cues_grid_and_key_are_stored_and_reloaded() {
    let h = start().await;
    let (mut c, _) = pair(&h, 1).await;
    let first = load(&mut c, 10, DeckId::A, h.chord_id).await;
    assert_eq!(first.key.map(|k| k.camelot()).as_deref(), Some("8B"));
    assert_eq!(first.hot_cues, [None; NUM_HOT_CUES]);

    let hot_cue = |index, action| ControlEvent::HotCue {
        deck: DeckId::A,
        index,
        action,
    };
    for (index, position_s) in [(2, 3.0), (7, 12.5), (4, 20.0)] {
        let deck = DeckId::A;
        control(&mut c, 11, ControlEvent::Seek { deck, position_s }).await;
        control(&mut c, 12, hot_cue(index, HotCueAction::Set)).await;
    }
    control(&mut c, 13, hot_cue(4, HotCueAction::Clear)).await;
    until(&mut c, |m| match m {
        Message::DeckState(s) => (s.hot_cues[7].is_some() && s.hot_cues[4].is_none()).then_some(()),
        _ => None,
    })
    .await;

    // Loading right away on the other deck already sees the cues, grid and key.
    let mut want = [None; NUM_HOT_CUES];
    (want[2], want[7]) = (Some(3.0), Some(12.5));
    let again = load(&mut c, 14, DeckId::B, h.chord_id).await;
    assert_eq!(again.hot_cues, want);
    assert_eq!(
        (again.original_bpm, again.beat_offset_s, again.key),
        (first.original_bpm, first.beat_offset_s, first.key)
    );

    // The stored grid is what gets used, not a new analysis.
    let edited = TrackAnalysis {
        bpm: Some(93.0),
        beat_offset_s: 0.456,
        key: MusicalKey::parse_camelot("2A"),
        start_offset_s: Some(0.0),
    };
    let id = h.chord_id as i64;
    h.library
        .lock()
        .unwrap()
        .update_analysis(id, &edited)
        .unwrap();
    send(
        &mut c,
        15,
        Message::LoadTrack {
            deck: DeckId::A,
            track_id: h.chord_id,
        },
    )
    .await;
    until(&mut c, |m| match m {
        Message::DeckState(s) if s.deck == DeckId::A && s.original_bpm == Some(93.0) => {
            assert_eq!((s.beat_offset_s, s.key), (0.456, edited.key));
            assert_eq!(s.hot_cues, want);
            Some(())
        }
        _ => None,
    })
    .await;

    // A fresh connection (as after an app restart) finds everything on disk.
    let lib = Library::open(&h.dir.path().join("lib.sqlite")).unwrap();
    assert_eq!(lib.hot_cues(id).unwrap(), want);
    assert_eq!(lib.get_track(id).unwrap().unwrap().analysis, Some(edited));
    h.server.shutdown().await;
}

/// Poll the library until `id` is no longer waiting for analysis.
async fn analysed(library: &Mutex<Library>, id: u64) -> Track {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let t = library.lock().unwrap().get_track(id as i64).unwrap();
            let t = t.expect("track exists");
            if t.analysis_status != AnalysisStatus::Pending {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("track was not analysed")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_are_analysed_in_the_background() {
    let h = start().await;
    let (mut c, _) = pair(&h, 1).await;
    let url = "https://youtu.be/bbbbbbbbbbb".into();
    let download = Message::YouTubeDownload { request_id: 5, url };
    send(&mut c, 10, download).await;
    let id = until(&mut c, |m| match m {
        Message::DownloadProgress {
            state: DownloadState::Done,
            track_id,
            ..
        } => *track_id,
        _ => None,
    })
    .await;
    // The download is reported without waiting for the analysis: nothing has run yet.
    let waiting = h.library.lock().unwrap().get_track(id as i64).unwrap();
    let waiting = waiting.unwrap();
    assert_eq!(waiting.analysis_status, AnalysisStatus::Pending);
    assert_eq!(waiting.bpm, None);

    let _queue = AnalysisQueue::start(h.library.clone());
    let t = analysed(&h.library, id).await;
    assert_eq!(t.analysis_status, AnalysisStatus::Done);
    let bpm = t.bpm.expect("bpm found");
    assert!((bpm - 120.0).abs() < 1.0, "bpm {bpm}");
    // Tracks that were already waiting (say, from before a restart) get their turn too.
    let chord = analysed(&h.library, h.chord_id).await;
    assert_eq!(chord.key.map(|k| k.camelot()).as_deref(), Some("8B"));

    // Controllers see the stored values without loading the track.
    let query = Message::LibraryQuery {
        request_id: 6,
        query: "fake song".into(),
        offset: 0,
        limit: 10,
    };
    send(&mut c, 11, query).await;
    let listed = until(&mut c, |m| match m {
        Message::LibraryResults { tracks, .. } if tracks.len() == 1 => Some(tracks[0].bpm),
        _ => None,
    })
    .await;
    assert_eq!(listed, Some(bpm));
    h.server.shutdown().await;
}

/// Wait for the next ControlRole.
async fn role(c: &mut Client) -> (ControlRole, String) {
    until(c, |m| match m {
        Message::ControlRole { role, controller } => Some((*role, controller.clone())),
        _ => None,
    })
    .await
}

/// Wait for the error that answers frame `seq`.
async fn refusal(c: &mut Client, seq: u32) -> ErrorCode {
    until(c, |m| match m {
        Message::Error { code, ref_seq, .. } if *ref_seq == seq => Some(*code),
        _ => None,
    })
    .await
}

/// Pair a device called `name`.
async fn pair_named(h: &Harness, client_id: u8, name: &str) -> (Client, String) {
    let mut c = connect(h).await;
    send(&mut c, 1, named_hello(client_id, name, "")).await;
    send(&mut c, 2, Message::PairPin { pin: PIN.into() }).await;
    let token = until(&mut c, |m| match m {
        Message::PairResult { token, .. } => Some(token.clone()),
        _ => None,
    })
    .await;
    (c, token)
}

fn named_hello(client_id: u8, name: &str, token: &str) -> Message {
    let mut m = hello(client_id, token);
    if let Message::Hello(h) = &mut m {
        h.device_name = name.into();
    }
    m
}

/// Returns once the engine has applied every control sent before.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_active_controller_changes_anything() {
    use ControlRole::{Active, Viewer};
    let h = start().await;
    let status = h.server.status_handle();

    // The first iPad gets control, the second one is told that it is watching.
    let (mut a, token_a) = pair_named(&h, 1, "A").await;
    assert_eq!(role(&mut a).await, (Active, "A".into()));
    let (mut b, _) = pair_named(&h, 2, "B").await;
    assert_eq!(role(&mut b).await, (Viewer, "A".into()));
    assert_eq!(status.status().active_device(), Some("A"));
    assert_eq!(status.status().viewers(), ["B"]);

    load(&mut a, 10, DeckId::A, h.track_id).await;
    control(&mut a, 11, ControlEvent::Crossfader { position: -0.5 }).await;
    settle().await;
    let before = h.engine.snapshot();
    assert_eq!(before.mixer.crossfader, -0.5);

    // Every kind of change is refused and leaves the engine and the library alone.
    let deck = DeckId::A;
    let changes = [
        Message::Control(ControlEvent::Crossfader { position: 1.0 }),
        Message::Control(ControlEvent::Transport {
            deck,
            action: TransportAction::Play,
        }),
        Message::Control(ControlEvent::JogTouch {
            deck,
            touched: true,
        }),
        Message::Control(ControlEvent::HotCue {
            deck,
            index: 0,
            action: HotCueAction::Set,
        }),
        Message::Control(ControlEvent::HeadphoneCue {
            deck,
            enabled: true,
        }),
        Message::LoadTrack {
            deck: DeckId::B,
            track_id: h.chord_id,
        },
        Message::YouTubeDownload {
            request_id: 1,
            url: watch_url("aaaaaaaaaaa"),
        },
    ];
    for (i, m) in changes.into_iter().enumerate() {
        let seq = 20 + i as u32;
        send(&mut b, seq, m).await;
        assert_eq!(refusal(&mut b, seq).await, ErrorCode::NotActive);
    }
    settle().await;
    let after = h.engine.snapshot();
    assert_eq!(after.decks, before.decks);
    assert_eq!(after.mixer, before.mixer);
    assert_eq!(h.library.lock().unwrap().search("", 0, 10).unwrap().1, 2);

    // Watching includes browsing, waveforms and live state.
    let query = Message::LibraryQuery {
        request_id: 5,
        query: String::new(),
        offset: 0,
        limit: 0,
    };
    send(&mut b, 30, query).await;
    until(&mut b, |m| {
        matches!(m, Message::LibraryResults { total: 2, .. }).then_some(())
    })
    .await;
    control(&mut a, 12, ControlEvent::Crossfader { position: 0.25 }).await;
    until(&mut b, |m| {
        matches!(m, Message::MixerState(s) if s.crossfader == 0.25).then_some(())
    })
    .await;

    // A is holding a record when B takes over: the record must not stay stuck.
    let grab = ControlEvent::JogTouch {
        deck,
        touched: true,
    };
    control(&mut a, 13, grab).await;
    settle().await;
    assert!(h.engine.snapshot().decks[0].jog_touched);
    send(&mut b, 31, Message::TakeControl).await;
    assert_eq!(role(&mut b).await, (Active, "B".into()));
    assert_eq!(role(&mut a).await, (Viewer, "B".into()));
    assert_eq!(status.status().active_device(), Some("B"));
    assert_eq!(status.status().viewers(), ["A"]);
    settle().await;
    assert!(!h.engine.snapshot().decks[0].jog_touched);

    control(&mut b, 32, ControlEvent::Crossfader { position: 1.0 }).await;
    control(&mut a, 14, ControlEvent::Crossfader { position: -1.0 }).await;
    assert_eq!(refusal(&mut a, 14).await, ErrorCode::NotActive);
    settle().await;
    assert_eq!(h.engine.snapshot().mixer.crossfader, 1.0);

    // Taking control twice is harmless, and answered.
    send(&mut b, 33, Message::TakeControl).await;
    assert_eq!(role(&mut b).await, (Active, "B".into()));

    // A reconnecting viewer stays a viewer.
    drop(a);
    let mut a = connect(&h).await;
    send(&mut a, 1, named_hello(1, "A", &token_a)).await;
    assert_eq!(role(&mut a).await, (Viewer, "B".into()));
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_is_kept_for_a_device_that_drops_out() {
    use ControlRole::{Active, Viewer};
    let h = start().await;
    let (mut a, token_a) = pair_named(&h, 1, "A").await;
    assert_eq!(role(&mut a).await, (Active, "A".into()));
    let (mut b, token_b) = pair_named(&h, 2, "B").await;
    assert_eq!(role(&mut b).await, (Viewer, "A".into()));

    // A goes: B is told that nobody is in control, but doesn't get it unasked.
    drop(a);
    assert_eq!(role(&mut b).await, (Viewer, String::new()));
    control(&mut b, 10, ControlEvent::Crossfader { position: 1.0 }).await;
    assert_eq!(refusal(&mut b, 10).await, ErrorCode::NotActive);

    let mut a = connect(&h).await;
    send(&mut a, 1, named_hello(1, "A", &token_a)).await;
    assert_eq!(role(&mut a).await, (Active, "A".into()));
    assert_eq!(role(&mut b).await, (Viewer, "A".into()));

    // A device that has the desktop to itself gets control.
    drop(a);
    assert_eq!(role(&mut b).await, (Viewer, String::new()));
    drop(b);
    while !h.server.status_handle().status().clients.is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut b = connect(&h).await;
    send(&mut b, 1, named_hello(2, "B", &token_b)).await;
    assert_eq!(role(&mut b).await, (Active, "B".into()));

    // An unpaired device can't take it.
    let mut c = connect(&h).await;
    send(&mut c, 1, hello(3, "")).await;
    send(&mut c, 2, Message::TakeControl).await;
    assert_eq!(refusal(&mut c, 2).await, ErrorCode::NotPaired);
    assert_eq!(h.server.status_handle().status().active_device(), Some("B"));
    h.server.shutdown().await;
}

/// Switching the headphone stream on, off and on again quickly: each answer names its request,
/// so "off" can't be mistaken for the desktop turning "on" down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cue_stream_answers_name_their_request() {
    let h = start().await;
    let (mut c, _) = pair(&h, 1).await;
    for (request_id, enable) in [(7, true), (8, false), (9, true)] {
        let request = Message::CueStreamRequest {
            enable,
            codec: CueCodec::PcmS16,
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: 0,
            accept_codecs: 0,
            request_id,
        };
        send(&mut c, request_id, request).await;
    }
    let mut answers = vec![];
    until(&mut c, |m| {
        if let Message::CueStreamConfig(cfg) = m {
            answers.push((cfg.request_id, cfg.accepted));
        }
        (answers.len() == 3).then_some(())
    })
    .await;
    assert_eq!(answers, [(7, true), (8, false), (9, true)]);
    h.server.shutdown().await;
}

/// Left channel of the next `count` PCM packets of `cfg`'s stream, after skipping `skip`.
async fn next_pcm(c: &mut Client, cfg: &CueStreamConfig, skip: usize, count: usize) -> Vec<f64> {
    let mut seen = 0;
    let mut left = vec![];
    until(c, |m| {
        if let Message::CueAudio {
            stream_id, payload, ..
        } = m
        {
            assert_eq!(*stream_id, cfg.stream_id);
            seen += 1;
            if seen > skip {
                left.extend(
                    payload
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|f| i16::from_le_bytes([f[0], f[1]]) as f64 / 32767.0),
                );
            }
        }
        (seen == skip + count).then_some(())
    })
    .await;
    left
}

async fn mixer_cue(c: &mut Client, deck: DeckId, cued: bool) {
    until(c, |m| match m {
        Message::MixerState(s) if s.channels[deck.index()].cue == cued => Some(()),
        _ => None,
    })
    .await;
}

/// The owner's order (bug session M): the iPad's headphone stream is already running, deck A is
/// on air, and then the channel's headphone button is tapped. The stream must switch from
/// silence to deck B within a few packets, and back to silence when the button is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cueing_a_deck_while_streaming_brings_it_into_the_headphones() {
    let h = start().await;
    let (mut c, _) = pair(&h, 1).await;
    load(&mut c, 10, DeckId::A, h.track_id).await;
    load(&mut c, 11, DeckId::B, h.chord_id).await;
    control(&mut c, 12, ControlEvent::Crossfader { position: -1.0 }).await;
    for deck in DeckId::ALL {
        let action = TransportAction::Play;
        control(&mut c, 13, ControlEvent::Transport { deck, action }).await;
    }

    let cfg = request_cue(&mut c, 20, CueCodec::PcmS16, 2, 0).await;
    assert!(cfg.accepted, "{}", cfg.reason);
    // Nothing is cued and the headphone mix is "cue only": exact silence, but packets flow.
    let before = next_pcm(&mut c, &cfg, 0, 20).await;
    assert!(before.iter().all(|x| *x == 0.0), "silence before cueing");

    let cue_b = |enabled| ControlEvent::HeadphoneCue {
        deck: DeckId::B,
        enabled,
    };
    control(&mut c, 21, cue_b(true)).await;
    mixer_cue(&mut c, DeckId::B, true).await;
    // A few packets may still hold audio from before the switch.
    let cued = next_pcm(&mut c, &cfg, 5, 100).await;
    assert_is_chord(&cued);

    control(&mut c, 22, cue_b(false)).await;
    mixer_cue(&mut c, DeckId::B, false).await;
    let after = next_pcm(&mut c, &cfg, 5, 20).await;
    assert!(after.iter().all(|x| *x == 0.0), "silence after uncueing");
    h.server.shutdown().await;
}

/// A desktop whose sound card has stopped calling the engine ends the stream with a reason,
/// instead of accepting it and sending nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_sound_card_ends_the_stream_with_a_reason() {
    let mut h = start().await;
    h.server.shutdown().await;
    // The engine exists but nothing renders it.
    let (_engine, handle) = Engine::new(48_000);
    let cfg = LinkConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        mdns: false,
        fixed_pin: Some(PIN.into()),
        heartbeat_timeout: Duration::from_secs(120),
        ..Default::default()
    };
    let ctx = LinkContext {
        engine: handle,
        library: Arc::new(Mutex::new(Library::open_in_memory().unwrap())),
        youtube: Arc::new(FakeYt),
        music_dir: std::env::temp_dir(),
    };
    h.server = LinkServer::start(cfg, ctx).await.unwrap();
    let (mut c, _) = pair(&h, 1).await;

    let started = std::time::Instant::now();
    let cfg = request_cue(&mut c, 20, CueCodec::PcmS16, 2, 0).await;
    assert!(cfg.accepted, "{}", cfg.reason);
    let ended = until(&mut c, |m| match m {
        Message::CueAudio { .. } => panic!("no audio was rendered"),
        Message::CueStreamConfig(end) => Some(end.clone()),
        _ => None,
    })
    .await;
    let elapsed = started.elapsed().as_secs_f64();
    assert!(!ended.accepted);
    assert_eq!(
        (ended.stream_id, ended.request_id),
        (cfg.stream_id, cfg.request_id)
    );
    assert!(ended.reason.contains("sound output"), "{}", ended.reason);
    assert!((0.9..3.0).contains(&elapsed), "ended after {elapsed} s");
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_notices_reach_paired_controllers_once() {
    let h = start().await;
    let status = h.server.status_handle();
    status.post_notice(NoticeLevel::Info, "before anyone connected");
    let (mut c, _) = pair(&h, 61).await;
    status.post_notice(
        NoticeLevel::Warning,
        "Auto-DJ paused — you took over deck B",
    );
    let (level, text) = until(&mut c, |m| match m {
        Message::Notice { level, message } => Some((*level, message.clone())),
        _ => None,
    })
    .await;
    assert_eq!(level, NoticeLevel::Warning, "old notices aren't replayed");
    assert_eq!(text, "Auto-DJ paused — you took over deck B");
    status.post_notice(NoticeLevel::Info, "Auto-DJ resumed");
    let text = until(&mut c, |m| match m {
        Message::Notice { message, .. } => Some(message.clone()),
        _ => None,
    })
    .await;
    assert_eq!(text, "Auto-DJ resumed");
}
