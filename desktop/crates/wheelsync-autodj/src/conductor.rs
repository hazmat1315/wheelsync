//! The conductor: Auto-DJ's state machine. Pure logic — each [`Conductor::tick`] gets the
//! engine snapshot and the human-input counters and returns [`Action`]s (engine events,
//! track loads, plan requests, notices) for the service thread to carry out. Nothing here
//! blocks, sleeps or reads the clock, so tests drive it frame by frame.
//!
//! Life of a transition:
//!
//! 1. **Prepare** — the next queued track is loaded on the idle deck.
//! 2. **Arm** — once loaded: pick the style, compile its script, choose the boundary
//!    ([`crate::phrase::plan_boundary`]), cue the incoming track on a bar line, tempo-lock it
//!    to the playing deck (sync), apply the script's setup (e.g. bass killed).
//! 3. **Mix** — events are sent as the beat clock reaches them: before the boundary the
//!    clock is the outgoing deck's grid; on the boundary the incoming deck starts (with a
//!    phase snap), and from then on the clock is the incoming deck's grid.
//! 4. **Finish** — the outgoing strip is reset, sync released, and (optionally) the new
//!    track glides back to its own tempo over a few bars.
//!
//! Override policy (**hand over cleanly, immediately**): any human input on a deck the
//! Auto-DJ is driving — either deck or the crossfader during a mix, the incoming deck while
//! it is being prepared — suspends Auto-DJ *on the next tick* (≤ 5 ms). No further
//! automated events are sent, nothing is reverted or "finished off": every knob stays
//! exactly where it was, so the person continues from what they hear. Input on the playing
//! deck outside a mix doesn't suspend (it only cancels a tempo glide): playing with the
//! EQ of a track that is simply playing is not a conflict. While suspended the planner keeps
//! following whatever is audible (ghost mode), so the queue is ready on resume.
//!
//! Resume: the audible deck becomes the main deck. If the other deck is still playing too
//! (a half-finished mix), the conductor settles it: crossfader to the main deck over two
//! bars from the next bar line, then stops the other deck.

use crate::phrase::{self, Grid, Window, adapt_blend_bars};
use crate::planner::{PlanReply, PlanRequest, QueueItem};
use crate::script::{
    self, BEATS_PER_BAR, Compiled, Style, TimedEvent, crossfader_role_value, pick_style,
    reset_strip, settle_script,
};
use crate::settings::AutoDjSettings;
use std::collections::HashSet;
use wheelsync_audio::dsp::{crossfader_gains, fader_gain};
use wheelsync_audio::{EngineSnapshot, InputCounts};
use wheelsync_core::{ControlEvent, DeckId, DeckState, NUM_DECKS, SyncAction, TransportAction};

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Enable,
    Disable,
    Resume,
    /// Remove the queue entry at this index (and don't suggest it again this session).
    Skip(usize),
    /// Move a queue entry; it becomes pinned.
    Move {
        from: usize,
        to: usize,
    },
    SetSettings(AutoDjSettings),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Send to the engine as automation.
    Control(ControlEvent),
    /// Load a library track on a deck (off-thread); report back with
    /// [`Conductor::loaded`].
    Load {
        deck: DeckId,
        track_id: i64,
    },
    Plan(PlanRequest),
    Notice {
        text: String,
        warning: bool,
    },
    SaveSettings(AutoDjSettings),
}

pub use crate::phrase::DeckInfo;

/// Tracks played this session that are never picked again, at least (the
/// `recent_tracks` setting can make it more), and that artist repeats are checked against.
pub const HISTORY_RING: usize = 20;

pub struct Tick<'a> {
    pub snap: &'a EngineSnapshot,
    pub input: InputCounts,
    pub info: [Option<DeckInfo>; NUM_DECKS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Off,
    /// Loading the first track.
    Starting,
    /// A track plays; the next one is being prepared (or there is none).
    Playing,
    /// Next track cued and beat-locked, waiting for the boundary.
    Armed,
    Mixing,
    /// Finishing a mix left half-done by a manual takeover.
    Settling,
    /// Suspended by human input (ghost mode: still planning).
    Paused,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MixStatus {
    pub title: String,
    /// `None` when settling.
    pub style: Option<Style>,
    pub total_bars: u32,
    /// Bars until the incoming track starts (armed or pre-roll).
    pub bars_until_start: Option<u32>,
    /// Bars until the mix is over (once it has started).
    pub bars_left: Option<u32>,
    /// 0..=100, in whole beats.
    pub progress_pct: u8,
    /// False when the track was too short for a phrase boundary (bar fallback).
    pub on_phrase: bool,
}

/// Everything the panel shows.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoDjStatus {
    pub phase: Phase,
    pub main: Option<DeckId>,
    pub mix: Option<MixStatus>,
    pub queue: Vec<QueueItem>,
    pub message: Option<String>,
    pub settings: AutoDjSettings,
    pub played: usize,
}

impl AutoDjStatus {
    pub fn enabled(&self) -> bool {
        self.phase != Phase::Off
    }

    /// One line for the top bar / panel header.
    pub fn headline(&self) -> String {
        let style = |m: &MixStatus| m.style.map_or("settle", |s| s.label());
        match (self.phase, &self.mix) {
            (Phase::Off, _) => "Auto-DJ off".into(),
            (Phase::Starting, _) => "Auto-DJ starting…".into(),
            (Phase::Paused, _) => "Auto-DJ paused — resume?".into(),
            (Phase::Mixing | Phase::Settling, Some(m)) => match (m.bars_until_start, m.bars_left) {
                (Some(b), _) => format!("Now: {} into next track in {b} bars", style(m)),
                (_, Some(b)) => format!("Now: transitioning ({b} bars left)"),
                _ => "Now: transitioning".into(),
            },
            (Phase::Armed, Some(m)) => format!(
                "Next mix in {} bars · {}",
                m.bars_until_start.unwrap_or(0),
                style(m)
            ),
            (Phase::Playing, _) if self.queue.is_empty() => "Playing — nothing queued".into(),
            (Phase::Playing, _) => "Playing — preparing next track".into(),
            _ => "Auto-DJ on".into(),
        }
    }
}

/// Largest clock step between ticks that still counts as continuous playback (beats).
const MAX_STEP_BEATS: f64 = 2.0;
/// Bars a resumed half-mix is settled over.
const SETTLE_BARS: f32 = 2.0;

#[derive(Debug, Clone)]
struct Mix {
    out: DeckId,
    inc: DeckId,
    /// Track on the outgoing deck when this mix was planned.
    out_track: Option<u64>,
    /// `None` when settling a half-finished manual mix.
    item: Option<QueueItem>,
    style: Option<Style>,
    timeline: Vec<TimedEvent>,
    next: usize,
    /// Outgoing-grid beat of the boundary (for settles: main-grid beat).
    boundary: f64,
    pre_beats: f64,
    post_beats: f64,
    out_grid: Grid,
    in_grid: Grid,
    /// Incoming-grid beat where the post-boundary clock is zero.
    in_origin: f64,
    started: bool,
    fired_any: bool,
    last_clock: Option<f64>,
    on_phrase: bool,
    total_bars: u32,
}

impl Mix {
    fn clock(&self, snap: &EngineSnapshot) -> f64 {
        if self.started {
            self.in_grid
                .beat_at(snap.decks[self.inc.index()].position_s)
                - self.in_origin
        } else {
            self.out_grid
                .beat_at(snap.decks[self.out.index()].position_s)
                - self.boundary
        }
    }

    /// Send every event the clock has reached. Returns `false` (and sends nothing) if the
    /// clock jumped — a seek, a loop — instead of moving on smoothly.
    fn fire(&mut self, snap: &EngineSnapshot, out: &mut Vec<Action>) -> bool {
        let mut c = self.clock(snap);
        let Some(last) = self.last_clock else {
            self.last_clock = Some(c);
            return true;
        };
        if c < last - 0.25 || c - last > MAX_STEP_BEATS {
            self.last_clock = Some(c);
            return false;
        }
        while let Some(e) = self.timeline.get(self.next) {
            if e.beat > c {
                break;
            }
            out.push(Action::Control(e.ev));
            self.next += 1;
            self.fired_any = true;
            let more_at_or_before_zero =
                self.timeline.get(self.next).is_some_and(|n| n.beat <= 0.0);
            if !self.started && self.item.is_some() && e.beat >= 0.0 && !more_at_or_before_zero {
                // The incoming deck has just been started: from here on its own grid is
                // the clock, which reads zero until the start reaches the audio thread.
                self.started = true;
                c = 0.0;
            }
        }
        self.last_clock = Some(c);
        true
    }

    fn done(&self) -> bool {
        self.next >= self.timeline.len()
    }

    fn status(&self, snap: &EngineSnapshot) -> MixStatus {
        let c = self.clock(snap).floor();
        let total = self.pre_beats + self.post_beats;
        let bar = self.out_grid.bar_beats();
        let until =
            (!self.started && self.item.is_some()).then(|| (-c / bar).ceil().max(0.0) as u32);
        let left = self
            .started
            .then(|| ((self.post_beats - c) / bar).ceil().max(0.0) as u32);
        let pos = (c + self.pre_beats).max(0.0);
        MixStatus {
            title: self.item.as_ref().map_or_else(String::new, |i| i.label()),
            style: self.style,
            total_bars: self.total_bars,
            bars_until_start: until,
            bars_left: left,
            progress_pct: if total > 0.0 {
                (pos / total * 100.0).clamp(0.0, 100.0) as u8
            } else {
                0
            },
            on_phrase: self.on_phrase,
        }
    }
}

#[derive(Debug, Clone)]
enum Prep {
    None,
    Loading { deck: DeckId, id: i64, done: bool },
    Armed(Box<Mix>),
}

#[derive(Debug, Clone)]
enum Mode {
    Off,
    Starting {
        deck: DeckId,
        loading: Option<(i64, bool)>,
    },
    Running {
        main: DeckId,
        prep: Prep,
    },
    Mixing(Box<Mix>),
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Glide {
    deck: DeckId,
    from: f32,
    start_beat: f64,
    bars: u32,
    last_step: i64,
}

pub struct Conductor {
    settings: AutoDjSettings,
    mode: Mode,
    queue: Vec<QueueItem>,
    history: Vec<i64>,
    skipped: HashSet<i64>,
    next_plan_id: u64,
    /// Outstanding plan request: id, and whether it replaces the unpinned queue.
    pending_plan: Option<(u64, bool)>,
    /// The planner had nothing more to offer for the current queue.
    starved: bool,
    /// Track the queue continues from (to re-plan when the human plays something else).
    plan_seed: Option<u64>,
    last_input: Option<InputCounts>,
    last_style: Option<Style>,
    set_start_s: Option<f64>,
    message: Option<String>,
    glide: Option<Glide>,
    /// Start a tempo glide on this deck at the next tick (set when a mix finishes).
    pending_glide: Option<DeckId>,
    out: Vec<Action>,
}

fn now_s(snap: &EngineSnapshot) -> f64 {
    snap.frames_rendered as f64 / snap.sample_rate.max(1) as f64
}

/// The deck people are hearing: playing, loaded, and loudest through fader × crossfader.
pub fn audible_deck(snap: &EngineSnapshot) -> Option<DeckId> {
    let (xa, xb) = crossfader_gains(snap.mixer.crossfader, snap.mixer.curve);
    let weight = |d: DeckId| {
        let s = &snap.decks[d.index()];
        if !s.playing || s.track_id.is_none() {
            return 0.0;
        }
        let x = if d == DeckId::A { xa } else { xb };
        fader_gain(snap.mixer.channels[d.index()].fader) * x
    };
    let (a, b) = (weight(DeckId::A), weight(DeckId::B));
    if a.max(b) < 0.01 {
        return None;
    }
    if (a - b).abs() < 0.1 {
        // About as loud as each other (mid-mix): the one with more track left is the
        // one the mix is heading to.
        let left = |d: DeckId| {
            let s = &snap.decks[d.index()];
            s.duration_s - s.position_s
        };
        return Some(if left(DeckId::B) > left(DeckId::A) {
            DeckId::B
        } else {
            DeckId::A
        });
    }
    Some(if b > a { DeckId::B } else { DeckId::A })
}

fn at_end(d: &DeckState) -> bool {
    d.track_id.is_some() && !d.playing && d.duration_s > 0.0 && d.position_s >= d.duration_s - 0.05
}

/// Where to cue a track: its phrase origin (first real downbeat at or after where the
/// music starts) when known, else the first bar line of `grid` at its audible start.
fn cue_for(grid: Option<Grid>, info: Option<&DeckInfo>) -> f64 {
    match (grid, info.and_then(|i| i.phrase_origin_s)) {
        // `Grid::musical` put the grid origin on it (snapped to the deck's beats).
        (Some(g), Some(_)) => {
            let bar_s = g.bar_beats() * g.beat_s();
            let mut t = g.offset_s;
            while t < -1e-9 {
                t += bar_s;
            }
            t.max(0.0)
        }
        (None, Some(origin)) => origin.max(0.0),
        _ => phrase::cue_point(grid, info.map_or(0.0, |i| i.audible_start_s)),
    }
}

impl Conductor {
    pub fn new(settings: AutoDjSettings) -> Conductor {
        Conductor {
            settings: settings.sanitized(),
            mode: Mode::Off,
            queue: vec![],
            history: vec![],
            skipped: HashSet::new(),
            next_plan_id: 1,
            pending_plan: None,
            starved: false,
            plan_seed: None,
            last_input: None,
            last_style: None,
            set_start_s: None,
            message: None,
            glide: None,
            pending_glide: None,
            out: vec![],
        }
    }

    pub fn settings(&self) -> &AutoDjSettings {
        &self.settings
    }

    pub fn queue(&self) -> &[QueueItem] {
        &self.queue
    }

    pub fn history(&self) -> &[i64] {
        &self.history
    }

    pub fn phase(&self) -> Phase {
        match &self.mode {
            Mode::Off => Phase::Off,
            Mode::Starting { .. } => Phase::Starting,
            Mode::Running {
                prep: Prep::Armed(m),
                ..
            } if !m.fired_any => Phase::Armed,
            Mode::Running { .. } => Phase::Playing,
            Mode::Mixing(m) if m.item.is_none() => Phase::Settling,
            Mode::Mixing(_) => Phase::Mixing,
            Mode::Suspended => Phase::Paused,
        }
    }

    pub fn status(&self, snap: &EngineSnapshot) -> AutoDjStatus {
        let (main, mix) = match &self.mode {
            Mode::Running { main, prep } => (
                Some(*main),
                match prep {
                    Prep::Armed(m) => Some(m.status(snap)),
                    _ => None,
                },
            ),
            Mode::Mixing(m) => (Some(m.inc), Some(m.status(snap))),
            Mode::Starting { deck, .. } => (Some(*deck), None),
            _ => (None, None),
        };
        AutoDjStatus {
            phase: self.phase(),
            main,
            mix,
            queue: self.queue.clone(),
            message: self.message.clone(),
            settings: self.settings.clone(),
            played: self.history.len(),
        }
    }

    fn control(&mut self, ev: ControlEvent) {
        self.out.push(Action::Control(ev));
    }

    fn notice(&mut self, text: impl Into<String>, warning: bool) {
        self.out.push(Action::Notice {
            text: text.into(),
            warning,
        });
    }

    // ------------------------------------------------------------------ commands

    pub fn command(&mut self, cmd: Command, snap: &EngineSnapshot) -> Vec<Action> {
        match cmd {
            Command::Enable => {
                if matches!(self.mode, Mode::Off) {
                    self.set_start_s = Some(now_s(snap));
                    self.message = None;
                    self.starved = false;
                    self.take_over(snap);
                    let name = match &self.mode {
                        Mode::Starting { .. } => "starting a set".to_owned(),
                        _ => "mixing from what's playing".to_owned(),
                    };
                    self.notice(format!("Auto-DJ on — {name}"), false);
                }
            }
            Command::Disable => {
                if !matches!(self.mode, Mode::Off) {
                    self.mode = Mode::Off;
                    self.glide = None;
                    self.notice("Auto-DJ off", false);
                }
            }
            Command::Resume => {
                if matches!(self.mode, Mode::Suspended) {
                    self.message = None;
                    self.take_over(snap);
                    self.notice("Auto-DJ resumed", false);
                }
            }
            Command::Skip(i) => {
                if i < self.queue.len() && !self.is_mixing(self.queue[i].id) {
                    let item = self.queue.remove(i);
                    self.skipped.insert(item.id);
                    self.cancel_prep_of(item.id);
                    self.starved = false;
                }
            }
            Command::Move { from, to } => {
                if from < self.queue.len() && to < self.queue.len() && from != to {
                    let head = self.queue.first().map(|q| q.id);
                    let mut item = self.queue.remove(from);
                    item.pinned = true;
                    self.queue.insert(to, item);
                    if let Some(h) = head
                        && self.queue.first().map(|q| q.id) != Some(h)
                    {
                        self.cancel_prep_of(h);
                    }
                }
            }
            Command::SetSettings(s) => {
                let s = s.sanitized();
                if s != self.settings {
                    self.settings = s.clone();
                    self.out.push(Action::SaveSettings(s));
                    // Re-arm with the new style/length if the mix hasn't begun.
                    if let Mode::Running { prep, .. } = &mut self.mode
                        && let Prep::Armed(m) = prep
                        && !m.fired_any
                    {
                        let id = m.item.as_ref().map_or(0, |i| i.id);
                        *prep = Prep::Loading {
                            deck: m.inc,
                            id,
                            done: true,
                        };
                    }
                    if !matches!(self.mode, Mode::Off) {
                        self.request_plan(snap, true);
                    }
                }
            }
        }
        std::mem::take(&mut self.out)
    }

    fn is_mixing(&self, id: i64) -> bool {
        match &self.mode {
            Mode::Mixing(m) => m.item.as_ref().is_some_and(|i| i.id == id),
            Mode::Running {
                prep: Prep::Armed(m),
                ..
            } => m.fired_any && m.item.as_ref().is_some_and(|i| i.id == id),
            _ => false,
        }
    }

    /// Forget a prepared (not yet mixing) next track.
    fn cancel_prep_of(&mut self, id: i64) {
        if let Mode::Running { prep, .. } = &mut self.mode {
            let matches = match prep {
                Prep::Loading { id: p, .. } => *p == id,
                Prep::Armed(m) => !m.fired_any && m.item.as_ref().is_some_and(|i| i.id == id),
                Prep::None => false,
            };
            if matches {
                *prep = Prep::None;
            }
        }
        if let Mode::Starting { loading, .. } = &mut self.mode
            && loading.is_some_and(|(l, _)| l == id)
        {
            *loading = None; // load the new head instead
        }
    }

    /// Take charge of whatever is going on (enable / resume).
    fn take_over(&mut self, snap: &EngineSnapshot) {
        self.glide = None;
        let Some(main) = audible_deck(snap) else {
            let deck = DeckId::ALL
                .into_iter()
                .find(|d| !snap.decks[d.index()].playing)
                .unwrap_or(DeckId::A);
            self.mode = Mode::Starting {
                deck,
                loading: None,
            };
            self.request_plan(snap, true);
            return;
        };
        let other = main.other();
        let o = &snap.decks[other.index()];
        if o.playing && o.track_id.is_some() {
            // Half-finished manual mix: settle it onto the main deck from the next bar.
            let grid = Grid::of_deck_or_nominal(&snap.decks[main.index()]);
            let now = grid.beat_at(snap.decks[main.index()].position_s);
            let boundary = ((now + 1.0) / BEATS_PER_BAR).ceil() * BEATS_PER_BAR;
            let from = crossfader_role_value(snap.mixer.crossfader, other);
            let c = script::compile(&settle_script(from, SETTLE_BARS), 0.0, other, main);
            self.mode = Mode::Mixing(Box::new(Mix {
                out: other,
                inc: main,
                out_track: o.track_id,
                item: None,
                style: None,
                timeline: c.timeline,
                next: 0,
                boundary,
                pre_beats: 0.0,
                post_beats: c.post_beats,
                out_grid: grid,
                in_grid: grid,
                in_origin: boundary,
                started: true,
                fired_any: false,
                last_clock: None,
                on_phrase: false,
                total_bars: SETTLE_BARS as u32,
            }));
        } else {
            self.mode = Mode::Running {
                main,
                prep: Prep::None,
            };
        }
        self.request_plan(snap, true);
    }

    // ------------------------------------------------------------------ planning

    fn request_plan(&mut self, snap: &EngineSnapshot, replace: bool) {
        let prepped = self.prepped_id();
        let kept: Vec<&QueueItem> = if replace {
            self.queue
                .iter()
                .filter(|q| q.pinned || Some(q.id) == prepped)
                .collect()
        } else {
            self.queue.iter().collect()
        };
        let count = (self.settings.queue_len as usize).saturating_sub(kept.len());
        let main = self.main_deck().or_else(|| audible_deck(snap));
        let main_track = main.and_then(|d| snap.decks[d.index()].track_id);
        let seed_track = kept.last().map(|q| q.id).or(main_track.map(|t| t as i64));
        let seed_bpm = match (kept.is_empty(), main) {
            (true, Some(d)) if self.settings.tempo_return_bars == 0 => {
                snap.decks[d.index()].effective_bpm()
            }
            _ => None,
        };
        let recent = (self.settings.recent_tracks as usize).max(HISTORY_RING);
        let mut exclude: Vec<i64> = self.history.iter().rev().take(recent).copied().collect();
        let ring = self.history.len().saturating_sub(HISTORY_RING);
        let recent_played = self.history[ring..].to_vec();
        exclude.extend(self.queue.iter().map(|q| q.id));
        exclude.extend(self.skipped.iter().copied());
        exclude.extend(
            snap.decks
                .iter()
                .filter_map(|d| d.track_id.map(|t| t as i64)),
        );
        if let Mode::Mixing(m) = &self.mode
            && let Some(i) = &m.item
        {
            exclude.push(i.id);
        }
        let remaining = main.map_or(0.0, |d| {
            let s = &snap.decks[d.index()];
            (s.duration_s - s.position_s).max(0.0)
        });
        let ahead: f64 = kept.iter().map(|q| q.duration_s).sum();
        let elapsed_s =
            self.set_start_s.map_or(0.0, |t| (now_s(snap) - t).max(0.0)) + remaining + ahead;
        let id = self.next_plan_id;
        self.next_plan_id += 1;
        self.pending_plan = Some((id, replace));
        self.plan_seed = main_track;
        self.out.push(Action::Plan(PlanRequest {
            id,
            seed_track,
            seed_bpm,
            exclude,
            count,
            settings: self.settings.clone(),
            elapsed_s,
            recent: recent_played,
        }));
    }

    fn prepped_id(&self) -> Option<i64> {
        match &self.mode {
            Mode::Running {
                prep: Prep::Loading { id, .. },
                ..
            } => Some(*id),
            Mode::Running {
                prep: Prep::Armed(m),
                ..
            } => m.item.as_ref().map(|i| i.id),
            Mode::Starting {
                loading: Some((id, _)),
                ..
            } => Some(*id),
            _ => None,
        }
    }

    fn main_deck(&self) -> Option<DeckId> {
        match &self.mode {
            Mode::Running { main, .. } => Some(*main),
            Mode::Mixing(m) => Some(m.inc),
            _ => None,
        }
    }

    /// A plan came back from the planner.
    pub fn planned(&mut self, reply: PlanReply) -> Vec<Action> {
        let Some((id, replace)) = self.pending_plan else {
            return vec![];
        };
        if reply.id != id {
            return vec![];
        }
        self.pending_plan = None;
        if replace {
            let prepped = self.prepped_id();
            self.queue.retain(|q| q.pinned || Some(q.id) == prepped);
        }
        let asked = (self.settings.queue_len as usize).saturating_sub(self.queue.len());
        let got = reply.items.len();
        for item in reply.items {
            if !self.queue.iter().any(|q| q.id == item.id) {
                self.queue.push(item);
            }
        }
        self.queue.truncate(self.settings.queue_len as usize);
        self.starved = got < asked;
        if reply.pool_size > 0 && got == 0 && asked > 0 && self.queue.is_empty() {
            self.message = Some(if reply.limited {
                format!(
                    "Nothing left within ±{} % tempo — widen the tempo window or allow tempo jumps",
                    self.settings.bpm_window_pct
                )
            } else {
                "Nothing left to queue: every track was played recently, queued or skipped".into()
            });
        } else if self
            .message
            .as_deref()
            .is_some_and(|m| m.starts_with("Nothing left"))
        {
            self.message = None;
        }
        if reply.pool_size == 0 {
            self.message = Some(match self.settings.source {
                crate::settings::QueueSource::Library => {
                    "The library has no playable tracks".into()
                }
                crate::settings::QueueSource::Crate(_) => {
                    "The chosen crate has no playable tracks".into()
                }
            });
        } else if self
            .message
            .as_deref()
            .is_some_and(|m| m.contains("no playable"))
        {
            self.message = None;
        }
        std::mem::take(&mut self.out)
    }

    /// A load requested with [`Action::Load`] finished.
    pub fn loaded(
        &mut self,
        deck: DeckId,
        track_id: i64,
        result: Result<(), String>,
    ) -> Vec<Action> {
        let expected = match &self.mode {
            Mode::Starting {
                deck: d,
                loading: Some((id, _)),
            } => *d == deck && *id == track_id,
            Mode::Running {
                prep: Prep::Loading { deck: d, id, .. },
                ..
            } => *d == deck && *id == track_id,
            _ => false,
        };
        if !expected {
            return vec![];
        }
        match (&mut self.mode, &result) {
            (
                Mode::Starting {
                    loading: Some((_, done)),
                    ..
                },
                Ok(()),
            )
            | (
                Mode::Running {
                    prep: Prep::Loading { done, .. },
                    ..
                },
                Ok(()),
            ) => *done = true,
            (Mode::Starting { loading, .. }, Err(_)) => *loading = None,
            (Mode::Running { prep, .. }, Err(_)) => *prep = Prep::None,
            _ => {}
        }
        if let Err(e) = result {
            let title = self
                .queue
                .iter()
                .find(|q| q.id == track_id)
                .map_or_else(|| format!("track {track_id}"), |q| q.label());
            tracing::warn!("Auto-DJ: could not load {title}: {e}");
            self.queue.retain(|q| q.id != track_id);
            self.skipped.insert(track_id);
            self.starved = false;
            self.message = Some(format!("Skipped {title}: it could not be loaded"));
        }
        std::mem::take(&mut self.out)
    }

    // ------------------------------------------------------------------ tick

    pub fn tick(&mut self, t: &Tick) -> Vec<Action> {
        let snap = t.snap;
        let touched = self
            .last_input
            .map(|l| {
                (
                    t.input.decks_touched_since(&l),
                    t.input.crossfader_touched_since(&l),
                )
            })
            .unwrap_or(([false; NUM_DECKS], false));
        self.last_input = Some(t.input);

        // Human override.
        let driven: Option<([bool; NUM_DECKS], bool)> = match &self.mode {
            Mode::Mixing(_) => Some(([true; NUM_DECKS], true)),
            Mode::Running {
                prep: Prep::Armed(m),
                ..
            } if m.fired_any => Some(([true; NUM_DECKS], true)),
            Mode::Running {
                prep: Prep::Loading { deck, .. },
                ..
            } => Some((std::array::from_fn(|i| i == deck.index()), false)),
            Mode::Running {
                prep: Prep::Armed(m),
                ..
            } => Some((std::array::from_fn(|i| i == m.inc.index()), false)),
            Mode::Starting {
                deck,
                loading: Some(_),
            } => Some((std::array::from_fn(|i| i == deck.index()), false)),
            _ => None,
        };
        if let Some((decks, xf)) = driven {
            let hit = DeckId::ALL
                .into_iter()
                .find(|d| decks[d.index()] && touched.0[d.index()]);
            if let Some(d) = hit {
                self.suspend(format!("you took over deck {d}"));
            } else if xf && touched.1 {
                self.suspend("you took over the crossfader".to_owned());
            }
        }
        if let (Some(g), Some(main)) = (self.glide, self.main_deck())
            && (touched.0[main.index()] || g.deck != main)
        {
            self.glide = None; // the DJ is riding the pitch: leave it to them
        }

        match std::mem::replace(&mut self.mode, Mode::Off) {
            Mode::Off => {}
            Mode::Suspended => {
                self.mode = Mode::Suspended;
                // Ghost mode: keep the queue following whatever is audible.
                let audible = audible_deck(snap).and_then(|d| snap.decks[d.index()].track_id);
                if audible.is_some() && audible != self.plan_seed && self.pending_plan.is_none() {
                    self.request_plan(snap, true);
                }
            }
            Mode::Starting { deck, loading } => self.tick_starting(t, deck, loading),
            Mode::Running { main, prep } => self.tick_running(t, main, prep),
            Mode::Mixing(m) => self.tick_mixing(t, m),
        }

        if !matches!(self.mode, Mode::Off | Mode::Suspended)
            && self.pending_plan.is_none()
            && !self.starved
            && self.queue.len() < self.settings.queue_len as usize
        {
            self.request_plan(snap, false);
        }
        self.tick_glide(snap);
        std::mem::take(&mut self.out)
    }

    fn suspend(&mut self, why: String) {
        self.mode = Mode::Suspended;
        self.glide = None;
        self.message = Some(format!(
            "Paused: {why}. Auto-DJ keeps planning; resume when ready."
        ));
        self.notice(
            format!("Auto-DJ paused — {why}. Resume on the desktop."),
            true,
        );
    }

    fn tick_starting(&mut self, t: &Tick, deck: DeckId, loading: Option<(i64, bool)>) {
        let snap = t.snap;
        self.mode = Mode::Starting { deck, loading };
        let Some((id, done)) = loading else {
            if let Some(head) = self.queue.first() {
                let id = head.id;
                self.out.push(Action::Load { deck, track_id: id });
                self.mode = Mode::Starting {
                    deck,
                    loading: Some((id, false)),
                };
            }
            return;
        };
        let d = &snap.decks[deck.index()];
        if !done || d.track_id != Some(id as u64) {
            return;
        }
        let item = self
            .queue
            .iter()
            .position(|q| q.id == id)
            .map(|i| self.queue.remove(i));
        let info = t.info[deck.index()]
            .as_ref()
            .filter(|i| i.track_id == id as u64);
        let cue = cue_for(Grid::musical(d, info), info);
        for ev in reset_strip(deck) {
            self.control(ev);
        }
        self.control(ControlEvent::Sync {
            deck,
            action: SyncAction::Disable,
        });
        self.control(ControlEvent::Pitch {
            deck,
            position: 0.0,
            range_pct: d.pitch_range_pct,
        });
        self.control(ControlEvent::Seek {
            deck,
            position_s: cue,
        });
        if snap.mixer.channels[deck.index()].fader < 0.05 {
            self.control(ControlEvent::ChannelFader { deck, value: 1.0 });
        }
        self.control(ControlEvent::Crossfader {
            position: script::crossfader_position(1.0, deck.other()),
        });
        self.control(ControlEvent::Transport {
            deck,
            action: TransportAction::Play,
        });
        self.history.push(id);
        self.starved = false;
        if let Some(i) = item {
            // The "Auto-DJ on" toast already went out: log only (one toast per change).
            tracing::info!("Auto-DJ started: {}", i.label());
        }
        self.mode = Mode::Running {
            main: deck,
            prep: Prep::None,
        };
    }

    fn tick_running(&mut self, t: &Tick, main: DeckId, prep: Prep) {
        let snap = t.snap;
        let inc = main.other();
        let m = &snap.decks[main.index()];
        self.mode = Mode::Running {
            main,
            prep: prep.clone(),
        };
        match prep {
            Prep::None => {
                if snap.decks[inc.index()].playing {
                    return; // someone is using the other deck; wait
                }
                let Some(head) = self.queue.first() else {
                    if at_end(m) {
                        self.message = Some("Set finished — nothing left to play".into());
                    }
                    return;
                };
                let id = head.id;
                self.out.push(Action::Load {
                    deck: inc,
                    track_id: id,
                });
                self.mode = Mode::Running {
                    main,
                    prep: Prep::Loading {
                        deck: inc,
                        id,
                        done: false,
                    },
                };
            }
            Prep::Loading { deck, id, done } => {
                if !done || snap.decks[deck.index()].track_id != Some(id as u64) {
                    return;
                }
                let Some(item) = self.queue.iter().find(|q| q.id == id).cloned() else {
                    self.mode = Mode::Running {
                        main,
                        prep: Prep::None,
                    };
                    return;
                };
                let mix = self.arm(t, main, deck, item);
                self.mode = Mode::Running {
                    main,
                    prep: Prep::Armed(Box::new(mix)),
                };
            }
            Prep::Armed(mut mix) => {
                let incoming = &snap.decks[mix.inc.index()];
                let id = mix.item.as_ref().map(|i| i.id as u64);
                if incoming.track_id != id {
                    self.suspend(format!("deck {} was loaded by hand", mix.inc));
                    return;
                }
                if m.track_id != mix.out_track && !mix.fired_any {
                    // A different track was loaded on the playing deck: plan around it.
                    let id = mix.item.as_ref().map_or(0, |i| i.id);
                    self.mode = Mode::Running {
                        main,
                        prep: Prep::Loading {
                            deck: mix.inc,
                            id,
                            done: true,
                        },
                    };
                    return;
                }
                if at_end(m) && !mix.fired_any {
                    // The playing track ran out before the boundary: start now, as a cut.
                    self.emergency_start(main, &mix);
                    return;
                }
                if !mix.fire(snap, &mut self.out) {
                    // The outgoing deck jumped (seek, loop): choose the boundary again.
                    if mix.fired_any {
                        self.suspend("the playing deck jumped".into());
                        return;
                    }
                    self.rearm_boundary(t, &mut mix);
                }
                if mix.fired_any {
                    self.begin_mix(&mix);
                    self.after_fire(mix);
                } else {
                    self.mode = Mode::Running {
                        main,
                        prep: Prep::Armed(mix),
                    };
                }
            }
        }
    }

    /// First event of a mix went out: the track leaves the queue.
    fn begin_mix(&mut self, mix: &Mix) {
        if let Some(item) = &mix.item {
            self.queue.retain(|q| q.id != item.id);
            self.starved = false;
            if let Some(s) = mix.style {
                self.last_style = Some(s);
            }
            self.notice(
                format!(
                    "Auto-DJ: mixing into {} ({}, {} bars)",
                    item.label(),
                    mix.style.map_or("", |s| s.label()),
                    mix.total_bars
                ),
                false,
            );
        }
    }

    fn tick_mixing(&mut self, t: &Tick, mut mix: Box<Mix>) {
        let snap = t.snap;
        if let Some(item) = &mix.item
            && snap.decks[mix.inc.index()].track_id != Some(item.id as u64)
        {
            self.suspend(format!("deck {} was loaded by hand", mix.inc));
            return;
        }
        if !mix.fire(snap, &mut self.out) {
            self.suspend("a deck jumped mid-mix".into());
            return;
        }
        self.after_fire(mix);
    }

    fn after_fire(&mut self, mix: Box<Mix>) {
        if mix.done() {
            self.finish(&mix);
        } else {
            self.mode = Mode::Mixing(mix);
        }
    }

    fn finish(&mut self, mix: &Mix) {
        for ev in reset_strip(mix.out) {
            self.control(ev);
        }
        self.control(ControlEvent::Transport {
            deck: mix.out,
            action: TransportAction::Pause,
        });
        self.control(ControlEvent::Sync {
            deck: mix.inc,
            action: SyncAction::Disable,
        });
        if let Some(item) = &mix.item {
            self.history.push(item.id);
            self.glide = None;
            self.pending_glide = Some(mix.inc);
        }
        self.mode = Mode::Running {
            main: mix.inc,
            prep: Prep::None,
        };
    }

    /// Start the incoming track immediately (the outgoing one ended early).
    fn emergency_start(&mut self, main: DeckId, mix: &Mix) {
        let inc = mix.inc;
        self.control(ControlEvent::Transport {
            deck: inc,
            action: TransportAction::Play,
        });
        for ev in reset_strip(inc) {
            self.control(ev);
        }
        self.control(ControlEvent::Crossfader {
            position: script::crossfader_position(1.0, main),
        });
        let cut = Mix {
            timeline: vec![],
            next: 0,
            ..mix.clone()
        };
        self.begin_mix(&cut);
        self.finish(&cut);
    }

    fn arm(&mut self, t: &Tick, main: DeckId, inc: DeckId, item: QueueItem) -> Mix {
        let snap = t.snap;
        let (o, i) = (&snap.decks[main.index()], &snap.decks[inc.index()]);
        let out_info = t.info[main.index()]
            .as_ref()
            .filter(|x| Some(x.track_id) == o.track_id);
        let in_info = t.info[inc.index()]
            .as_ref()
            .filter(|x| x.track_id == item.id as u64);
        // Grids from each track's real bar 1 (phrase origin), when its meter is known.
        let out_grid = Grid::musical(o, out_info);
        let in_grid = Grid::musical(i, in_info);
        let can_beatmatch = out_grid.is_some() && in_grid.is_some();
        let seed = (o.track_id.unwrap_or(0) << 32) ^ item.id as u64;
        let style = pick_style(self.settings.style, self.last_style, seed, can_beatmatch);
        // The incoming track starts on its first downbeat.
        let cue_s = cue_for(in_grid, in_info);
        let out_grid_n = out_grid.unwrap_or(Grid::nominal(0.0));
        // Without a grid on the incoming track, count its beats at the playing tempo.
        let in_grid_n = in_grid.unwrap_or(Grid {
            bpm: o.effective_bpm().map_or(phrase::NOMINAL_BPM, |b| b as f64),
            ..Grid::nominal(cue_s)
        });
        // Blend length: shorter for bigger tempo changes, capped by the incoming intro.
        let tempo_delta_pct = match (o.effective_bpm(), i.original_bpm) {
            (Some(a), Some(b)) if can_beatmatch && b > 0.0 => (a / b - 1.0) * 100.0,
            _ => 0.0,
        };
        let intro = in_info.and_then(|x| {
            let skip = (in_grid_n.beat_at(cue_s) / in_grid_n.bar_beats())
                .round()
                .max(0.0);
            crate::energy::intro_bars(x.bar_energy.get(skip as usize..)?)
        });
        let bars = adapt_blend_bars(self.settings.transition_bars, tempo_delta_pct, intro);
        // Scripts count 4-beat bars; scale so `bars` are bars of the outgoing meter.
        let script_bars = bars as f32 * out_grid_n.bar_beats() as f32 / BEATS_PER_BAR as f32;
        let compiled: Compiled = script::compile(&style.script(), script_bars, main, inc);

        for ev in reset_strip(inc) {
            self.control(ev);
        }
        if can_beatmatch {
            self.control(ControlEvent::Sync {
                deck: inc,
                action: SyncAction::Enable,
            });
        } else {
            self.control(ControlEvent::Sync {
                deck: inc,
                action: SyncAction::Disable,
            });
            self.control(ControlEvent::Pitch {
                deck: inc,
                position: 0.0,
                range_pct: i.pitch_range_pct,
            });
        }
        self.control(ControlEvent::Seek {
            deck: inc,
            position_s: cue_s,
        });
        self.control(ControlEvent::ChannelFader {
            deck: inc,
            value: snap.mixer.channels[main.index()].fader.max(0.05),
        });
        for ev in compiled.setup.clone() {
            self.control(ev);
        }
        let mut mix = Mix {
            out: main,
            inc,
            out_track: o.track_id,
            item: Some(item),
            style: Some(style),
            timeline: compiled.timeline,
            next: 0,
            boundary: 0.0,
            pre_beats: compiled.pre_beats,
            post_beats: compiled.post_beats,
            out_grid: out_grid_n,
            in_grid: in_grid_n,
            in_origin: in_grid_n.beat_at(cue_s),
            started: false,
            fired_any: false,
            last_clock: None,
            on_phrase: true,
            total_bars: bars,
        };
        self.rearm_boundary(t, &mut mix);
        let label = mix.item.as_ref().map_or_else(String::new, |i| i.label());
        let until = mix.status(snap).bars_until_start.unwrap_or(0);
        // Status only (the panel shows it): the one toast per transition is at mix start.
        tracing::info!(
            "Auto-DJ next: {label} — {} over {bars} bars in {until} bars (tempo {tempo_delta_pct:+.1} %, intro {intro:?} bars)",
            style.label()
        );
        mix
    }

    /// (Re)choose where the armed mix starts, from where the outgoing track is now.
    fn rearm_boundary(&mut self, t: &Tick, mix: &mut Mix) {
        let o = &t.snap.decks[mix.out.index()];
        let info = t.info[mix.out.index()]
            .as_ref()
            .filter(|x| Some(x.track_id) == o.track_id);
        let end_s = info.map_or(o.duration_s, |x| x.audible_end_s);
        let bar = mix.out_grid.bar_beats();
        let w = Window {
            now_beat: mix.out_grid.beat_at(o.position_s),
            end_beat: mix.out_grid.beat_at(end_s),
            pre_beats: mix.pre_beats,
            post_beats: mix.post_beats,
            beats_per_bar: bar,
        };
        // Per-bar levels count from the same origin as the musical grid (when the grid
        // is a nominal stand-in, they don't apply).
        let bars: &[f32] = match (info, Grid::of_deck(o)) {
            (Some(x), Some(_)) => &x.bar_energy,
            _ => &[],
        };
        match phrase::plan_boundary_guarded(w, self.settings.phrase_bars, bars) {
            Some(b) => {
                if b.guarded {
                    tracing::info!(
                        "Auto-DJ: the playing track's energy rises at its first-choice phrase; mixing at beat {} instead",
                        b.beat
                    );
                }
                mix.boundary = b.beat;
                mix.on_phrase = b.on_phrase;
            }
            None => {
                // Less than a bar left: the next bar line, wherever the end is.
                mix.boundary = ((w.now_beat + 1.0 + mix.pre_beats) / bar).ceil() * bar;
                mix.on_phrase = false;
            }
        }
        mix.last_clock = None;
    }

    /// Bring the main deck back to its own tempo after a synced blend, one step per beat.
    fn tick_glide(&mut self, snap: &EngineSnapshot) {
        if let Some(deck) = self.pending_glide.take() {
            let d = &snap.decks[deck.index()];
            if self.settings.tempo_return_bars > 0
                && (d.tempo_ratio - 1.0).abs() > 1e-3
                && let Some(grid) = Grid::of_deck(d)
            {
                self.glide = Some(Glide {
                    deck,
                    from: d.tempo_ratio,
                    start_beat: grid.beat_at(d.position_s),
                    bars: self.settings.tempo_return_bars,
                    last_step: -1,
                });
            }
        }
        let Some(mut g) = self.glide else { return };
        let d = &snap.decks[g.deck.index()];
        let Some(grid) = Grid::of_deck(d) else {
            self.glide = None;
            return;
        };
        let beats = (g.bars as f64 * BEATS_PER_BAR).max(1.0);
        let progress = ((grid.beat_at(d.position_s) - g.start_beat) / beats).clamp(0.0, 1.0);
        let step = (progress * beats).floor() as i64;
        if step != g.last_step {
            g.last_step = step;
            let ratio = g.from + (1.0 - g.from) * progress as f32;
            let range = d.pitch_range_pct.max(1);
            self.control(ControlEvent::Pitch {
                deck: g.deck,
                position: ((ratio - 1.0) * 100.0 / range as f32).clamp(-1.0, 1.0),
                range_pct: range,
            });
        }
        self.glide = (progress < 1.0).then_some(g);
    }
}
