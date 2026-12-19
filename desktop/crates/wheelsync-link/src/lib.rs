//! Wheelsync Link server: accepts iPad controllers over WebSocket on the LAN, announces
//! itself via mDNS (`_wheelsync._tcp`), handles PIN pairing, forwards controls to the
//! audio engine and streams state back. Protocol: `PROTOCOL.md` at the repo root.

mod control;
mod cue_stream;
pub mod instant;
mod mdns;
pub mod pairing;
mod resample;
pub mod services;
mod session;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore, watch};
use wheelsync_audio::EngineHandle;
use wheelsync_core::DEFAULT_LINK_PORT;
use wheelsync_core::protocol::{Message, NoticeLevel};
use wheelsync_library::{Library, YouTubeBackend};

pub use pairing::Pairing;

#[derive(Debug, Clone)]
pub struct LinkConfig {
    pub bind: SocketAddr,
    /// Human-readable name shown on the iPad (mDNS instance name, HelloAck).
    pub server_name: String,
    /// Stable server UUID (16 bytes).
    pub server_id: [u8; 16],
    pub mdns: bool,
    /// Where pairing tokens persist; `None` = in-memory only.
    pub pairing_file: Option<PathBuf>,
    /// Fixed PIN (testing only). `None` = random PIN, rotated after lockout/pairing.
    pub fixed_pin: Option<String>,
    /// Silence longer than this closes the session (clients ping every 1 s).
    pub heartbeat_timeout: Duration,
    /// State push rate (DeckPosition/Meters), Hz.
    pub state_hz: u32,
    /// Concurrent YouTube downloads started from controllers. All downloads (desktop,
    /// controllers, instant play) also share [`wheelsync_library::DownloadQueue::global`],
    /// which runs at most [`wheelsync_library::MAX_CONCURRENT_DOWNLOADS`] at once.
    pub max_downloads: usize,
}

impl Default for LinkConfig {
    fn default() -> Self {
        LinkConfig {
            bind: SocketAddr::from(([0, 0, 0, 0], DEFAULT_LINK_PORT)),
            server_name: "Wheelsync".into(),
            server_id: *uuid::Uuid::new_v4().as_bytes(),
            mdns: true,
            pairing_file: None,
            fixed_pin: None,
            heartbeat_timeout: Duration::from_secs(5),
            state_hz: 30,
            max_downloads: wheelsync_library::MAX_CONCURRENT_DOWNLOADS,
        }
    }
}

/// Application services the server drives.
#[derive(Clone)]
pub struct LinkContext {
    pub engine: EngineHandle,
    pub library: Arc<Mutex<Library>>,
    pub youtube: Arc<dyn YouTubeBackend>,
    /// Where YouTube downloads are stored.
    pub music_dir: PathBuf,
}

/// A connected controller, for display in the desktop UI.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientInfo {
    pub session_id: u32,
    pub client_id: [u8; 16],
    pub device_name: String,
    pub addr: SocketAddr,
    pub paired: bool,
    /// This device is the active controller. The other paired devices only watch.
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkStatus {
    pub clients: Vec<ClientInfo>,
    /// PIN to display while any client is waiting to pair.
    pub pin_to_display: Option<String>,
    pub mdns_active: bool,
    pub local_addr: Option<SocketAddr>,
}

impl LinkStatus {
    /// Name of the connected iPad that is in control.
    pub fn active_device(&self) -> Option<&str> {
        self.clients
            .iter()
            .find(|c| c.active)
            .map(|c| c.device_name.as_str())
    }

    /// Names of the connected iPads that only watch.
    pub fn viewers(&self) -> Vec<&str> {
        self.clients
            .iter()
            .filter(|c| c.paired && !c.active)
            .map(|c| c.device_name.as_str())
            .collect()
    }
}

pub(crate) type ClientId = [u8; 16];
/// (session id, notifier used to evict the session when the same client reconnects).
pub(crate) type LiveSession = (u32, Arc<Notify>);

pub(crate) struct ServerShared {
    pub cfg: LinkConfig,
    pub ctx: LinkContext,
    pub pairing: Mutex<Pairing>,
    pub status: Mutex<LinkStatus>,
    pub control: Mutex<control::Control>,
    pub start: Instant,
    pub next_session: AtomicU32,
    pub downloads: Semaphore,
    /// Live sessions by client id, used to replace a stale session on reconnect.
    pub sessions: Mutex<HashMap<ClientId, LiveSession>>,
    pub shutdown: watch::Receiver<bool>,
    /// Latest app notice (e.g. Auto-DJ status) and its sequence number; each paired session
    /// sends a notice once, on its next state push. `(0, None)` until the first one.
    pub notice: Mutex<(u64, Option<Message>)>,
}

impl ServerShared {
    pub fn server_time_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    pub fn refresh_pin_display(&self) {
        let waiting = self
            .status
            .lock()
            .unwrap()
            .clients
            .iter()
            .any(|c| !c.paired);
        let pin = waiting.then(|| self.pairing.lock().unwrap().current_pin().to_owned());
        self.status.lock().unwrap().pin_to_display = pin;
    }
}

/// Cheap cloneable view of the server state for UIs.
#[derive(Clone)]
pub struct LinkStatusHandle(Arc<ServerShared>);

impl LinkStatusHandle {
    pub fn status(&self) -> LinkStatus {
        self.0.status.lock().unwrap().clone()
    }

    pub fn current_pin(&self) -> String {
        self.0.pairing.lock().unwrap().current_pin().to_owned()
    }

    /// Show `text` as a toast on connected controllers (PROTOCOL.md §6.3 Notice). Only the
    /// latest notice is kept: one posted while a session is between pushes replaces the
    /// previous one, and devices that connect later don't get old notices.
    pub fn post_notice(&self, level: NoticeLevel, text: impl Into<String>) {
        let mut n = self.0.notice.lock().unwrap();
        n.0 += 1;
        n.1 = Some(Message::Notice {
            level,
            message: text.into(),
        });
    }

    /// Forget all paired devices (they must enter a PIN again).
    pub fn revoke_all_pairings(&self) {
        self.0.pairing.lock().unwrap().revoke_all();
    }
}

pub struct LinkServer {
    shared: Arc<ServerShared>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: tokio::task::JoinHandle<()>,
    local_addr: SocketAddr,
    _mdns: Option<mdns::Announcer>,
}

impl LinkServer {
    /// Bind and start serving. Must be called inside a tokio runtime.
    pub async fn start(cfg: LinkConfig, ctx: LinkContext) -> std::io::Result<LinkServer> {
        let listener = TcpListener::bind(cfg.bind).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let announcer = if cfg.mdns {
            match mdns::Announcer::start(&cfg, local_addr.port()) {
                Ok(a) => Some(a),
                Err(e) => {
                    tracing::warn!(
                        "mDNS announce failed (controllers can still connect by IP): {e}"
                    );
                    None
                }
            }
        } else {
            None
        };
        let pairing = Pairing::new(cfg.pairing_file.clone(), cfg.fixed_pin.clone());
        let shared = Arc::new(ServerShared {
            downloads: Semaphore::new(cfg.max_downloads.max(1)),
            cfg,
            ctx,
            pairing: Mutex::new(pairing),
            status: Mutex::new(LinkStatus {
                mdns_active: announcer.is_some(),
                local_addr: Some(local_addr),
                ..Default::default()
            }),
            control: Mutex::default(),
            start: Instant::now(),
            next_session: AtomicU32::new(1),
            sessions: Mutex::new(HashMap::new()),
            shutdown: shutdown_rx.clone(),
            notice: Mutex::new((0, None)),
        });
        let sh = shared.clone();
        let mut shutdown = shutdown_rx;
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = listener.accept() => match res {
                        Ok((stream, addr)) => {
                            // Small control frames must not wait for Nagle coalescing.
                            let _ = stream.set_nodelay(true);
                            tokio::spawn(session::run(stream, addr, sh.clone()));
                        }
                        Err(e) => {
                            tracing::warn!("accept failed: {e}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    },
                    _ = shutdown.changed() => break,
                }
            }
        });
        tracing::info!("Wheelsync Link listening on ws://{local_addr}");
        Ok(LinkServer {
            shared,
            shutdown_tx,
            accept_task,
            local_addr,
            _mdns: announcer,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn status_handle(&self) -> LinkStatusHandle {
        LinkStatusHandle(self.shared.clone())
    }

    /// Say goodbye to all clients and stop accepting.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.accept_task.await;
        // Give sessions a moment to flush their Goodbye frames.
        for _ in 0..50 {
            if self.shared.status.lock().unwrap().clients.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
