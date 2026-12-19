//! Threads and message passing around the [`Conductor`] and the [`Planner`].
//!
//! * **Conductor thread** — ticks every [`TICK`]: reads the engine snapshot and the
//!   human-input counters, runs the state machine, sends its control events to the engine
//!   (as automation), starts loads, forwards plan requests, publishes status.
//! * **Planner thread** — library reads, scoring and the background feature pass (see
//!   [`crate::planner`]); answers by channel. The background pass runs only while Auto-DJ
//!   is on or its panel is open ([`AutoDj::set_panel_open`]).
//! * **Loader threads** — one per track load (decode is blocking), reporting back by
//!   channel.
//!
//! The UI talks to all this through the cheap, cloneable [`AutoDj`] handle: commands in by
//! channel, status out as a snapshot with a generation number, so a frame that has nothing
//! new costs one atomic load. Everything stops when the last handle is dropped.

use crate::conductor::{Action, AutoDjStatus, Command, Conductor, DeckInfo, Phase, Tick};
use crate::planner::{PlanReply, Planner, PlannerMsg};
use crate::settings::AutoDjSettings;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wheelsync_audio::EngineHandle;
use wheelsync_core::{DeckId, NUM_DECKS};
use wheelsync_library::Library;
use wheelsync_link::services::load_library_track;

/// Conductor tick: bounds how late after a beat an event can go out (plus one engine
/// block). The phase snap at the start of a mix absorbs it for the incoming deck.
pub const TICK: Duration = Duration::from_millis(5);
/// Tick while off or paused: nothing is timed then, only commands and ghost planning.
pub const IDLE_TICK: Duration = Duration::from_millis(50);

/// Shows a status line to people (e.g. as a toast on connected controllers).
pub type NoticeFn = Arc<dyn Fn(&str, bool) + Send + Sync>;

pub struct AutoDjConfig {
    pub engine: EngineHandle,
    pub library: Arc<Mutex<Library>>,
    /// `autodj.conf`; `None` = don't persist.
    pub settings_file: Option<PathBuf>,
    pub notify: Option<NoticeFn>,
    /// Turn Auto-DJ on right away (`--autodj`, e.g. headless integration tests).
    pub start_enabled: bool,
}

enum Inbox {
    Command(Command),
    PanelOpen(bool),
    Loaded {
        deck: DeckId,
        track_id: i64,
        result: Result<(), String>,
    },
}

struct Published {
    status: Mutex<AutoDjStatus>,
    generation: AtomicU64,
}

/// Handle to the running Auto-DJ.
#[derive(Clone)]
pub struct AutoDj {
    tx: Sender<Inbox>,
    published: Arc<Published>,
    _alive: Arc<Sender<()>>,
}

impl AutoDj {
    pub fn start(cfg: AutoDjConfig) -> AutoDj {
        let settings = cfg
            .settings_file
            .as_deref()
            .map(AutoDjSettings::load)
            .unwrap_or_default();
        let conductor = Conductor::new(settings);
        let published = Arc::new(Published {
            status: Mutex::new(conductor.status(&cfg.engine.snapshot())),
            generation: AtomicU64::new(1),
        });
        let (tx, rx) = mpsc::channel::<Inbox>();
        let (alive_tx, alive_rx) = mpsc::channel::<()>();
        let (plan_tx, plan_rx) = mpsc::channel::<PlannerMsg>();
        let (reply_tx, reply_rx) = mpsc::channel::<PlanReply>();
        let planner = Planner::new(cfg.library.clone());
        std::thread::Builder::new()
            .name("wheelsync-autodj-planner".into())
            .spawn(move || planner.run(plan_rx, reply_tx))
            .expect("spawn Auto-DJ planner");
        let worker = Worker {
            conductor,
            engine: cfg.engine,
            library: cfg.library,
            settings_file: cfg.settings_file,
            notify: cfg.notify,
            inbox_tx: tx.clone(),
            plan_tx,
            reply_rx,
            published: published.clone(),
            info: std::array::from_fn(|_| None),
            panel_open: false,
            planner_active: false,
        };
        if cfg.start_enabled {
            let _ = tx.send(Inbox::Command(Command::Enable));
        }
        std::thread::Builder::new()
            .name("wheelsync-autodj".into())
            .spawn(move || worker.run(rx, alive_rx))
            .expect("spawn Auto-DJ conductor");
        AutoDj {
            tx,
            published,
            _alive: Arc::new(alive_tx),
        }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Inbox::Command(cmd));
    }

    /// The Auto-DJ panel is (not) on screen. While it is, or while Auto-DJ is on, the
    /// planner may decode tracks in the background to measure them; otherwise it doesn't.
    pub fn set_panel_open(&self, open: bool) {
        let _ = self.tx.send(Inbox::PanelOpen(open));
    }

    /// Changes whenever the status does.
    pub fn generation(&self) -> u64 {
        self.published.generation.load(Ordering::Acquire)
    }

    pub fn status(&self) -> AutoDjStatus {
        self.published.status.lock().unwrap().clone()
    }

    /// The status if it changed since generation `seen` (which is then updated).
    pub fn status_if_changed(&self, seen: &mut u64) -> Option<AutoDjStatus> {
        let g = self.generation();
        if g == *seen {
            return None;
        }
        *seen = g;
        Some(self.status())
    }
}

struct Worker {
    conductor: Conductor,
    engine: EngineHandle,
    library: Arc<Mutex<Library>>,
    settings_file: Option<PathBuf>,
    notify: Option<NoticeFn>,
    inbox_tx: Sender<Inbox>,
    plan_tx: Sender<PlannerMsg>,
    reply_rx: Receiver<PlanReply>,
    published: Arc<Published>,
    info: [Option<DeckInfo>; NUM_DECKS],
    panel_open: bool,
    /// Last activity state sent to the planner.
    planner_active: bool,
}

impl Worker {
    fn run(mut self, rx: Receiver<Inbox>, alive: Receiver<()>) {
        loop {
            // Every handle gone: stop (the planner follows when `plan_tx` drops).
            if let Err(mpsc::TryRecvError::Disconnected) = alive.try_recv() {
                break;
            }
            let idle = matches!(self.conductor.phase(), Phase::Off | Phase::Paused);
            let first = match rx.recv_timeout(if idle { IDLE_TICK } else { TICK }) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let snap = self.engine.snapshot();
            for msg in first
                .into_iter()
                .chain(std::iter::from_fn(|| rx.try_recv().ok()))
            {
                let actions = match msg {
                    Inbox::Command(c) => self.conductor.command(c, &snap),
                    Inbox::PanelOpen(open) => {
                        self.panel_open = open;
                        vec![]
                    }
                    Inbox::Loaded {
                        deck,
                        track_id,
                        result,
                    } => self.conductor.loaded(deck, track_id, result),
                };
                self.perform(actions);
            }
            while let Ok(reply) = self.reply_rx.try_recv() {
                let actions = self.conductor.planned(reply);
                self.perform(actions);
            }
            self.refresh_info(&snap);
            let tick = Tick {
                snap: &snap,
                input: self.engine.human_input(),
                info: self.info.clone(),
            };
            let actions = self.conductor.tick(&tick);
            self.perform(actions);
            self.update_planner_activity();
            self.publish(&snap);
        }
    }

    /// Background measuring only while Auto-DJ is on or its panel is open; switched off
    /// the moment both stop (the planner finishes at most the decode it is in).
    fn update_planner_activity(&mut self) {
        let active = self.panel_open || self.conductor.phase() != Phase::Off;
        if active != self.planner_active {
            self.planner_active = active;
            let _ = self.plan_tx.send(PlannerMsg::Active(active));
        }
    }

    /// Audible bounds, meter and per-bar energy of newly loaded tracks.
    fn refresh_info(&mut self, snap: &wheelsync_audio::EngineSnapshot) {
        for d in DeckId::ALL {
            let i = d.index();
            let id = snap.decks[i].track_id;
            if self.info[i].as_ref().map(|x| x.track_id) == id {
                continue;
            }
            self.info[i] = None;
            let Some(id) = id else { continue };
            let Some(meta) = self.engine.track_meta(d).filter(|m| m.track_id == id) else {
                continue;
            };
            let features = self
                .library
                .lock()
                .unwrap()
                .track_features(id as i64)
                .ok()
                .flatten();
            self.info[i] = Some(DeckInfo::from_meta(&meta, features.as_ref()));
        }
    }

    fn perform(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Control(ev) => {
                    self.engine.control_automation(ev);
                }
                Action::Load { deck, track_id } => {
                    let (engine, library, tx) = (
                        self.engine.clone(),
                        self.library.clone(),
                        self.inbox_tx.clone(),
                    );
                    let spawned = std::thread::Builder::new()
                        .name("wheelsync-autodj-load".into())
                        .spawn(move || {
                            let result =
                                load_library_track(&engine, &library, deck, track_id as u64)
                                    .map(|_| ())
                                    .map_err(|e| e.to_string());
                            let _ = tx.send(Inbox::Loaded {
                                deck,
                                track_id,
                                result,
                            });
                        });
                    if let Err(e) = spawned {
                        let _ = self.inbox_tx.send(Inbox::Loaded {
                            deck,
                            track_id,
                            result: Err(e.to_string()),
                        });
                    }
                }
                Action::Plan(req) => {
                    let _ = self.plan_tx.send(PlannerMsg::Plan(req));
                }
                Action::Notice { text, warning } => {
                    tracing::info!("{text}");
                    if let Some(n) = &self.notify {
                        n(&text, warning);
                    }
                }
                Action::SaveSettings(s) => {
                    if let Some(path) = self.settings_file.clone() {
                        // Small file, but off the tick loop all the same.
                        std::thread::spawn(move || {
                            if let Err(e) = s.save(&path) {
                                tracing::warn!("could not save Auto-DJ settings: {e}");
                            }
                        });
                    }
                }
            }
        }
    }

    fn publish(&self, snap: &wheelsync_audio::EngineSnapshot) {
        let status = self.conductor.status(snap);
        let mut p = self.published.status.lock().unwrap();
        if *p != status {
            *p = status;
            self.published.generation.fetch_add(1, Ordering::Release);
        }
    }
}
