//! The engine: two decks, channel strips, crossfader, master bus and headphone cue bus.
//!
//! Threading model:
//! * [`Engine`] is owned by the audio thread (cpal callback or a null/offline renderer)
//!   and only touched through [`Engine::render`].
//! * [`EngineHandle`] (cheap `Clone`) is used everywhere else. Commands go through a
//!   bounded lock-free channel; state comes back as a `Copy` snapshot published with
//!   `try_lock` (the audio thread never blocks — if the lock is contended it simply skips
//!   publishing for that block).
//! * Decoded audio is reference counted. Buffers replaced on the audio thread are sent
//!   back over a "garbage" channel so the (potentially large) deallocation happens on a
//!   non-real-time thread.

use crate::analysis::{self, Waveform};
use crate::cue_tap::{CueSender, CueTap, cue_tap};
use crate::deck::{Deck, DeckAudio, DeckTrack};
use crate::decode::{AudioBuffer, DecodeError, decode_file};
use crate::dsp::{
    DjFilter, Smoothed, ThreeBandEq, crossfader_gains, db_to_gain, fader_gain, soft_clip,
};
use crate::fx::DeckFx;
use crate::master_tap::{DeckFrame, MasterSender, MasterTap, master_tap};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use wheelsync_core::*;

/// Largest chunk processed in one go (larger callbacks are split).
pub const MAX_BLOCK: usize = 512;
const COMMAND_QUEUE: usize = 1024;
const GARBAGE_QUEUE: usize = 16;
const HOT_CUE_QUEUE: usize = 256;
/// Simultaneous cue-bus listeners (one per streaming controller).
const MAX_CUE_TAPS: usize = 8;
/// Simultaneous master recorders (Mix Coach).
const MAX_MASTER_TAPS: usize = 2;
/// Control events buffered for an event log reader (see [`EngineHandle::log_events`]).
const EVENT_LOG_QUEUE: usize = 65_536;
const MAX_COMMANDS_PER_BLOCK: usize = 256;
/// Parameter ramp time for gains.
const RAMP_SECONDS: f32 = 0.005;

/// Metadata + analysis of a prepared track (lives outside the audio thread).
#[derive(Debug, Clone)]
pub struct TrackMeta {
    pub track_id: u64,
    pub title: String,
    pub artist: String,
    pub duration_s: f64,
    pub sample_rate: u32,
    pub bpm: Option<f32>,
    pub beat_offset_s: f64,
    pub key: Option<MusicalKey>,
    /// Where the music starts (first downbeat), seconds; see [`TrackAnalysis::start_offset_s`].
    pub start_offset_s: f64,
    pub detail: Waveform,
    pub overview: Waveform,
}

impl TrackMeta {
    pub fn analysis(&self) -> TrackAnalysis {
        TrackAnalysis {
            bpm: self.bpm,
            beat_offset_s: self.beat_offset_s,
            key: self.key,
            start_offset_s: Some(self.start_offset_s),
        }
    }
}

/// A decoded + analysed track ready to hand to a deck.
#[derive(Debug, Clone)]
pub struct PreparedTrack {
    pub meta: Arc<TrackMeta>,
    pub audio: Arc<AudioBuffer>,
    /// Hot cues to restore on load, seconds.
    pub hot_cues: [Option<f64>; NUM_HOT_CUES],
}

/// Where a track's beat grid and key come from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnalysisSource {
    /// Analyse the audio. A known tempo or key (e.g. user-corrected) overrides the
    /// detected one; the beat phase is always taken from analysis.
    Detect {
        bpm: Option<f32>,
        key: Option<MusicalKey>,
    },
    /// Use a stored result as is. A missing start offset (stored before it existed, or
    /// cleared by a grid edit) is computed from the audio and the stored grid.
    Stored(TrackAnalysis),
}

impl AnalysisSource {
    /// The result always has `start_offset_s` set.
    pub(crate) fn resolve(self, audio: &AudioBuffer) -> TrackAnalysis {
        let mut a = match self {
            AnalysisSource::Stored(a) => a,
            AnalysisSource::Detect { bpm, key } => {
                let beats = analysis::estimate_beats(audio);
                TrackAnalysis {
                    bpm: bpm
                        .filter(|b| Bpm(*b).is_plausible())
                        .or(beats.map(|b| b.bpm)),
                    beat_offset_s: beats.map_or(0.0, |b| b.beat_offset_s),
                    key: key.or_else(|| crate::key::detect_key(audio)),
                    start_offset_s: None,
                }
            }
        };
        if a.start_offset_s.is_none_or(|s| !s.is_finite()) {
            a.start_offset_s = Some(analysis::start_position(audio, a.bpm, a.beat_offset_s));
        }
        a
    }
}

/// A hot cue was stored, moved or cleared by a control event (not by loading a track).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HotCueChange {
    pub track_id: u64,
    pub index: u8,
    /// Seconds; `None` = cleared.
    pub position_s: Option<f64>,
}

/// Beat grid and key of a file, without preparing it for a deck (blocking). A known tempo
/// or key is kept, as in [`AnalysisSource::Detect`].
pub fn analyse_file(
    path: &Path,
    bpm: Option<f32>,
    key: Option<MusicalKey>,
) -> Result<TrackAnalysis, DecodeError> {
    Ok(AnalysisSource::Detect { bpm, key }.resolve(&decode_file(path)?))
}

/// Decode and analyse a file (blocking; run on a worker thread).
pub fn prepare_track(
    path: &Path,
    track_id: u64,
    title: &str,
    artist: &str,
    source: AnalysisSource,
) -> Result<PreparedTrack, DecodeError> {
    let audio = decode_file(path)?;
    Ok(prepare_buffer(audio, track_id, title, artist, source))
}

/// Same as [`prepare_track`] for already-decoded audio.
pub fn prepare_buffer(
    audio: AudioBuffer,
    track_id: u64,
    title: &str,
    artist: &str,
    source: AnalysisSource,
) -> PreparedTrack {
    let grid = source.resolve(&audio);
    let detail = analysis::detail_waveform(&audio);
    let overview = analysis::overview_waveform(&detail);
    let meta = TrackMeta {
        track_id,
        title: title.to_owned(),
        artist: artist.to_owned(),
        duration_s: audio.duration_s(),
        sample_rate: audio.sample_rate,
        bpm: grid.bpm,
        beat_offset_s: grid.beat_offset_s,
        key: grid.key,
        start_offset_s: grid.start_offset_s.unwrap_or(0.0),
        detail,
        overview,
    };
    PreparedTrack {
        meta: Arc::new(meta),
        audio: Arc::new(audio),
        hot_cues: [None; NUM_HOT_CUES],
    }
}

pub enum EngineCommand {
    Control(ControlEvent),
    Load {
        deck: DeckId,
        track: DeckTrack,
    },
    /// Swap the audio of the track playing on `deck` (same track id) without moving the
    /// playhead: see [`Deck::replace_audio`]. Ignored if the deck holds another track.
    Replace {
        deck: DeckId,
        track: DeckTrack,
    },
    Unload(DeckId),
    AddCueTap(CueSender),
    AddMasterTap(MasterSender),
}

/// Things the audio thread is done with, sent back so they are freed elsewhere.
#[allow(dead_code)] // the payloads exist only to be dropped
enum Garbage {
    Track(DeckTrack),
    Audio(DeckAudio),
    Tap(CueSender),
    MasterTap(MasterSender),
}

/// Everything the UI / link needs to mirror, `Copy` so publishing never allocates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineSnapshot {
    pub sample_rate: u32,
    pub decks: [DeckState; NUM_DECKS],
    pub mixer: MixerState,
    pub meters: Meters,
    pub frames_rendered: u64,
    /// The deck is playing a stream and waiting for data at the playhead.
    pub stalled: [bool; NUM_DECKS],
}

/// How many control events people have sent, per thing they touched. Automation (Auto-DJ)
/// sends through [`EngineHandle::control_automation`], which is not counted, so comparing two
/// readings tells whether a person touched a deck or the crossfader in between — whichever
/// surface they used (desktop UI or a controller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputCounts {
    /// Transport, jog, pitch, seek, loops, hot cues, FX, sync and the deck's channel strip
    /// (fader, trim, EQ, filter). Headphone cue is monitoring, not counted.
    pub deck: [u64; NUM_DECKS],
    /// Crossfader position or curve.
    pub crossfader: u64,
}

impl InputCounts {
    /// Decks touched between `earlier` and `self`.
    pub fn decks_touched_since(&self, earlier: &InputCounts) -> [bool; NUM_DECKS] {
        std::array::from_fn(|i| self.deck[i] != earlier.deck[i])
    }

    pub fn crossfader_touched_since(&self, earlier: &InputCounts) -> bool {
        self.crossfader != earlier.crossfader
    }
}

/// Who sent a control event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSource {
    /// A person: desktop UI or a controller ([`EngineHandle::control`]).
    Human,
    /// Automation: the Auto-DJ ([`EngineHandle::control_automation`]).
    Automation,
}

/// A control event as the event log saw it (see [`EngineHandle::log_events`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoggedEvent {
    /// Engine frame counter when the event was queued. The engine applies it at the start
    /// of the next block, so this is accurate to one device buffer.
    pub frame: u64,
    pub source: InputSource,
    pub event: ControlEvent,
}

/// What a control event counts as in [`InputCounts`]. `None`: master/monitoring controls.
enum InputTarget {
    Deck(DeckId),
    Crossfader,
}

fn input_target(ev: &ControlEvent) -> Option<InputTarget> {
    use ControlEvent as C;
    Some(match *ev {
        C::Transport { deck, .. }
        | C::JogTouch { deck, .. }
        | C::Jog { deck, .. }
        | C::Pitch { deck, .. }
        | C::Seek { deck, .. }
        | C::ChannelFader { deck, .. }
        | C::Trim { deck, .. }
        | C::Eq { deck, .. }
        | C::Filter { deck, .. }
        | C::Fx { deck, .. }
        | C::HotCue { deck, .. }
        | C::Loop { deck, .. }
        | C::Sync { deck, .. } => InputTarget::Deck(deck),
        C::Crossfader { .. } | C::CrossfaderCurve { .. } => InputTarget::Crossfader,
        C::MasterVolume { .. } | C::HeadphoneCue { .. } | C::HeadphoneMix { .. } => return None,
    })
}

#[derive(Default)]
struct InputActivity {
    deck: [AtomicU64; NUM_DECKS],
    crossfader: AtomicU64,
}

struct Shared {
    snapshot: Mutex<EngineSnapshot>,
    /// Frames rendered so far (the audio thread stores it every block; lock-free).
    frames: AtomicU64,
    /// Where control events are copied while someone records them.
    event_log: Mutex<Option<Sender<LoggedEvent>>>,
    input: InputActivity,
    loaded: Mutex<[Option<Arc<TrackMeta>>; NUM_DECKS]>,
    garbage_rx: Receiver<Garbage>,
    hot_cue_rx: Receiver<HotCueChange>,
    sample_rate: u32,
}

/// Thread-safe control handle.
#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<EngineCommand>,
    shared: Arc<Shared>,
}

impl EngineHandle {
    /// Queue a command. Returns false if the queue is full (engine stalled).
    pub fn send(&self, cmd: EngineCommand) -> bool {
        match self.tx.try_send(cmd) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                tracing::warn!("engine command queue full; dropping command");
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// Queue a control event from a person (desktop UI, controller). Counted in
    /// [`EngineHandle::human_input`].
    pub fn control(&self, ev: ControlEvent) -> bool {
        let counter = match input_target(&ev) {
            Some(InputTarget::Deck(d)) => Some(&self.shared.input.deck[d.index()]),
            Some(InputTarget::Crossfader) => Some(&self.shared.input.crossfader),
            None => None,
        };
        if let Some(c) = counter {
            c.fetch_add(1, Ordering::Relaxed);
        }
        self.log(ev, InputSource::Human);
        self.send(EngineCommand::Control(ev))
    }

    /// Queue a control event from automation (Auto-DJ). Same path into the engine as
    /// [`EngineHandle::control`], but not counted as human input.
    pub fn control_automation(&self, ev: ControlEvent) -> bool {
        self.log(ev, InputSource::Automation);
        self.send(EngineCommand::Control(ev))
    }

    fn log(&self, event: ControlEvent, source: InputSource) {
        let log = self.shared.event_log.lock().unwrap();
        if let Some(tx) = log.as_ref() {
            let frame = self.shared.frames.load(Ordering::Relaxed);
            let _ = tx.try_send(LoggedEvent {
                frame,
                source,
                event,
            });
        }
    }

    /// Start copying every control event (human and automation) to the returned
    /// receiver, stamped with the engine frame. Replaces any earlier log; drop the
    /// receiver or call [`EngineHandle::stop_event_log`] to stop. Events are dropped if
    /// the reader falls more than 65 536 events behind.
    pub fn log_events(&self) -> Receiver<LoggedEvent> {
        let (tx, rx) = bounded(EVENT_LOG_QUEUE);
        *self.shared.event_log.lock().unwrap() = Some(tx);
        rx
    }

    pub fn stop_event_log(&self) {
        *self.shared.event_log.lock().unwrap() = None;
    }

    /// Frames the engine has rendered so far (lock-free).
    pub fn frames_rendered(&self) -> u64 {
        self.shared.frames.load(Ordering::Relaxed)
    }

    /// Running totals of human control events (see [`InputCounts`]).
    pub fn human_input(&self) -> InputCounts {
        let i = &self.shared.input;
        InputCounts {
            deck: std::array::from_fn(|d| i.deck[d].load(Ordering::Relaxed)),
            crossfader: i.crossfader.load(Ordering::Relaxed),
        }
    }

    pub fn load(&self, deck: DeckId, track: PreparedTrack) -> bool {
        self.collect_garbage();
        let m = &track.meta;
        let deck_track = DeckTrack {
            audio: DeckAudio::Full(track.audio.clone()),
            track_id: m.track_id,
            bpm: m.bpm,
            beat_offset_s: m.beat_offset_s,
            start_s: m.start_offset_s,
            key: m.key,
            hot_cues: track.hot_cues,
        };
        self.shared.loaded.lock().unwrap()[deck.index()] = Some(track.meta.clone());
        self.send(EngineCommand::Load {
            deck,
            track: deck_track,
        })
    }

    /// Load a stream that is still arriving (see [`crate::stream`]) with stored hot cues
    /// (seconds). `meta` has no waveform or grid yet; they come with
    /// [`EngineHandle::replace`] once the file is in.
    pub fn load_stream(
        &self,
        deck: DeckId,
        meta: TrackMeta,
        stream: Arc<crate::stream::StreamBuffer>,
        hot_cues: [Option<f64>; NUM_HOT_CUES],
    ) -> bool {
        self.collect_garbage();
        let deck_track = DeckTrack {
            audio: DeckAudio::Stream(stream),
            track_id: meta.track_id,
            bpm: meta.bpm,
            beat_offset_s: meta.beat_offset_s,
            start_s: meta.start_offset_s,
            key: meta.key,
            hot_cues,
        };
        self.shared.loaded.lock().unwrap()[deck.index()] = Some(Arc::new(meta));
        self.send(EngineCommand::Load {
            deck,
            track: deck_track,
        })
    }

    /// Replace the audio of the track on `deck` with `track` (same id), keeping the playhead,
    /// cues and loop where they are in time — e.g. switch a stream to its downloaded file.
    /// The waveform and grid shown for the deck become `track`'s. Returns false (and does
    /// nothing) if `deck` holds a different track.
    pub fn replace(&self, deck: DeckId, track: PreparedTrack) -> bool {
        self.collect_garbage();
        let m = &track.meta;
        {
            let mut loaded = self.shared.loaded.lock().unwrap();
            let slot = &mut loaded[deck.index()];
            if slot.as_ref().map(|l| l.track_id) != Some(m.track_id) {
                return false;
            }
            *slot = Some(track.meta.clone());
        }
        self.send(EngineCommand::Replace {
            deck,
            track: DeckTrack {
                audio: DeckAudio::Full(track.audio.clone()),
                track_id: m.track_id,
                bpm: m.bpm,
                beat_offset_s: m.beat_offset_s,
                start_s: m.start_offset_s,
                key: m.key,
                hot_cues: track.hot_cues,
            },
        })
    }

    pub fn unload(&self, deck: DeckId) -> bool {
        self.shared.loaded.lock().unwrap()[deck.index()] = None;
        self.send(EngineCommand::Unload(deck))
    }

    /// Latest published state.
    pub fn snapshot(&self) -> EngineSnapshot {
        self.collect_garbage();
        *self.shared.snapshot.lock().unwrap()
    }

    /// Metadata/waveforms of the track most recently loaded on `deck`.
    pub fn track_meta(&self, deck: DeckId) -> Option<Arc<TrackMeta>> {
        self.shared.loaded.lock().unwrap()[deck.index()].clone()
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    /// Start listening to the headphone cue mix (the same signal as
    /// [`Engine::render_with_cue`]). Drop the tap to stop. If the engine has no room for
    /// another listener the tap reports `TapClosed`. `None` if the engine's
    /// command queue is full.
    pub fn tap_cue(&self) -> Option<CueTap> {
        let (tx, tap) = cue_tap();
        self.send(EngineCommand::AddCueTap(tx)).then_some(tap)
    }

    /// Start recording the master output with per-block deck states (Mix Coach). Drop the
    /// tap to stop. If the engine has no room for another recorder the tap reports
    /// closed. `None` if the engine's command queue is full.
    pub fn tap_master(&self) -> Option<MasterTap> {
        let (tx, tap) = master_tap();
        self.send(EngineCommand::AddMasterTap(tx)).then_some(tap)
    }

    pub fn has_hot_cue_changes(&self) -> bool {
        !self.shared.hot_cue_rx.is_empty()
    }

    /// Next hot-cue edit that has not been consumed yet. Each edit is delivered once,
    /// whichever handle asks, so one component should own saving them.
    pub fn next_hot_cue_change(&self) -> Option<HotCueChange> {
        self.shared.hot_cue_rx.try_recv().ok()
    }

    /// Free audio buffers and cue taps the engine has released.
    pub fn collect_garbage(&self) {
        while self.shared.garbage_rx.try_recv().is_ok() {}
    }
}

struct Strip {
    trim: Smoothed,
    gain: Smoothed,
    eq: ThreeBandEq,
    filter: DjFilter,
}

pub struct Engine {
    sr: u32,
    decks: [Deck; NUM_DECKS],
    strips: [Strip; NUM_DECKS],
    fx: [DeckFx; NUM_DECKS],
    mixer: MixerState,
    master_gain: Smoothed,
    deck_buf: [Vec<f32>; NUM_DECKS],
    cue_buf: Vec<f32>,
    rx: Receiver<EngineCommand>,
    garbage_tx: Sender<Garbage>,
    hot_cue_tx: Sender<HotCueChange>,
    cue_taps: Vec<CueSender>,
    master_taps: Vec<MasterSender>,
    shared: Arc<Shared>,
    frames_rendered: u64,
    meters: Meters,
}

impl Engine {
    pub fn new(sample_rate: u32) -> (Engine, EngineHandle) {
        let (tx, rx) = bounded(COMMAND_QUEUE);
        let (garbage_tx, garbage_rx) = bounded(GARBAGE_QUEUE);
        let (hot_cue_tx, hot_cue_rx) = bounded(HOT_CUE_QUEUE);
        let mixer = MixerState::default();
        let decks = DeckId::ALL.map(|d| Deck::new(d, sample_rate));
        let snapshot = EngineSnapshot {
            sample_rate,
            decks: DeckId::ALL.map(DeckState::empty),
            mixer,
            meters: Meters::default(),
            frames_rendered: 0,
            stalled: [false; NUM_DECKS],
        };
        let shared = Arc::new(Shared {
            snapshot: Mutex::new(snapshot),
            frames: AtomicU64::new(0),
            event_log: Mutex::new(None),
            input: InputActivity::default(),
            loaded: Mutex::new([None, None]),
            garbage_rx,
            hot_cue_rx,
            sample_rate,
        });
        let ramp = (RAMP_SECONDS * sample_rate as f32) as u32;
        let strips = DeckId::ALL.map(|_| Strip {
            trim: Smoothed::new(1.0, ramp),
            gain: Smoothed::new(0.0, ramp),
            eq: ThreeBandEq::default(),
            filter: DjFilter::default(),
        });
        let engine = Engine {
            sr: sample_rate,
            decks,
            strips,
            fx: DeckId::ALL.map(|_| DeckFx::new(sample_rate)),
            mixer,
            master_gain: Smoothed::new(mixer.master_volume, ramp),
            deck_buf: DeckId::ALL.map(|_| vec![0.0; MAX_BLOCK * 2]),
            cue_buf: vec![0.0; MAX_BLOCK * 2],
            rx,
            garbage_tx,
            hot_cue_tx,
            cue_taps: Vec::with_capacity(MAX_CUE_TAPS),
            master_taps: Vec::with_capacity(MAX_MASTER_TAPS),
            shared: shared.clone(),
            frames_rendered: 0,
            meters: Meters::default(),
        };
        (engine, EngineHandle { tx, shared })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sr
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        EngineSnapshot {
            sample_rate: self.sr,
            decks: [self.decks[0].state(), self.decks[1].state()],
            mixer: self.mixer,
            meters: self.meters,
            frames_rendered: self.frames_rendered,
            stalled: [self.decks[0].is_stalled(), self.decks[1].is_stalled()],
        }
    }

    fn drain_commands(&mut self) {
        for _ in 0..MAX_COMMANDS_PER_BLOCK {
            let Ok(cmd) = self.rx.try_recv() else { break };
            match cmd {
                EngineCommand::Control(ev) => self.apply(ev),
                EngineCommand::Load { deck, track } => {
                    let d = &mut self.decks[deck.index()];
                    d.sync_enabled = false;
                    if let Some(old) = d.load(track) {
                        let _ = self.garbage_tx.try_send(Garbage::Track(old));
                    }
                }
                EngineCommand::Replace { deck, track } => {
                    if let Err(unused) = self.decks[deck.index()].replace_audio(track) {
                        let _ = self.garbage_tx.try_send(Garbage::Track(*unused));
                    }
                }
                EngineCommand::Unload(deck) => {
                    if let Some(old) = self.decks[deck.index()].unload() {
                        let _ = self.garbage_tx.try_send(Garbage::Track(old));
                    }
                }
                EngineCommand::AddCueTap(tap) => {
                    // Never grow the Vec here: that would allocate on the audio thread.
                    if self.cue_taps.len() < MAX_CUE_TAPS {
                        self.cue_taps.push(tap);
                    } else {
                        let _ = self.garbage_tx.try_send(Garbage::Tap(tap));
                    }
                }
                EngineCommand::AddMasterTap(tap) => {
                    if self.master_taps.len() < MAX_MASTER_TAPS {
                        self.master_taps.push(tap);
                    } else {
                        let _ = self.garbage_tx.try_send(Garbage::MasterTap(tap));
                    }
                }
            }
        }
    }

    /// Apply a control event immediately (also used directly by offline tests).
    pub fn apply(&mut self, ev: ControlEvent) {
        use ControlEvent as C;
        let finite = |v: f32| v.is_finite();
        match ev {
            C::Crossfader { position } if finite(position) => {
                self.mixer.crossfader = position.clamp(-1.0, 1.0)
            }
            C::CrossfaderCurve { curve } => self.mixer.curve = curve,
            C::ChannelFader { deck, value } if finite(value) => {
                self.mixer.channels[deck.index()].fader = value.clamp(0.0, 1.0)
            }
            C::Trim { deck, gain_db } if finite(gain_db) => {
                self.mixer.channels[deck.index()].trim_db = gain_db.clamp(-12.0, 12.0)
            }
            C::Eq {
                deck,
                band,
                gain_db,
            } if finite(gain_db) => {
                self.mixer.channels[deck.index()].eq_db[band as usize] =
                    gain_db.clamp(crate::dsp::EQ_MIN_DB, crate::dsp::EQ_MAX_DB)
            }
            C::Filter { deck, value } if finite(value) => {
                self.mixer.channels[deck.index()].filter = value.clamp(-1.0, 1.0)
            }
            C::MasterVolume { value } if finite(value) => {
                self.mixer.master_volume = value.clamp(0.0, 1.0)
            }
            C::HeadphoneCue { deck, enabled } => self.mixer.channels[deck.index()].cue = enabled,
            C::HeadphoneMix { value } if finite(value) => {
                self.mixer.headphone_mix = value.clamp(0.0, 1.0)
            }
            C::Sync { deck, action } => match action {
                SyncAction::BeatMatchOnce => {
                    self.beat_match(deck, true);
                }
                SyncAction::Enable => {
                    if self.beat_match(deck, true) {
                        self.decks[deck.index()].sync_enabled = true;
                        // Only one tempo follower: the other deck becomes the leader.
                        self.decks[deck.other().index()].sync_enabled = false;
                    }
                }
                SyncAction::Disable => self.decks[deck.index()].sync_enabled = false,
            },
            C::Transport { deck, .. }
            | C::JogTouch { deck, .. }
            | C::Jog { deck, .. }
            | C::Pitch { deck, .. }
            | C::Seek { deck, .. }
            | C::Fx { deck, .. }
            | C::Loop { deck, .. } => self.decks[deck.index()].apply(&ev),
            C::HotCue { deck, index, .. } => {
                let d = &mut self.decks[deck.index()];
                let before = d.hot_cue_s(index as usize);
                d.apply(&ev);
                let position_s = d.hot_cue_s(index as usize);
                if let (true, Some(t)) = (position_s != before, d.track()) {
                    let _ = self.hot_cue_tx.try_send(HotCueChange {
                        track_id: t.track_id,
                        index,
                        position_s,
                    });
                }
            }
            _ => {}
        }
    }

    /// Match `deck`'s tempo (and optionally beat phase) to the other deck.
    /// Returns false when either deck lacks a BPM.
    pub fn beat_match(&mut self, deck: DeckId, phase: bool) -> bool {
        let (leader, follower) = {
            let [a, b] = &mut self.decks;
            if deck == DeckId::A {
                (&*b, a)
            } else {
                (&*a, b)
            }
        };
        let (Some(lead_bpm), Some(own_bpm)) = (leader.effective_bpm(), follower.track_bpm()) else {
            return false;
        };
        if !follower.set_tempo_ratio(lead_bpm / own_bpm) {
            return false;
        }
        if phase && let (Some(lp), Some(fp)) = (leader.beat_phase(), follower.beat_phase()) {
            let mut diff = lp - fp;
            if diff >= 0.5 {
                diff -= 1.0;
            } else if diff < -0.5 {
                diff += 1.0;
            }
            follower.shift_beats(diff);
        }
        true
    }

    /// Render interleaved stereo master output.
    pub fn render(&mut self, out: &mut [f32]) {
        self.render_with_cue(out, None);
    }

    /// Render master and (optionally) the headphone cue mix, both interleaved stereo and
    /// the same length.
    pub fn render_with_cue(&mut self, master: &mut [f32], mut cue: Option<&mut [f32]>) {
        let total = master.len() / 2;
        let mut done = 0;
        while done < total {
            let n = (total - done).min(MAX_BLOCK);
            let range = done * 2..(done + n) * 2;
            let cue_chunk = cue.as_deref_mut().map(|c| &mut c[range.clone()]);
            self.render_block(&mut master[range], cue_chunk);
            done += n;
        }
    }

    fn render_block(&mut self, out: &mut [f32], cue_out: Option<&mut [f32]>) {
        self.drain_commands();
        for d in DeckId::ALL {
            if self.decks[d.index()].sync_enabled {
                self.beat_match(d, false);
            }
        }
        let n = out.len() / 2;
        let sr = self.sr as f64;
        let (xa, xb) = crossfader_gains(self.mixer.crossfader, self.mixer.curve);
        let recording = !self.master_taps.is_empty();
        let mut deck_frames = [DeckFrame::default(); NUM_DECKS];
        if recording {
            for (i, f) in deck_frames.iter_mut().enumerate() {
                let s = self.decks[i].state();
                let ch = self.mixer.channels[i];
                *f = DeckFrame {
                    track_id: s.track_id,
                    playing: s.playing,
                    position_s: s.position_s,
                    tempo_ratio: s.tempo_ratio,
                    gain: fader_gain(ch.fader) * if i == 0 { xa } else { xb },
                    trim_db: ch.trim_db,
                    eq_low_db: ch.eq_db[EqBand::Low as usize],
                    peak: 0.0,
                };
            }
        }
        out.fill(0.0);
        let cue_buf = &mut self.cue_buf[..n * 2];
        cue_buf.fill(0.0);
        let mut deck_peaks = [0.0f32; NUM_DECKS];

        for i in 0..NUM_DECKS {
            let ch = self.mixer.channels[i];
            let buf = &mut self.deck_buf[i][..n * 2];
            let deck = &mut self.decks[i];
            deck.render(buf);
            if let Some(old) = deck.take_retired() {
                let _ = self.garbage_tx.try_send(Garbage::Audio(old));
            }
            let fx_slots = deck.state().fx;
            let bpm = deck.effective_bpm();
            let strip = &mut self.strips[i];

            strip.trim.set(db_to_gain(ch.trim_db));
            for fr in buf.as_chunks_mut::<2>().0 {
                let g = strip.trim.next_value();
                fr[0] *= g;
                fr[1] *= g;
            }
            strip.eq.set_gains(ch.eq_db, sr);
            strip.eq.process(buf);
            strip.filter.set(ch.filter);
            strip.filter.process(buf, sr);
            self.fx[i].process(buf, &fx_slots, bpm, self.sr);

            if ch.cue {
                for (c, x) in cue_buf.iter_mut().zip(buf.iter()) {
                    *c += *x;
                }
            }
            let xf = if i == 0 { xa } else { xb };
            strip.gain.set(fader_gain(ch.fader) * xf);
            let mut peak = 0.0f32;
            for (o, fr) in out
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(buf.as_chunks::<2>().0)
            {
                let g = strip.gain.next_value();
                let (l, r) = (fr[0] * g, fr[1] * g);
                peak = peak.max(l.abs()).max(r.abs());
                o[0] += l;
                o[1] += r;
            }
            deck_peaks[i] = peak;
        }

        self.master_gain.set(self.mixer.master_volume);
        let (mut pl, mut pr) = (0.0f32, 0.0f32);
        for fr in out.as_chunks_mut::<2>().0 {
            let g = self.master_gain.next_value();
            fr[0] = soft_clip(fr[0] * g);
            fr[1] = soft_clip(fr[1] * g);
            pl = pl.max(fr[0].abs());
            pr = pr.max(fr[1].abs());
        }
        if recording {
            for (f, p) in deck_frames.iter_mut().zip(deck_peaks) {
                f.peak = p;
            }
            let mut i = 0;
            while i < self.master_taps.len() {
                if self.master_taps[i].push(self.frames_rendered, out, deck_frames) {
                    i += 1;
                } else {
                    let gone = self.master_taps.swap_remove(i);
                    let _ = self.garbage_tx.try_send(Garbage::MasterTap(gone));
                }
            }
        }
        if cue_out.is_some() || !self.cue_taps.is_empty() {
            let mix = self.mixer.headphone_mix;
            for (c, m) in cue_buf.iter_mut().zip(out.iter()) {
                *c = soft_clip(*c * (1.0 - mix) + *m * mix);
            }
            if let Some(cue_out) = cue_out {
                cue_out.copy_from_slice(cue_buf);
            }
            let mut i = 0;
            while i < self.cue_taps.len() {
                if self.cue_taps[i].push(self.frames_rendered, cue_buf) {
                    i += 1;
                } else {
                    let gone = self.cue_taps.swap_remove(i);
                    let _ = self.garbage_tx.try_send(Garbage::Tap(gone));
                }
            }
        }
        self.meters = Meters {
            deck: deck_peaks,
            master_l: pl,
            master_r: pr,
        };
        self.frames_rendered += n as u64;
        self.shared
            .frames
            .store(self.frames_rendered, Ordering::Relaxed);
        if let Ok(mut s) = self.shared.snapshot.try_lock() {
            *s = self.snapshot();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::gain_to_db;

    const SR: u32 = 48_000;

    fn const_track(value: f32, seconds: f64, bpm: Option<f32>) -> PreparedTrack {
        let frames = (seconds * SR as f64) as usize;
        let audio = AudioBuffer {
            sample_rate: SR,
            samples: vec![value; frames * 2],
        };
        let meta = TrackMeta {
            track_id: 1,
            title: "t".into(),
            artist: "a".into(),
            duration_s: seconds,
            sample_rate: SR,
            bpm,
            beat_offset_s: 0.0,
            start_offset_s: 0.0,
            key: None,
            detail: Waveform {
                samples_per_bin: 256,
                bins: vec![],
            },
            overview: Waveform {
                samples_per_bin: 256,
                bins: vec![],
            },
        };
        PreparedTrack {
            meta: Arc::new(meta),
            audio: Arc::new(audio),
            hot_cues: [None; NUM_HOT_CUES],
        }
    }

    fn render(e: &mut Engine, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * 2];
        e.render(&mut out);
        out
    }

    fn setup() -> (Engine, EngineHandle) {
        let (mut e, h) = Engine::new(SR);
        h.load(DeckId::A, const_track(0.25, 10.0, Some(120.0)));
        h.load(DeckId::B, const_track(0.5, 10.0, Some(125.0)));
        h.control(ControlEvent::MasterVolume { value: 1.0 });
        render(&mut e, 64); // apply commands
        (e, h)
    }

    fn play(h: &EngineHandle, deck: DeckId) {
        h.control(ControlEvent::Transport {
            deck,
            action: TransportAction::Play,
        });
    }

    #[test]
    fn crossfader_selects_decks_with_constant_power() {
        let (mut e, h) = setup();
        play(&h, DeckId::A);
        play(&h, DeckId::B);
        h.control(ControlEvent::Crossfader { position: -1.0 });
        let out = render(&mut e, 4800);
        assert!(
            (out[out.len() - 2] - 0.25).abs() < 1e-6,
            "full A: {}",
            out[out.len() - 2]
        );
        h.control(ControlEvent::Crossfader { position: 1.0 });
        let out = render(&mut e, 4800);
        assert!((out[out.len() - 2] - 0.5).abs() < 1e-6, "full B");
        h.control(ControlEvent::Crossfader { position: 0.0 });
        let out = render(&mut e, 4800);
        let expect = std::f32::consts::FRAC_1_SQRT_2 * 0.75;
        assert!(
            (out[out.len() - 2] - expect).abs() < 1e-5,
            "centre {}",
            out[out.len() - 2]
        );
    }

    #[test]
    fn gain_changes_are_ramped_not_stepped() {
        let (mut e, h) = setup();
        play(&h, DeckId::A);
        h.control(ControlEvent::Crossfader { position: -1.0 });
        render(&mut e, 4800);
        h.control(ControlEvent::ChannelFader {
            deck: DeckId::A,
            value: 0.0,
        });
        let out = render(&mut e, 480);
        let left: Vec<f32> = out.chunks(2).map(|f| f[0]).collect();
        let max_step = left
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(max_step < 0.25 / 200.0, "zipper step {max_step}");
        assert!(left[0] > 0.24 && *left.last().unwrap() == 0.0);
    }

    #[test]
    fn channel_fader_trim_and_master_compose() {
        let (mut e, h) = setup();
        play(&h, DeckId::A);
        h.control(ControlEvent::Crossfader { position: -1.0 });
        h.control(ControlEvent::ChannelFader {
            deck: DeckId::A,
            value: 0.5,
        });
        h.control(ControlEvent::Trim {
            deck: DeckId::A,
            gain_db: 6.0,
        });
        h.control(ControlEvent::MasterVolume { value: 0.5 });
        let out = render(&mut e, 4800);
        let expect = 0.25 * 0.25 * db_to_gain(6.0) * 0.5;
        assert!(
            (out[out.len() - 1] - expect).abs() < 1e-5,
            "{} vs {expect}",
            out[out.len() - 1]
        );
    }

    #[test]
    fn master_never_exceeds_full_scale() {
        let (mut e, h) = Engine::new(SR);
        h.load(DeckId::A, const_track(1.0, 1.0, None));
        h.load(DeckId::B, const_track(1.0, 1.0, None));
        h.control(ControlEvent::MasterVolume { value: 1.0 });
        h.control(ControlEvent::CrossfaderCurve {
            curve: CrossfaderCurve::Sharp,
        });
        h.control(ControlEvent::Trim {
            deck: DeckId::A,
            gain_db: 12.0,
        });
        play(&h, DeckId::A);
        play(&h, DeckId::B);
        let out = render(&mut e, 4800);
        assert!(out.iter().all(|x| x.abs() <= 1.0));
        assert!(e.snapshot().meters.master_l > 0.95);
    }

    #[test]
    fn headphone_cue_bus_is_pre_fader() {
        let (mut e, h) = setup();
        play(&h, DeckId::A);
        play(&h, DeckId::B);
        h.control(ControlEvent::HeadphoneCue {
            deck: DeckId::B,
            enabled: true,
        });
        h.control(ControlEvent::ChannelFader {
            deck: DeckId::B,
            value: 0.0,
        });
        h.control(ControlEvent::Crossfader { position: -1.0 });
        let mut master = vec![0.0; 4800 * 2];
        let mut cue = vec![0.0; 4800 * 2];
        e.render_with_cue(&mut master, Some(&mut cue));
        // Deck B is silent in master but present in the cue.
        assert!((master[master.len() - 2] - 0.25).abs() < 1e-6);
        assert!((cue[cue.len() - 2] - 0.5).abs() < 1e-6);
        h.control(ControlEvent::HeadphoneMix { value: 1.0 });
        e.render_with_cue(&mut master, Some(&mut cue));
        assert_eq!(cue[cue.len() - 2], master[master.len() - 2]);
    }

    #[test]
    fn cue_tap_delivers_the_cue_mix_with_positions() {
        let (mut e, h) = setup();
        play(&h, DeckId::A);
        play(&h, DeckId::B);
        h.control(ControlEvent::HeadphoneCue {
            deck: DeckId::B,
            enabled: true,
        });
        h.control(ControlEvent::Crossfader { position: -1.0 }); // B is off-air
        render(&mut e, 512);
        let tap = h.tap_cue().unwrap();
        let (mut master, mut cue) = (vec![0.0; 1300 * 2], vec![0.0; 1300 * 2]);
        e.render_with_cue(&mut master, Some(&mut cue));
        let (mut tapped, mut next) = (vec![], 64 + 512);
        while let Ok(Some(b)) = tap.try_next() {
            assert_eq!(b.start_frame, next);
            next += b.samples().len() as u64 / 2;
            tapped.extend_from_slice(b.samples());
        }
        assert_eq!(tapped, cue);
        assert!((tapped[tapped.len() - 1] - 0.5).abs() < 1e-6, "deck B only");

        // Dropping the tap frees its slot, off the audio thread.
        drop(tap);
        render(&mut e, 64);
        assert!(e.cue_taps.is_empty());
        assert_eq!(e.shared.garbage_rx.len(), 1);

        // Listeners beyond the limit are turned away without disturbing the others.
        let taps: Vec<_> = (0..=MAX_CUE_TAPS).map(|_| h.tap_cue().unwrap()).collect();
        render(&mut e, 64);
        h.collect_garbage();
        let got = |t: &CueTap| t.try_next().map(|b| b.is_some());
        assert!(taps[..MAX_CUE_TAPS].iter().all(|t| got(t) == Ok(true)));
        assert!(got(&taps[MAX_CUE_TAPS]).is_err());
    }

    #[test]
    fn hot_cues_are_restored_and_edits_reported() {
        let (mut e, h) = Engine::new(SR);
        let mut t = const_track(0.1, 10.0, None);
        t.hot_cues[1] = Some(2.5);
        t.hot_cues[7] = Some(99.0); // past the end (file replaced by a shorter one)
        h.load(DeckId::A, t);
        render(&mut e, 64);
        let cues = h.snapshot().decks[0].hot_cues;
        assert_eq!((cues[0], cues[1], cues[7]), (None, Some(2.5), Some(10.0)));
        assert!(!h.has_hot_cue_changes(), "loading is not an edit");

        let hot_cue = |index, action| {
            h.control(ControlEvent::HotCue {
                deck: DeckId::A,
                index,
                action,
            })
        };
        hot_cue(1, HotCueAction::Jump); // stored → plain jump
        hot_cue(3, HotCueAction::Jump); // empty → stores 2.5 s
        hot_cue(1, HotCueAction::Clear);
        hot_cue(1, HotCueAction::Clear); // no change
        render(&mut e, 64);
        let change = |index, position_s| HotCueChange {
            track_id: 1,
            index,
            position_s,
        };
        assert_eq!(h.next_hot_cue_change(), Some(change(3, Some(2.5))));
        assert_eq!(h.next_hot_cue_change(), Some(change(1, None)));
        assert_eq!(h.next_hot_cue_change(), None);
    }

    #[test]
    fn stored_analysis_is_used_verbatim() {
        let stored = TrackAnalysis {
            bpm: Some(101.5),
            beat_offset_s: 0.321,
            key: MusicalKey::parse_camelot("3A"),
            start_offset_s: Some(4.2),
        };
        let audio = || analysis::tests::click_track(128.0, 0.25, 20.0, 44_100);
        let p = prepare_buffer(audio(), 1, "t", "a", AnalysisSource::Stored(stored));
        assert_eq!(p.meta.analysis(), stored);
        assert_eq!(p.meta.start_offset_s, 4.2);
        let known = AnalysisSource::Detect {
            bpm: Some(64.0),
            key: stored.key,
        };
        let p = prepare_buffer(audio(), 1, "t", "a", known);
        assert_eq!((p.meta.bpm, p.meta.key), (Some(64.0), stored.key));
        assert!(p.meta.beat_offset_s > 0.0, "phase still detected");
    }

    #[test]
    fn eq_kill_on_engine_path() {
        // 50 Hz sine on deck A, kill the low band → strongly attenuated.
        let (mut e, h) = Engine::new(SR);
        let frames = SR as usize * 2;
        let samples = (0..frames)
            .flat_map(|i| {
                let v = (2.0 * std::f32::consts::PI * 50.0 * i as f32 / SR as f32).sin() * 0.5;
                [v, v]
            })
            .collect();
        let mut t = const_track(0.0, 0.0, None);
        t.audio = Arc::new(AudioBuffer {
            sample_rate: SR,
            samples,
        });
        h.load(DeckId::A, t);
        h.control(ControlEvent::MasterVolume { value: 1.0 });
        h.control(ControlEvent::Crossfader { position: -1.0 });
        play(&h, DeckId::A);
        let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        let flat = rms(&render(&mut e, 24_000)[24_000..]);
        h.control(ControlEvent::Eq {
            deck: DeckId::A,
            band: EqBand::Low,
            gain_db: -26.0,
        });
        render(&mut e, 12_000);
        let killed = rms(&render(&mut e, 24_000)[24_000..]);
        assert!(
            gain_to_db(killed / flat) < -20.0,
            "{}",
            gain_to_db(killed / flat)
        );
    }

    #[test]
    fn beat_match_sets_tempo_and_phase() {
        let (mut e, h) = setup(); // A: 120 BPM, B: 125 BPM
        h.control(ControlEvent::Seek {
            deck: DeckId::B,
            position_s: 0.48 * 2.25,
        }); // 1/4 beat into B's grid
        h.control(ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 2.0,
        }); // on the beat
        h.control(ControlEvent::Sync {
            deck: DeckId::A,
            action: SyncAction::BeatMatchOnce,
        });
        render(&mut e, 64);
        let s = h.snapshot();
        assert!((s.decks[0].effective_bpm().unwrap() - 125.0).abs() < 1e-3);
        // A (paused, on the beat) was shifted by +1/4 of its own beat (0.5 s).
        let a_phase = (s.decks[0].position_s / 0.5).fract();
        assert!((a_phase - 0.25).abs() < 1e-3, "phase {a_phase}");
    }

    #[test]
    fn sync_lock_follows_leader_tempo_changes() {
        let (mut e, h) = setup();
        h.control(ControlEvent::Sync {
            deck: DeckId::A,
            action: SyncAction::Enable,
        });
        render(&mut e, 64);
        h.control(ControlEvent::Pitch {
            deck: DeckId::B,
            position: 0.5,
            range_pct: 8,
        }); // B → 130 BPM
        render(&mut e, 64);
        let s = h.snapshot();
        assert!(s.decks[0].sync_enabled);
        assert!((s.decks[0].effective_bpm().unwrap() - 130.0).abs() < 1e-3);
        // Touching A's pitch fader drops sync.
        h.control(ControlEvent::Pitch {
            deck: DeckId::A,
            position: 0.0,
            range_pct: 8,
        });
        render(&mut e, 64);
        assert!(!h.snapshot().decks[0].sync_enabled);
    }

    #[test]
    fn snapshot_and_garbage_flow() {
        let (mut e, h) = setup();
        play(&h, DeckId::A);
        render(&mut e, 480);
        let s = h.snapshot();
        assert!(s.decks[0].playing);
        assert_eq!(s.frames_rendered, 64 + 480);
        assert!((s.decks[0].position_s - 0.01).abs() < 1e-9);
        assert_eq!(h.track_meta(DeckId::B).unwrap().bpm, Some(125.0));
        // Replacing a track hands the old buffer back for off-thread deallocation.
        let t = const_track(0.1, 1.0, None);
        h.load(DeckId::A, t);
        render(&mut e, 64);
        assert_eq!(e.shared.garbage_rx.len(), 1);
        h.collect_garbage();
        assert_eq!(e.shared.garbage_rx.len(), 0);
        h.unload(DeckId::A);
        render(&mut e, 64);
        assert_eq!(h.snapshot().decks[0].track_id, None);
    }

    #[test]
    fn human_input_is_counted_per_deck_and_automation_is_not() {
        let (_e, h) = Engine::new(SR);
        let before = h.human_input();
        h.control(ControlEvent::Eq {
            deck: DeckId::B,
            band: EqBand::Low,
            gain_db: -3.0,
        });
        h.control(ControlEvent::MasterVolume { value: 0.5 });
        h.control(ControlEvent::HeadphoneCue {
            deck: DeckId::A,
            enabled: true,
        });
        let after = h.human_input();
        assert_eq!(after.decks_touched_since(&before), [false, true]);
        assert!(!after.crossfader_touched_since(&before));
        h.control_automation(ControlEvent::Crossfader { position: 1.0 });
        h.control_automation(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        assert_eq!(h.human_input(), after, "automation is not human input");
        h.control(ControlEvent::Crossfader { position: 0.0 });
        assert!(h.human_input().crossfader_touched_since(&after));
    }

    #[test]
    fn invalid_values_are_clamped_or_ignored() {
        let (mut e, h) = setup();
        h.control(ControlEvent::Crossfader { position: f32::NAN });
        h.control(ControlEvent::ChannelFader {
            deck: DeckId::A,
            value: 7.0,
        });
        h.control(ControlEvent::Eq {
            deck: DeckId::A,
            band: EqBand::Mid,
            gain_db: -100.0,
        });
        render(&mut e, 64);
        let m = h.snapshot().mixer;
        assert_eq!(m.crossfader, 0.0);
        assert_eq!(m.channels[0].fader, 1.0);
        assert_eq!(m.channels[0].eq_db[1], -26.0);
    }

    // ------------------------------------------------------------ streaming / instant play

    use crate::stream::testing::{FakeFetcher, ramp_wav};
    use crate::stream::{StreamHandle, StreamOptions, start_stream};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn stream_meta(seconds: f64) -> TrackMeta {
        let mut m = (*const_track(0.0, 0.0, None).meta).clone();
        m.track_id = 7;
        m.duration_s = seconds;
        m
    }

    fn open_stream(f: Arc<FakeFetcher>, seconds: f64) -> StreamHandle {
        start_stream(
            f,
            &StreamOptions {
                extension: Some("wav".into()),
                expected_duration_s: Some(seconds),
                backoff_scale: 0.0,
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// Deck A alone on the master at unity gain, so the output is the deck's audio.
    fn solo_a(h: &EngineHandle) {
        for ev in [
            ControlEvent::MasterVolume { value: 1.0 },
            ControlEvent::ChannelFader {
                deck: DeckId::A,
                value: 1.0,
            },
            ControlEvent::Crossfader { position: -1.0 },
        ] {
            h.control(ev);
        }
    }

    /// Left channel of `out` should continue the ramp from frame `from` (one sample per
    /// output frame: stream and engine share a sample rate). Values above the master soft
    /// clipper's knee are skipped.
    fn assert_ramp(out: &[f32], from: u64) {
        for (j, fr) in out.as_chunks::<2>().0.iter().enumerate() {
            let expect = ((from + j as u64) % 1000) as f32 / 1000.0;
            if expect > 0.89 {
                continue;
            }
            assert!(
                (fr[0] - expect).abs() < 2e-3,
                "frame {} = {} expected {expect}",
                from + j as u64,
                fr[0]
            );
        }
    }

    #[test]
    fn stream_buffers_then_plays_sample_exact() {
        let (wav, _) = ramp_wav(SR, SR as usize * 6);
        let f = Arc::new(FakeFetcher::new(wav));
        let gate = f.available.clone();
        gate.store(44 + 4 * SR as u64 / 2, Ordering::Release); // 0.5 s arrived
        let s = open_stream(f, 6.0);
        assert!(s.wait_buffered(1.5, Duration::from_millis(50)).is_err());
        gate.store(u64::MAX, Ordering::Release);
        s.wait_buffered(1.5, Duration::from_secs(5)).unwrap();

        let (mut e, h) = Engine::new(SR);
        solo_a(&h);
        assert!(h.load_stream(
            DeckId::A,
            stream_meta(6.0),
            s.buffer.clone(),
            [None; NUM_HOT_CUES]
        ));
        play(&h, DeckId::A);
        render(&mut e, 2048); // gains ramp in
        let out = render(&mut e, 4800);
        assert_ramp(&out, 2048);
        let snap = e.snapshot();
        assert!(!snap.stalled[0]);
        assert!((snap.decks[0].duration_s - 6.0).abs() < 1e-6);
        assert_eq!(h.track_meta(DeckId::A).unwrap().track_id, 7);
    }

    #[test]
    fn underrun_stalls_in_place_then_resumes_after_reconnect() {
        let (wav, _) = ramp_wav(SR, SR as usize * 4);
        let f = FakeFetcher::new(wav);
        let gate = f.available.clone();
        // One second arrives, then the connection drops at 1.5 s worth of bytes.
        gate.store(44 + 4 * SR as u64, Ordering::Release);
        *f.drop_at.lock().unwrap() = Some(44 + 6 * SR as u64);
        let f = Arc::new(f);
        let s = open_stream(f.clone(), 4.0);
        s.wait_buffered(0.9, Duration::from_secs(5)).unwrap();
        let t = Instant::now();
        while s.buffer.window().1 < SR as u64 * 9 / 10 {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }

        let (mut e, h) = Engine::new(SR);
        solo_a(&h);
        h.load_stream(
            DeckId::A,
            stream_meta(4.0),
            s.buffer.clone(),
            [None; NUM_HOT_CUES],
        );
        play(&h, DeckId::A);
        // Play past what has arrived: the deck holds just before the end of the data.
        render(&mut e, SR as usize + 4800);
        let snap = e.snapshot();
        assert!(snap.stalled[0], "should be waiting for data");
        let held = snap.decks[0].position_s;
        assert!(held > 0.85 && held <= 1.0, "{held}");
        let silent = render(&mut e, 960);
        assert!(silent.iter().all(|x| *x == 0.0), "stall is silent");
        assert_eq!(e.snapshot().decks[0].position_s, held, "position held");

        // The rest arrives; the connection drops on the way and is re-established.
        gate.store(u64::MAX, Ordering::Release);
        let t = Instant::now();
        while s.buffer.buffered_ahead_s((held * SR as f64) as u64) < 1.0 {
            assert!(t.elapsed() < Duration::from_secs(5), "{:?}", s.buffer);
            std::thread::sleep(Duration::from_millis(1));
        }
        let from = (held * SR as f64).round() as u64;
        let out = render(&mut e, 4800);
        assert_ramp(&out, from);
        assert!(!e.snapshot().stalled[0]);
        assert!(s.status().reconnects() >= 1);
        assert!(
            f.opens.lock().unwrap().iter().any(|&o| o > 0),
            "Range reopen"
        );
    }

    #[test]
    fn switch_to_local_file_keeps_position_sample_accurate() {
        let frames = SR as usize * 4;
        let (wav, full) = ramp_wav(SR, frames);
        let s = open_stream(Arc::new(FakeFetcher::new(wav)), 4.0);
        s.wait_buffered(1.0, Duration::from_secs(5)).unwrap();

        let (mut e, h) = Engine::new(SR);
        solo_a(&h);
        h.load_stream(
            DeckId::A,
            stream_meta(4.0),
            s.buffer.clone(),
            [None; NUM_HOT_CUES],
        );
        play(&h, DeckId::A);
        h.control(ControlEvent::HotCue {
            deck: DeckId::A,
            index: 0,
            action: HotCueAction::Set,
        });
        render(&mut e, 10_000);

        // The "downloaded file": same audio, analysed (BPM known), from disk.
        let mut local = prepare_buffer(
            AudioBuffer {
                sample_rate: SR,
                samples: full.samples.clone(),
            },
            7,
            "t",
            "a",
            AnalysisSource::Stored(TrackAnalysis {
                bpm: Some(124.0),
                beat_offset_s: 0.1,
                key: None,
                start_offset_s: Some(0.0),
            }),
        );
        local.hot_cues = [None; NUM_HOT_CUES];
        assert!(h.replace(DeckId::A, local.clone()));
        let out = render(&mut e, 4800);
        // Continuous: no skipped or repeated frame across the switch.
        assert_ramp(&out, 10_000);
        let snap = e.snapshot();
        let d = &snap.decks[0];
        assert!(d.playing);
        assert_eq!(d.original_bpm, Some(124.0), "grid of the analysed file");
        assert!((d.duration_s - 4.0).abs() < 1e-9);
        assert_eq!(d.hot_cues[0], Some(0.0), "cue set while streaming survives");
        assert_eq!(h.track_meta(DeckId::A).unwrap().bpm, Some(124.0));
        // The stream buffer is released by the engine (garbage) once the fade is over.
        render(&mut e, 64);
        h.collect_garbage();
        drop(local);

        // A replace for a track that is not on the deck is refused.
        let mut other = const_track(0.0, 1.0, None);
        Arc::make_mut(&mut other.meta).track_id = 99;
        assert!(!h.replace(DeckId::A, other));
    }

    #[test]
    fn switch_rescales_position_across_sample_rates() {
        let (wav, _) = ramp_wav(24_000, 24_000 * 2);
        let s = open_stream(Arc::new(FakeFetcher::new(wav)), 2.0);
        s.wait_buffered(1.0, Duration::from_secs(5)).unwrap();
        let (mut e, h) = Engine::new(SR);
        h.load_stream(
            DeckId::A,
            stream_meta(2.0),
            s.buffer.clone(),
            [None; NUM_HOT_CUES],
        );
        play(&h, DeckId::A);
        render(&mut e, SR as usize / 2); // 0.5 s
        let before = e.snapshot().decks[0].position_s;
        let local = prepare_buffer(
            AudioBuffer {
                sample_rate: SR,
                samples: vec![0.0; SR as usize * 4],
            },
            7,
            "t",
            "a",
            AnalysisSource::Stored(TrackAnalysis::default()),
        );
        assert!(h.replace(DeckId::A, local));
        render(&mut e, 1);
        let after = e.snapshot().decks[0].position_s;
        assert!(
            (after - before).abs() < 2.0 / SR as f64,
            "{before} → {after}"
        );
    }

    #[test]
    fn event_log_tags_human_and_automation_with_the_engine_frame() {
        let (mut e, h) = Engine::new(SR);
        h.control(ControlEvent::Crossfader { position: 0.5 });
        let log = h.log_events();
        let mut out = vec![0.0f32; 1024 * 2];
        e.render(&mut out);
        assert_eq!(h.frames_rendered(), 1024);
        h.control(ControlEvent::Crossfader { position: -0.5 });
        h.control_automation(ControlEvent::ChannelFader {
            deck: DeckId::B,
            value: 0.3,
        });
        let got: Vec<LoggedEvent> = log.try_iter().collect();
        assert_eq!(got.len(), 2, "only events after the log started");
        assert_eq!(got[0].source, InputSource::Human);
        assert_eq!(got[0].frame, 1024);
        assert_eq!(got[0].event, ControlEvent::Crossfader { position: -0.5 });
        assert_eq!(got[1].source, InputSource::Automation);
        h.stop_event_log();
        h.control(ControlEvent::Crossfader { position: 0.0 });
        assert!(log.try_recv().is_err());
    }
}
