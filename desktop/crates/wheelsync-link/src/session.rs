//! One controller connection: handshake → (pairing) → command loop with periodic state push.

use crate::control::Refused;
use crate::cue_stream::{self, CueStream, Encoder};
use crate::pairing::PinOutcome;
use crate::{ClientInfo, ServerShared, services};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as Ws;
use wheelsync_audio::EngineSnapshot;
use wheelsync_core::protocol::*;
use wheelsync_core::*;
use wheelsync_library::{DownloadEvent, YtError, fetch_youtube_track};

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest detail-waveform chunk per WaveformData message.
pub const MAX_WAVEFORM_BINS: u32 = 8192;
const DEFAULT_PAGE: u16 = 100;
const MAX_PAGE: u16 = 500;

type Sink = SplitSink<WebSocketStream<TcpStream>, Ws>;
type Source = SplitStream<WebSocketStream<TcpStream>>;

enum Flow {
    Continue,
    Close,
}

struct Session {
    sh: Arc<ServerShared>,
    sink: Sink,
    seq: u32,
    session_id: u32,
    client_id: [u8; 16],
    paired: bool,
    out_tx: mpsc::Sender<Message>,
    /// The ControlRole message this client saw last.
    last_role: Option<Message>,
    last_deck: [Option<DeckState>; NUM_DECKS],
    last_pos: [Option<(bool, f64)>; NUM_DECKS],
    last_track: [Option<Option<u64>>; NUM_DECKS],
    last_mixer: Option<MixerState>,
    last_meters: Option<Meters>,
    cue: Option<CueStream>,
    /// Id of the most recent cue stream; ids are never reused within a session.
    last_stream_id: u32,
    /// Sequence number of the last app notice this client got (see `ServerShared::notice`).
    last_notice: u64,
}

impl Session {
    async fn send(&mut self, msg: Message) -> bool {
        self.seq = self.seq.wrapping_add(1);
        let bytes = match encode(self.seq, &msg) {
            Ok(b) => b,
            Err(e) => {
                tracing::error!("encode {:?} failed: {e}", msg.type_code());
                return true;
            }
        };
        self.sink.send(Ws::binary(bytes)).await.is_ok()
    }

    async fn error(&mut self, code: ErrorCode, ref_seq: u32, message: impl Into<String>) -> bool {
        self.send(Message::Error {
            code,
            ref_seq,
            message: message.into(),
        })
        .await
    }

    async fn goodbye(&mut self, reason: GoodbyeReason, message: &str) {
        let _ = self
            .send(Message::Goodbye {
                reason,
                message: message.into(),
            })
            .await;
        let _ = self.sink.close().await;
    }

    fn set_paired(&mut self) {
        self.paired = true;
        self.sh.session_paired(self.session_id, self.client_id);
        self.sh.refresh_pin_display();
    }

    async fn not_active(&mut self, seq: u32) -> Flow {
        let text = "this device is only viewing; take control first";
        flow(self.error(ErrorCode::NotActive, seq, text).await)
    }
}

fn hello_ack(sh: &ServerShared, version: u16, status: HelloStatus, session_id: u32) -> Message {
    Message::HelloAck(HelloAck {
        protocol_version: version,
        server_id: sh.cfg.server_id,
        server_name: sh.cfg.server_name.clone(),
        app_version: APP_VERSION.into(),
        status,
        session_id,
    })
}

async fn next_binary(source: &mut Source) -> Option<Result<Vec<u8>, ()>> {
    loop {
        match source.next().await? {
            Ok(Ws::Binary(b)) => return Some(Ok(b.to_vec())),
            Ok(Ws::Close(_)) | Err(_) => return None,
            Ok(Ws::Text(_)) => return Some(Err(())),
            Ok(_) => continue, // ping/pong frames are answered by tungstenite
        }
    }
}

pub(crate) async fn run(stream: TcpStream, addr: SocketAddr, sh: Arc<ServerShared>) {
    let ws = match tokio_tungstenite::accept_async(stream).await {
        Ok(ws) => ws,
        Err(e) => {
            tracing::debug!("{addr}: websocket handshake failed: {e}");
            return;
        }
    };
    let (sink, mut source) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(256);
    let session_id = sh.next_session.fetch_add(1, Ordering::Relaxed);
    let mut s = Session {
        sh: sh.clone(),
        sink,
        seq: 0,
        session_id,
        client_id: [0; 16],
        paired: false,
        out_tx,
        last_role: None,
        last_deck: [None; NUM_DECKS],
        last_pos: [None; NUM_DECKS],
        last_track: [None; NUM_DECKS],
        last_mixer: None,
        last_meters: None,
        cue: None,
        last_stream_id: 0,
        last_notice: sh.notice.lock().unwrap().0,
    };

    // ---- Handshake -------------------------------------------------------------------
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, next_binary(&mut source)).await {
        Ok(Some(Ok(bytes))) => match decode(&bytes) {
            Ok(Frame {
                msg: Message::Hello(h),
                ..
            }) => h,
            Ok(f) => {
                s.error(ErrorCode::Malformed, f.seq, "first message must be Hello")
                    .await;
                s.goodbye(GoodbyeReason::ProtocolError, "expected Hello")
                    .await;
                return;
            }
            Err(e) => {
                s.error(ErrorCode::Malformed, 0, e.to_string()).await;
                s.goodbye(GoodbyeReason::ProtocolError, "bad Hello").await;
                return;
            }
        },
        Ok(Some(Err(()))) => {
            s.error(
                ErrorCode::Malformed,
                0,
                "text frames are not supported; use binary frames",
            )
            .await;
            s.goodbye(GoodbyeReason::ProtocolError, "text frame").await;
            return;
        }
        _ => return, // closed or timed out
    };
    if hello.protocol_version < MIN_PROTOCOL_VERSION
        || hello.min_protocol_version > PROTOCOL_VERSION
    {
        s.error(
            ErrorCode::IncompatibleVersion,
            0,
            format!(
                "server speaks protocol {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION}, client {}..={}",
                hello.min_protocol_version, hello.protocol_version
            ),
        )
        .await;
        s.goodbye(
            GoodbyeReason::ProtocolError,
            "incompatible protocol version",
        )
        .await;
        return;
    }
    let version = hello.protocol_version.min(PROTOCOL_VERSION);
    s.client_id = hello.client_id;
    let replaced = Arc::new(Notify::new());
    if let Some((_, old)) = sh
        .sessions
        .lock()
        .unwrap()
        .insert(hello.client_id, (session_id, replaced.clone()))
    {
        old.notify_one();
    }
    sh.status.lock().unwrap().clients.push(ClientInfo {
        session_id,
        client_id: hello.client_id,
        device_name: hello.device_name.clone(),
        addr,
        paired: false,
        active: false,
    });
    tracing::info!(
        "{addr}: '{}' connected (session {session_id}, protocol v{version})",
        hello.device_name
    );

    let token_ok = sh
        .pairing
        .lock()
        .unwrap()
        .is_paired(&hello.client_id, &hello.pairing_token);
    let status = if token_ok {
        HelloStatus::Accepted
    } else {
        HelloStatus::PinRequired
    };
    let ok = s.send(hello_ack(&sh, version, status, session_id)).await;
    if token_ok {
        s.set_paired();
    } else {
        sh.refresh_pin_display();
    }

    // ---- Main loop -------------------------------------------------------------------
    let mut tick =
        tokio::time::interval(Duration::from_secs_f64(1.0 / sh.cfg.state_hz.max(1) as f64));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut cue_tick = tokio::time::interval(cue_stream::POLL_INTERVAL);
    cue_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_rx = Instant::now();
    let mut shutdown = sh.shutdown.clone();
    let mut alive = ok;
    while alive {
        tokio::select! {
            frame = source.next() => match frame {
                None | Some(Err(_)) | Some(Ok(Ws::Close(_))) => break,
                Some(Ok(Ws::Binary(b))) => {
                    last_rx = Instant::now();
                    if let Flow::Close = s.handle_frame(&b).await {
                        break;
                    }
                }
                Some(Ok(Ws::Text(_))) => {
                    alive = s.error(ErrorCode::Malformed, 0, "text frames are not supported").await;
                }
                Some(Ok(_)) => last_rx = Instant::now(),
            },
            Some(msg) = out_rx.recv() => alive = s.send(msg).await,
            _ = tick.tick() => {
                if last_rx.elapsed() > sh.cfg.heartbeat_timeout {
                    s.goodbye(GoodbyeReason::Timeout, "no heartbeat").await;
                    break;
                }
                if s.paired {
                    alive = s.push_state().await;
                }
            }
            _ = cue_tick.tick(), if s.cue.is_some() => alive = s.pump_cue().await,
            _ = replaced.notified() => {
                s.goodbye(GoodbyeReason::Replaced, "same device connected again").await;
                break;
            }
            _ = shutdown.changed() => {
                s.goodbye(GoodbyeReason::ServerShutdown, "server shutting down").await;
                break;
            }
        }
    }

    // ---- Cleanup ---------------------------------------------------------------------
    {
        let mut sessions = sh.sessions.lock().unwrap();
        if sessions
            .get(&s.client_id)
            .is_some_and(|(id, _)| *id == session_id)
        {
            sessions.remove(&s.client_id);
        }
    }
    sh.status
        .lock()
        .unwrap()
        .clients
        .retain(|c| c.session_id != session_id);
    sh.refresh_pin_display();
    tracing::info!("{addr}: session {session_id} closed");
}

fn flow(ok: bool) -> Flow {
    if ok { Flow::Continue } else { Flow::Close }
}

fn page(limit: u16) -> u32 {
    (if limit == 0 {
        DEFAULT_PAGE
    } else {
        limit.min(MAX_PAGE)
    }) as u32
}

fn yt_error_code(e: &YtError) -> ErrorCode {
    match e {
        YtError::NotInstalled(_) => ErrorCode::Unsupported,
        YtError::InvalidUrl(_) => ErrorCode::OutOfRange,
        _ => ErrorCode::DownloadFailed,
    }
}

impl Session {
    async fn handle_frame(&mut self, bytes: &[u8]) -> Flow {
        let frame = match decode(bytes) {
            Ok(f) => f,
            Err(CodecError::UnknownType(t)) => {
                // Forward compatibility: ignore message types we don't know.
                tracing::debug!("ignoring unknown message type 0x{t:04x}");
                return Flow::Continue;
            }
            Err(e) => {
                let seq = bytes
                    .get(4..8)
                    .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
                return flow(self.error(ErrorCode::Malformed, seq, e.to_string()).await);
            }
        };
        let seq = frame.seq;
        match frame.msg {
            Message::Ping { client_time_us } => {
                let server_time_us = self.sh.server_time_us();
                let ok = self
                    .send(Message::Pong {
                        client_time_us,
                        server_time_us,
                    })
                    .await;
                flow(ok)
            }
            Message::Goodbye { .. } => Flow::Close,
            Message::Hello(_) => flow(
                self.error(ErrorCode::Malformed, seq, "already said Hello")
                    .await,
            ),
            Message::PairPin { pin } => self.pair(seq, &pin).await,
            _ if !self.paired => flow(
                self.error(ErrorCode::NotPaired, seq, "pair with the PIN first")
                    .await,
            ),
            Message::TakeControl => {
                self.sh.take_control(self.client_id);
                // Always answered, even if the role is the same as before.
                self.last_role = None;
                Flow::Continue
            }
            Message::Control(ev) => match self.sh.apply_control(self.client_id, ev) {
                Ok(()) => Flow::Continue,
                Err(Refused::NotActive) => self.not_active(seq).await,
                Err(Refused::QueueFull) => {
                    flow(self.error(ErrorCode::Busy, seq, "engine queue full").await)
                }
            },
            Message::LoadTrack { .. } | Message::YouTubeDownload { .. }
                if !self.sh.is_active(self.client_id) =>
            {
                self.not_active(seq).await
            }
            Message::LoadTrack { deck, track_id } => {
                let (engine, library, tx) = (
                    self.sh.ctx.engine.clone(),
                    self.sh.ctx.library.clone(),
                    self.out_tx.clone(),
                );
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = services::load_library_track(&engine, &library, deck, track_id)
                    {
                        let code = match e {
                            services::LoadError::NotFound(_) => ErrorCode::TrackNotFound,
                            services::LoadError::Engine => ErrorCode::Busy,
                            _ => ErrorCode::LoadFailed,
                        };
                        let _ = tx.blocking_send(Message::Error {
                            code,
                            ref_seq: seq,
                            message: e.to_string(),
                        });
                    }
                });
                Flow::Continue
            }
            Message::LibraryQuery {
                request_id,
                query,
                offset,
                limit,
            } => {
                let lib = self.sh.ctx.library.clone();
                self.blocking_reply(seq, move || {
                    let (tracks, total) = lib
                        .lock()
                        .unwrap()
                        .search(&query, offset, page(limit))
                        .map_err(|e| e.to_string())?;
                    Ok(Message::LibraryResults {
                        request_id,
                        total,
                        offset,
                        tracks: tracks.iter().map(|t| t.summary()).collect(),
                    })
                });
                Flow::Continue
            }
            Message::PlaylistsRequest { request_id } => {
                let lib = self.sh.ctx.library.clone();
                self.blocking_reply(seq, move || {
                    let pls = lib
                        .lock()
                        .unwrap()
                        .list_playlists()
                        .map_err(|e| e.to_string())?;
                    Ok(Message::Playlists {
                        request_id,
                        playlists: pls
                            .into_iter()
                            .map(|p| PlaylistSummary {
                                id: p.id as u64,
                                name: p.name,
                                track_count: p.track_count,
                            })
                            .collect(),
                    })
                });
                Flow::Continue
            }
            Message::PlaylistTracksRequest {
                request_id,
                playlist_id,
                offset,
                limit,
            } => {
                let lib = self.sh.ctx.library.clone();
                self.blocking_reply(seq, move || {
                    let (tracks, total) = lib
                        .lock()
                        .unwrap()
                        .playlist_tracks(playlist_id as i64, offset, page(limit))
                        .map_err(|e| e.to_string())?;
                    Ok(Message::LibraryResults {
                        request_id,
                        total,
                        offset,
                        tracks: tracks.iter().map(|t| t.summary()).collect(),
                    })
                });
                Flow::Continue
            }
            Message::YouTubeSearch {
                request_id,
                query,
                limit,
            } => {
                let yt = self.sh.ctx.youtube.clone();
                let tx = self.out_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let msg = match yt.search(&query, limit.clamp(1, 50) as usize) {
                        Ok(results) => Message::YouTubeResults {
                            request_id,
                            results: results
                                .into_iter()
                                .map(|r| YouTubeResult {
                                    video_id: r.video_id,
                                    url: r.url,
                                    title: r.title,
                                    uploader: r.uploader,
                                    duration_s: r.duration_s.unwrap_or(0),
                                })
                                .collect(),
                        },
                        Err(e) => Message::Error {
                            code: yt_error_code(&e),
                            ref_seq: seq,
                            message: e.to_string(),
                        },
                    };
                    let _ = tx.blocking_send(msg);
                });
                Flow::Continue
            }
            Message::YouTubeDownload { request_id, url } => {
                if wheelsync_library::youtube::parse_video_id(&url).is_none() {
                    let msg = format!("not a YouTube URL or video id: {url}");
                    return flow(self.error(ErrorCode::OutOfRange, seq, msg).await);
                }
                self.start_download(request_id, url);
                Flow::Continue
            }
            Message::WaveformRequest {
                request_id,
                track_id,
                kind,
                start_bin,
                bin_count,
            } => {
                let engine = &self.sh.ctx.engine;
                let meta = DeckId::ALL
                    .iter()
                    .filter_map(|d| engine.track_meta(*d))
                    .find(|m| m.track_id == track_id);
                let Some(meta) = meta else {
                    return flow(
                        self.error(
                            ErrorCode::TrackNotFound,
                            seq,
                            "waveforms are available for loaded tracks only",
                        )
                        .await,
                    );
                };
                let wf = match kind {
                    WaveformKind::Overview => &meta.overview,
                    WaveformKind::Detail => &meta.detail,
                };
                let total = wf.bins.len() as u32;
                let start = start_bin.min(total);
                let count = if bin_count == 0 { total } else { bin_count }
                    .min(MAX_WAVEFORM_BINS)
                    .min(total - start);
                let msg = Message::WaveformData {
                    request_id,
                    track_id,
                    kind,
                    sample_rate: meta.sample_rate,
                    samples_per_bin: wf.samples_per_bin,
                    total_bins: total,
                    start_bin: start,
                    bins: wf.bins[start as usize..(start + count) as usize].to_vec(),
                };
                let ok = self.send(msg).await;
                flow(ok)
            }
            Message::CueStreamRequest {
                enable,
                codec,
                sample_rate,
                channels,
                bitrate_kbps,
                accept_codecs,
                request_id,
            } => {
                // Any request replaces the stream that was running.
                self.cue = None;
                let engine = &self.sh.ctx.engine;
                let started = if !enable {
                    Err("cue stream stopped".to_owned())
                } else {
                    Encoder::negotiate(
                        codec,
                        accept_codecs,
                        engine.sample_rate(),
                        channels,
                        bitrate_kbps,
                    )
                    .and_then(|encoder| match engine.tap_cue() {
                        Some(tap) => Ok((tap, encoder)),
                        None => Err("the audio engine is busy; try again".to_owned()),
                    })
                };
                let config = match started {
                    Ok((tap, encoder)) => {
                        self.last_stream_id += 1;
                        let stream = CueStream::new(self.last_stream_id, request_id, tap, encoder);
                        let config = stream.config();
                        self.cue = Some(stream);
                        config
                    }
                    Err(reason) => CueStreamConfig {
                        accepted: false,
                        stream_id: 0,
                        codec,
                        sample_rate,
                        channels,
                        bitrate_kbps,
                        frames_per_packet: 0,
                        codec_config: vec![],
                        reason,
                        request_id,
                    },
                };
                let ok = self.send(Message::CueStreamConfig(config)).await;
                flow(ok)
            }
            // Server → client messages are not valid from a client.
            other => {
                let msg = format!(
                    "message type 0x{:04x} is server-to-client only",
                    other.type_code()
                );
                flow(self.error(ErrorCode::UnknownMessage, seq, msg).await)
            }
        }
    }

    /// Run a blocking library job and send its reply (or an Internal error).
    fn blocking_reply(
        &self,
        seq: u32,
        job: impl FnOnce() -> Result<Message, String> + Send + 'static,
    ) {
        let tx = self.out_tx.clone();
        tokio::task::spawn_blocking(move || {
            let msg = job().unwrap_or_else(|message| Message::Error {
                code: ErrorCode::Internal,
                ref_seq: seq,
                message,
            });
            let _ = tx.blocking_send(msg);
        });
    }

    async fn pair(&mut self, seq: u32, pin: &str) -> Flow {
        if self.paired {
            let ok = self
                .send(Message::PairResult {
                    success: true,
                    token: String::new(),
                    attempts_remaining: 0,
                })
                .await;
            return flow(ok);
        }
        let outcome = self
            .sh
            .pairing
            .lock()
            .unwrap()
            .try_pin(&self.client_id, pin);
        match outcome {
            PinOutcome::Accepted { token } => {
                let ok = self
                    .send(Message::PairResult {
                        success: true,
                        token,
                        attempts_remaining: crate::pairing::MAX_PIN_ATTEMPTS,
                    })
                    .await;
                self.set_paired();
                flow(ok)
            }
            PinOutcome::Rejected { attempts_remaining } => {
                let ok = self
                    .send(Message::PairResult {
                        success: false,
                        token: String::new(),
                        attempts_remaining,
                    })
                    .await;
                flow(ok)
            }
            PinOutcome::Locked => {
                let _ = self
                    .send(Message::PairResult {
                        success: false,
                        token: String::new(),
                        attempts_remaining: 0,
                    })
                    .await;
                self.sh.refresh_pin_display();
                self.error(
                    ErrorCode::PairingLocked,
                    seq,
                    "too many wrong PINs; a new PIN is shown on the desktop",
                )
                .await;
                self.goodbye(GoodbyeReason::ProtocolError, "pairing locked")
                    .await;
                Flow::Close
            }
        }
    }

    fn start_download(&self, request_id: u32, url: String) {
        let sh = self.sh.clone();
        let tx = self.out_tx.clone();
        tokio::spawn(async move {
            let progress =
                move |state, percent, track_id, message: &str| Message::DownloadProgress {
                    request_id,
                    state,
                    percent,
                    track_id,
                    message: message.into(),
                };
            if sh.downloads.available_permits() == 0 {
                let _ = tx
                    .send(progress(
                        DownloadState::Queued,
                        0.0,
                        None,
                        "waiting for another download",
                    ))
                    .await;
            }
            let Ok(_permit) = sh.downloads.acquire().await else {
                return;
            };
            let tx2 = tx.clone();
            let sh2 = sh.clone();
            let res = tokio::task::spawn_blocking(move || {
                let mut last = -10.0f32;
                let mut on_progress = |ev: DownloadEvent| {
                    let msg = match ev {
                        DownloadEvent::Progress { percent, .. } => {
                            // Throttle to whole-percent steps.
                            if percent - last < 1.0 && percent < 100.0 {
                                return;
                            }
                            last = percent;
                            progress(DownloadState::Downloading, percent, None, "")
                        }
                        DownloadEvent::Converting => {
                            progress(DownloadState::Converting, 100.0, None, "extracting audio")
                        }
                    };
                    let _ = tx2.blocking_send(msg);
                };
                fetch_youtube_track(
                    sh2.ctx.youtube.as_ref(),
                    &sh2.ctx.library,
                    &url,
                    &sh2.ctx.music_dir,
                    &mut on_progress,
                )
            })
            .await;
            let msg = match res {
                Ok(Ok(track)) => progress(
                    DownloadState::Done,
                    100.0,
                    Some(track.id as u64),
                    &track.title,
                ),
                Ok(Err(e)) => {
                    tracing::warn!("download failed: {e}");
                    progress(DownloadState::Failed, 0.0, None, &e.to_string())
                }
                Err(e) => progress(DownloadState::Failed, 0.0, None, &e.to_string()),
            };
            let _ = tx.send(msg).await;
        });
    }

    /// Send the cue audio rendered since the last call.
    async fn pump_cue(&mut self) -> bool {
        let Some(stream) = self.cue.as_mut() else {
            return true;
        };
        let mut packets = vec![];
        if let Err(end) = stream.poll(&mut packets, Instant::now()) {
            tracing::warn!(
                "headphone stream {} ended: {}",
                stream.config().stream_id,
                end.reason()
            );
            let config = CueStreamConfig {
                accepted: false,
                reason: end.reason().into(),
                ..stream.config()
            };
            self.cue = None;
            return self.send(Message::CueStreamConfig(config)).await;
        }
        for p in packets {
            if !self.send(p).await {
                return false;
            }
        }
        true
    }

    /// Diff the engine snapshot against what this client last saw and send changes.
    async fn push_state(&mut self) -> bool {
        // First, so that a client knows its role before it shows any state.
        let role = self.sh.role_message(self.session_id);
        if self.last_role.as_ref() != Some(&role) {
            self.last_role = Some(role.clone());
            if !self.send(role).await {
                return false;
            }
        }
        let snap: EngineSnapshot = self.sh.ctx.engine.snapshot();
        let now_us = self.sh.server_time_us();
        for d in DeckId::ALL {
            let i = d.index();
            let state = snap.decks[i];
            if self.last_track[i] != Some(state.track_id) {
                self.last_track[i] = Some(state.track_id);
                self.send_track_info(d, state.track_id, state.beat_offset_s);
            }
            let mut cmp = state;
            cmp.position_s = 0.0;
            if self.last_deck[i] != Some(cmp) {
                self.last_deck[i] = Some(cmp);
                if !self.send(Message::DeckState(state)).await {
                    return false;
                }
            }
            let pos = (state.playing, state.position_s);
            if self.last_pos[i] != Some(pos) {
                self.last_pos[i] = Some(pos);
                let msg = Message::DeckPosition {
                    deck: d,
                    playing: state.playing,
                    position_s: state.position_s,
                    effective_tempo: state.tempo_ratio,
                    server_time_us: now_us,
                };
                if !self.send(msg).await {
                    return false;
                }
            }
        }
        if self.last_mixer != Some(snap.mixer) {
            self.last_mixer = Some(snap.mixer);
            if !self.send(Message::MixerState(snap.mixer)).await {
                return false;
            }
        }
        if self.last_meters != Some(snap.meters) {
            self.last_meters = Some(snap.meters);
            if !self.send(Message::Meters(snap.meters)).await {
                return false;
            }
        }
        let notice = {
            let n = self.sh.notice.lock().unwrap();
            (n.0 != self.last_notice).then(|| (n.0, n.1.clone()))
        };
        if let Some((seq, msg)) = notice {
            self.last_notice = seq;
            if let Some(msg) = msg
                && !self.send(msg).await
            {
                return false;
            }
        }
        true
    }

    fn send_track_info(&self, deck: DeckId, track_id: Option<u64>, beat_offset_s: f64) {
        let tx = self.out_tx.clone();
        let Some(id) = track_id else {
            let _ = tx.try_send(Message::TrackInfo {
                deck,
                track: None,
                beat_offset_s: 0.0,
            });
            return;
        };
        let lib = self.sh.ctx.library.clone();
        let meta = self
            .sh
            .ctx
            .engine
            .track_meta(deck)
            .filter(|m| m.track_id == id);
        tokio::task::spawn_blocking(move || {
            let from_lib = lib
                .lock()
                .unwrap()
                .get_track(id as i64)
                .ok()
                .flatten()
                .map(|t| t.summary());
            let track = from_lib.or_else(|| {
                meta.as_ref().map(|m| TrackSummary {
                    id,
                    title: m.title.clone(),
                    artist: m.artist.clone(),
                    duration_ms: (m.duration_s * 1000.0) as u32,
                    bpm: m.bpm,
                    key: m.key,
                    source: TrackSource::Local,
                })
            });
            let _ = tx.blocking_send(Message::TrackInfo {
                deck,
                track,
                beat_offset_s,
            });
        });
    }
}
