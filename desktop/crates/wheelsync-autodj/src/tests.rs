//! End-to-end conductor tests against the real engine, rendered offline (no audio device):
//! every control event the conductor emits goes through `EngineHandle::control_automation`
//! exactly as in the app, and the engine's own snapshot is what the conductor sees next.

use crate::conductor::{Action, Command, Conductor, DeckInfo, Phase, Tick, audible_deck};
use crate::phrase::{self, is_phrase_boundary};
use crate::planner::{PlanReply, PlanRequest, QueueItem};
use crate::script::Style;
use crate::settings::{AutoDjSettings, StyleChoice};
use std::collections::HashMap;
use std::sync::Arc;
use wheelsync_audio::engine::{Engine, prepare_buffer};
use wheelsync_audio::{AnalysisSource, AudioBuffer, EngineHandle, EngineSnapshot, PreparedTrack};
use wheelsync_core::*;

const SR: u32 = 12_000;
/// Frames rendered between conductor ticks (20 ms; the app ticks every 5 ms).
const STEP: usize = 240;

fn track(id: i64, bpm: f32, seconds: f64, key: &str) -> PreparedTrack {
    let frames = (seconds * SR as f64) as usize;
    // A quiet 220 Hz tone: audible from start to end, cheap to render.
    let samples = (0..frames)
        .flat_map(|i| {
            let v = (i as f32 * 220.0 * std::f32::consts::TAU / SR as f32).sin() * 0.2;
            [v, v]
        })
        .collect();
    let audio = AudioBuffer {
        sample_rate: SR,
        samples,
    };
    let analysis = TrackAnalysis {
        bpm: Some(bpm),
        beat_offset_s: 0.0,
        key: MusicalKey::parse_camelot(key),
        start_offset_s: None,
    };
    prepare_buffer(
        audio,
        id as u64,
        &format!("Track {id}"),
        "Test",
        AnalysisSource::Stored(analysis),
    )
}

fn item(t: &PreparedTrack) -> QueueItem {
    QueueItem {
        id: t.meta.track_id as i64,
        title: t.meta.title.clone(),
        artist: t.meta.artist.clone(),
        bpm: t.meta.bpm,
        key: t.meta.key,
        energy: None,
        duration_s: t.meta.duration_s,
        why: String::new(),
        pinned: false,
    }
}

struct Rig {
    engine: Engine,
    h: EngineHandle,
    c: Conductor,
    tracks: HashMap<i64, PreparedTrack>,
    /// (frame, event) of every automation event sent.
    log: Vec<(u64, ControlEvent)>,
    plans: Vec<PlanRequest>,
    notices: Vec<(String, bool)>,
    loads: Vec<(DeckId, i64)>,
    /// Stored features per track (as the library would have them).
    features: HashMap<i64, TrackFeatures>,
}

impl Rig {
    fn new(settings: AutoDjSettings, tracks: Vec<PreparedTrack>) -> Rig {
        let (engine, h) = Engine::new(SR);
        let mut r = Rig {
            engine,
            h,
            c: Conductor::new(settings),
            tracks: tracks
                .into_iter()
                .map(|t| (t.meta.track_id as i64, t))
                .collect(),
            log: vec![],
            plans: vec![],
            notices: vec![],
            loads: vec![],
            features: HashMap::new(),
        };
        r.render(64);
        r
    }

    fn render(&mut self, frames: usize) {
        let mut out = vec![0.0; frames * 2];
        self.engine.render(&mut out);
    }

    fn snap(&self) -> EngineSnapshot {
        self.h.snapshot()
    }

    /// A person loads a track and plays it on `deck` with the crossfader on its side.
    fn human_plays(&mut self, deck: DeckId, id: i64) {
        self.h.load(deck, self.tracks[&id].clone());
        self.h.control(ControlEvent::Transport {
            deck,
            action: TransportAction::Play,
        });
        self.h.control(ControlEvent::Crossfader {
            position: if deck == DeckId::A { -1.0 } else { 1.0 },
        });
        self.render(STEP);
    }

    fn perform(&mut self, actions: Vec<Action>) {
        let frame = self.engine.snapshot().frames_rendered;
        for a in actions {
            match a {
                Action::Control(ev) => {
                    self.log.push((frame, ev));
                    assert!(self.h.control_automation(ev));
                }
                Action::Load { deck, track_id } => {
                    self.loads.push((deck, track_id));
                    self.h.load(deck, self.tracks[&track_id].clone());
                    let more = self.c.loaded(deck, track_id, Ok(()));
                    self.perform(more);
                }
                Action::Plan(p) => self.plans.push(p),
                Action::Notice { text, warning } => self.notices.push((text, warning)),
                Action::SaveSettings(_) => {}
            }
        }
    }

    fn command(&mut self, cmd: Command) {
        let snap = self.snap();
        let a = self.c.command(cmd, &snap);
        self.perform(a);
    }

    /// Answer the newest plan request with these tracks.
    fn answer(&mut self, ids: &[i64]) {
        let id = self.plans.last().expect("a plan request").id;
        let items = ids.iter().map(|i| item(&self.tracks[i])).collect();
        let a = self.c.planned(PlanReply {
            id,
            items,
            pool_size: ids.len(),
            limited: false,
        });
        self.perform(a);
    }

    fn info(&self, snap: &EngineSnapshot) -> [Option<DeckInfo>; NUM_DECKS] {
        DeckId::ALL.map(|d| {
            let id = snap.decks[d.index()].track_id?;
            let m = self.h.track_meta(d).filter(|m| m.track_id == id)?;
            Some(DeckInfo::from_meta(&m, self.features.get(&(id as i64))))
        })
    }

    /// Render one step and tick the conductor.
    fn step(&mut self) {
        self.render(STEP);
        let snap = self.snap();
        let tick = Tick {
            snap: &snap,
            input: self.h.human_input(),
            info: self.info(&snap),
        };
        let a = self.c.tick(&tick);
        self.perform(a);
    }

    /// Step until `f` holds (at most `seconds` of audio).
    fn until(&mut self, seconds: f64, mut f: impl FnMut(&Rig) -> bool) {
        let steps = (seconds * SR as f64 / STEP as f64) as usize;
        for _ in 0..steps {
            if f(self) {
                return;
            }
            self.step();
        }
        panic!(
            "condition not reached in {seconds} s; phase {:?}",
            self.c.phase()
        );
    }

    /// Let the engine apply what the last tick sent.
    fn apply(&mut self) {
        self.render(64);
    }

    fn beat(&self, deck: DeckId) -> f64 {
        let d = self.snap().decks[deck.index()];
        phrase::Grid::of_deck(&d).unwrap().beat_at(d.position_s)
    }

    fn automation_since(&self, frame: u64) -> usize {
        self.log.iter().filter(|(f, _)| *f >= frame).count()
    }
}

fn settings(style: Style) -> AutoDjSettings {
    AutoDjSettings {
        phrase_bars: 8,
        transition_bars: 4,
        style: StyleChoice::Fixed(style),
        tempo_return_bars: 2,
        queue_len: 3,
        ..Default::default()
    }
}

/// A playing on A (120 BPM, 64 s = 128 beats), Auto-DJ enabled, track 2 queued.
fn armed_rig(style: Style, a_seconds: f64) -> Rig {
    let mut r = Rig::new(
        settings(style),
        vec![
            track(1, 120.0, a_seconds, "8A"),
            track(2, 125.0, 64.0, "9A"),
            track(3, 122.0, 64.0, "8A"),
        ],
    );
    r.human_plays(DeckId::A, 1);
    r.command(Command::Enable);
    assert_eq!(r.c.phase(), Phase::Playing);
    r.answer(&[2, 3]);
    r.step(); // Load 2 on B
    assert_eq!(r.loads, vec![(DeckId::B, 2)]);
    r.until(1.0, |r| r.c.phase() == Phase::Armed);
    r.apply();
    r
}

#[test]
fn full_automix_starts_on_a_phrase_beatmatched_and_finishes_cleanly() {
    let mut r = armed_rig(Style::EqSwap, 64.0);
    let s = r.snap();
    // Armed: B cued on its first bar, paused, tempo-locked to A, bass killed, off-air.
    let b = s.decks[1];
    assert!(!b.playing && b.position_s.abs() < 1e-6 && b.sync_enabled);
    assert!((b.effective_bpm().unwrap() - 120.0).abs() < 1e-3);
    assert_eq!(s.mixer.channels[1].eq_db[EqBand::Low as usize], -26.0);
    assert_eq!(s.mixer.crossfader, -1.0);
    let status = r.c.status(&s);
    assert!(
        status.headline().starts_with("Next mix in"),
        "{}",
        status.headline()
    );

    // B starts when A crosses the last 8-bar phrase that leaves room for 4 bars:
    // 128 beats − 16 → beat 96.
    r.until(60.0, |r| r.snap().decks[1].playing);
    let a_beat = r.beat(DeckId::A);
    assert!(
        (96.0..96.4).contains(&a_beat),
        "B started at A beat {a_beat}"
    );
    assert!(is_phrase_boundary(96.0, 8));
    assert_eq!(r.c.phase(), Phase::Mixing);
    // Nothing of the mix itself was sent before the boundary.
    let start_frame = (96.0 * 0.5 * SR as f64) as u64;
    for (f, ev) in &r.log {
        if let ControlEvent::Transport {
            deck: DeckId::B,
            action: TransportAction::Play,
        } = ev
        {
            assert!(*f >= start_frame, "B played at frame {f}");
        }
    }
    // Beat phases agree after the phase snap.
    r.until(2.0, |r| r.beat(DeckId::B) > 2.0);
    let (pa, pb) = (r.beat(DeckId::A).fract(), r.beat(DeckId::B).fract());
    let diff = (pa - pb).abs().min(1.0 - (pa - pb).abs());
    assert!(diff < 0.02, "phase A {pa} B {pb}");

    // Mid-mix: the bass swap happens on beat 8 of the 16-beat mix.
    r.until(10.0, |r| r.beat(DeckId::B) > 8.5);
    let m = r.snap().mixer;
    assert_eq!(m.channels[0].eq_db[EqBand::Low as usize], -26.0);
    assert_eq!(m.channels[1].eq_db[EqBand::Low as usize], 0.0);

    // Done: A stopped and reset, all on B, sync released, B gliding back to 125 BPM.
    r.until(20.0, |r| r.c.phase() == Phase::Playing);
    r.apply();
    let s = r.snap();
    assert!(!s.decks[0].playing && s.decks[1].playing);
    assert_eq!(s.mixer.crossfader, 1.0);
    assert_eq!(s.mixer.channels[0].eq_db, [0.0; 3]);
    assert!(!s.decks[1].sync_enabled);
    assert_eq!(r.c.history(), &[2]);
    assert_eq!(audible_deck(&s), Some(DeckId::B));
    r.until(10.0, |r| (r.snap().decks[1].tempo_ratio - 1.0).abs() < 1e-4);
    // The next track gets prepared on A.
    r.until(1.0, |r| r.loads.last() == Some(&(DeckId::A, 3)));
    assert!(r.notices.iter().any(|(t, _)| t.contains("mixing into")));
}

#[test]
fn a_seek_while_armed_moves_the_mix_to_the_next_phrase_never_mid_phrase() {
    // 150 s at 120 BPM = 300 beats. Latest fitting 8-bar phrase: 256.
    let mut r = armed_rig(Style::Cut, 150.0);
    // The DJ jumps A to beat 258, past the planned boundary (no suspension: A is just
    // playing, not being mixed yet).
    r.h.control(ControlEvent::Seek {
        deck: DeckId::A,
        position_s: 258.0 * 0.5,
    });
    let jumped_at = r.snap().frames_rendered;
    r.step();
    r.step();
    assert_eq!(
        r.c.phase(),
        Phase::Armed,
        "a seek of the playing deck doesn't pause"
    );
    assert!(!r.snap().decks[1].playing, "no start at the jump");
    r.until(30.0, |r| r.snap().decks[1].playing);
    let a_beat = r.beat(DeckId::A);
    assert!(
        (288.0..288.4).contains(&a_beat),
        "B started at A beat {a_beat}"
    );
    assert!(r.automation_since(jumped_at) > 0);
}

#[test]
fn echo_out_pre_roll_touches_only_the_outgoing_deck() {
    let mut r = armed_rig(Style::EchoOut, 64.0);
    // 4-bar transition: one bar of echo before the boundary at 128 − 8 → 96 ... the latest
    // phrase with 2 bars of tail after it.
    r.until(60.0, |r| r.c.phase() == Phase::Mixing);
    r.apply();
    let a_beat = r.beat(DeckId::A);
    assert!(!r.snap().decks[1].playing, "pre-roll: B not yet started");
    assert!(r.snap().decks[0].fx[FxKind::Echo as usize].enabled);
    r.until(10.0, |r| r.snap().decks[1].playing);
    let start = r.beat(DeckId::A);
    assert!(is_phrase_boundary(start.floor(), 8), "{start}");
    assert!(
        start - a_beat > 3.0,
        "echo pre-roll began a bar before: {a_beat} → {start}"
    );
    r.until(10.0, |r| r.c.phase() == Phase::Playing);
    r.apply();
    assert!(!r.snap().decks[0].fx[FxKind::Echo as usize].enabled);
}

#[test]
fn human_input_mid_mix_suspends_immediately_and_resume_settles() {
    let mut r = armed_rig(Style::FilterBlend, 64.0);
    r.until(60.0, |r| r.beat(DeckId::B) > 6.0);
    assert_eq!(r.c.phase(), Phase::Mixing);
    // The DJ grabs the incoming deck's EQ.
    r.h.control(ControlEvent::Eq {
        deck: DeckId::B,
        band: EqBand::High,
        gain_db: -6.0,
    });
    r.step();
    assert_eq!(r.c.phase(), Phase::Paused);
    assert!(r.notices.last().unwrap().1, "warning notice");
    let status = r.c.status(&r.snap());
    assert_eq!(status.headline(), "Auto-DJ paused — resume?");
    // Hands off: no more automation, everything stays where the person left it.
    let frame = r.snap().frames_rendered;
    let before = r.snap().mixer;
    for _ in 0..100 {
        r.step();
    }
    assert_eq!(r.automation_since(frame), 0);
    let after = r.snap().mixer;
    assert_eq!(before.crossfader, after.crossfader);
    assert_eq!(before.channels[0].filter, after.channels[0].filter);
    // Ghost mode still plans.
    assert!(!r.plans.is_empty());

    // Resume with both decks still playing: settle onto the louder one from the next bar.
    r.command(Command::Resume);
    assert_eq!(r.c.phase(), Phase::Settling);
    let main = r.c.status(&r.snap()).main.unwrap();
    r.until(10.0, |r| r.c.phase() == Phase::Playing);
    r.apply();
    let s = r.snap();
    assert!(s.decks[main.index()].playing && !s.decks[main.other().index()].playing);
    assert_eq!(
        s.mixer.crossfader,
        if main == DeckId::B { 1.0 } else { -1.0 }
    );
}

#[test]
fn loading_the_prepared_deck_by_hand_suspends() {
    let mut r = armed_rig(Style::EqSwap, 64.0);
    r.h.load(DeckId::B, r.tracks[&3].clone());
    r.step();
    r.step();
    assert_eq!(r.c.phase(), Phase::Paused);
}

#[test]
fn cold_start_plays_the_first_queued_track() {
    let mut r = Rig::new(settings(Style::Cut), vec![track(5, 124.0, 30.0, "1A")]);
    r.command(Command::Enable);
    assert_eq!(r.c.phase(), Phase::Starting);
    r.answer(&[5]);
    r.until(1.0, |r| r.c.phase() == Phase::Playing);
    r.apply();
    let s = r.snap();
    assert_eq!(s.decks[0].track_id, Some(5));
    assert!(s.decks[0].playing);
    assert_eq!(s.mixer.crossfader, -1.0);
    assert_eq!(r.c.history(), &[5]);
}

#[test]
fn queue_skip_and_reorder() {
    let tracks: Vec<_> = (1..=6).map(|i| track(i, 120.0, 64.0, "8A")).collect();
    let mut s = settings(Style::Cut);
    s.queue_len = 4;
    let mut r = Rig::new(s, tracks);
    r.human_plays(DeckId::A, 1);
    r.command(Command::Enable);
    r.answer(&[2, 3, 4, 5]);
    r.step();
    assert_eq!(r.loads, vec![(DeckId::B, 2)]);
    let ids = |r: &Rig| r.c.queue().iter().map(|q| q.id).collect::<Vec<_>>();

    // Move 4 to the front: pinned, and the prepared track 2 is dropped for it.
    r.command(Command::Move { from: 2, to: 0 });
    assert_eq!(ids(&r), vec![4, 2, 3, 5]);
    assert!(r.c.queue()[0].pinned && !r.c.queue()[1].pinned);
    r.until(1.0, |r| r.loads.last() == Some(&(DeckId::B, 4)));

    // Skip 2: gone, never suggested again; the queue is refilled after the last entry.
    let plans_before = r.plans.len();
    r.command(Command::Skip(1));
    assert_eq!(ids(&r), vec![4, 3, 5]);
    r.step();
    let refill = &r.plans[plans_before..];
    assert_eq!(refill.len(), 1);
    assert!(refill[0].exclude.contains(&2));
    assert_eq!(refill[0].seed_track, Some(5));
    assert_eq!(refill[0].count, 1);
    r.answer(&[6]);
    assert_eq!(ids(&r), vec![4, 3, 5, 6]);

    // A settings change re-plans but keeps the pinned (and prepared) entry.
    let mut s = r.c.settings().clone();
    s.key_strictness = crate::settings::KeyStrictness::Exact;
    r.command(Command::SetSettings(s));
    let replan = r.plans.last().unwrap();
    assert_eq!(replan.seed_track, Some(4));
    assert_eq!(replan.count, 3);
    r.answer(&[3, 6]);
    assert_eq!(ids(&r), vec![4, 3, 6]);

    // Out-of-range commands are ignored.
    r.command(Command::Skip(9));
    r.command(Command::Move { from: 0, to: 9 });
    assert_eq!(ids(&r), vec![4, 3, 6]);
}

#[test]
fn stale_plan_replies_are_ignored() {
    let mut r = Rig::new(settings(Style::Cut), vec![track(1, 120.0, 30.0, "1A")]);
    r.command(Command::Enable);
    let stale = r.plans[0].id;
    r.command(Command::SetSettings(AutoDjSettings {
        queue_len: 2,
        ..r.c.settings().clone()
    }));
    let a = r.c.planned(PlanReply {
        id: stale,
        items: vec![item(&r.tracks[&1])],
        pool_size: 1,
        limited: false,
    });
    assert!(a.is_empty());
    assert!(r.c.queue().is_empty());
}

#[test]
fn service_runs_threads_and_reports_status() {
    use crate::service::{AutoDj, AutoDjConfig};
    use std::sync::Mutex;
    let (_engine, h) = Engine::new(SR);
    let library = Arc::new(Mutex::new(
        wheelsync_library::Library::open_in_memory().unwrap(),
    ));
    let dir = tempfile::tempdir().unwrap();
    let dj = AutoDj::start(AutoDjConfig {
        engine: h,
        library,
        settings_file: Some(dir.path().join(crate::settings::SETTINGS_FILE)),
        notify: None,
        start_enabled: false,
    });
    let mut seen = 0;
    assert!(dj.status_if_changed(&mut seen).is_some());
    assert!(dj.status_if_changed(&mut seen).is_none(), "unchanged");
    dj.send(Command::Enable);
    let t = std::time::Instant::now();
    loop {
        let s = dj.status();
        // An empty library: on, starting, and saying why nothing plays.
        if let (Phase::Starting, Some(msg)) = (s.phase, &s.message) {
            assert!(msg.contains("no playable"), "{msg}");
            break;
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{s:?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let mut s = dj.status().settings;
    s.set_minutes = 75;
    dj.send(Command::SetSettings(s));
    let path = dir.path().join(crate::settings::SETTINGS_FILE);
    let t = std::time::Instant::now();
    while AutoDjSettings::load(&path).set_minutes != 75 {
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_new_track_on_the_playing_deck_is_planned_around() {
    let mut r = armed_rig(Style::Cut, 64.0);
    // Between mixes the DJ swaps the playing track for a longer one (150 s = 300 beats).
    r.tracks.insert(9, track(9, 120.0, 150.0, "8A"));
    r.human_plays(DeckId::A, 9);
    r.step();
    assert_eq!(r.c.phase(), Phase::Playing, "re-arming, not paused");
    r.until(1.0, |r| r.c.phase() == Phase::Armed);
    // Re-armed for the new track: its last fitting 8-bar phrase is beat 288 (300 − 4 bars).
    let until = r.c.status(&r.snap()).mix.unwrap().bars_until_start.unwrap();
    let a = r.beat(DeckId::A);
    assert!(
        ((288.0 - a) / 4.0 - until as f64).abs() <= 1.0,
        "{until} bars from beat {a}"
    );
}

/// Like [`track`], with the tone's level following `level(beat)` (grid beats from 0).
fn shaped_track(
    id: i64,
    bpm: f32,
    seconds: f64,
    key: &str,
    level: impl Fn(f64) -> f32,
) -> PreparedTrack {
    let frames = (seconds * SR as f64) as usize;
    let beat_s = 60.0 / bpm as f64;
    let samples = (0..frames)
        .flat_map(|i| {
            let t = i as f64 / SR as f64;
            let v =
                (i as f32 * 220.0 * std::f32::consts::TAU / SR as f32).sin() * level(t / beat_s);
            [v, v]
        })
        .collect();
    prepare_buffer(
        AudioBuffer {
            sample_rate: SR,
            samples,
        },
        id as u64,
        &format!("Track {id}"),
        "Test",
        AnalysisSource::Stored(TrackAnalysis {
            bpm: Some(bpm),
            beat_offset_s: 0.0,
            key: MusicalKey::parse_camelot(key),
            start_offset_s: Some(0.0),
        }),
    )
}

/// Features saying bar 1 is grid line `downbeat_line` (4/4).
fn meter_features(bpm: f32, downbeat_line: f64) -> TrackFeatures {
    TrackFeatures {
        grid_bpm: Some(bpm),
        grid_offset_s: 0.0,
        meter: Some(Meter {
            beats_per_bar: 4,
            downbeat_offset_s: downbeat_line * 60.0 / bpm as f64,
            confidence: 2.0,
        }),
        energy: None,
    }
}

/// A playing on A, Auto-DJ on, `next` queued and loaded on B, armed.
fn arm(mut r: Rig, next: i64) -> Rig {
    r.human_plays(DeckId::A, 1);
    r.command(Command::Enable);
    r.answer(&[next]);
    r.step();
    r.until(1.0, |r| r.c.phase() == Phase::Armed);
    r.apply();
    r
}

#[test]
fn mixes_land_on_real_downbeats_and_the_incoming_track_starts_on_its_bar_one() {
    let mut r = Rig::new(
        settings(Style::EqSwap),
        vec![track(1, 120.0, 64.0, "8A"), track(2, 125.0, 64.0, "9A")],
    );
    // A's bar 1 is grid line 1 (the grid was phased a beat early); B's is grid line 2.
    r.features.insert(1, meter_features(120.0, 1.0));
    r.features.insert(2, meter_features(125.0, 2.0));
    let mut r = arm(r, 2);
    // B is cued on its first real downbeat: grid line 2 (0.96 s), not 0.
    let b = r.snap().decks[1];
    assert!(
        (b.position_s - 0.96).abs() < 1e-3,
        "cued at {}",
        b.position_s
    );
    // Phrases of A now count from grid line 1: the last 8-bar phrase leaving room for the
    // 4-bar blend before the end (beat 128) is 1 + 96 = 97, not 96.
    r.until(60.0, |r| r.snap().decks[1].playing);
    let a_beat = r.beat(DeckId::A);
    assert!(
        (97.0..97.4).contains(&a_beat),
        "B started at A beat {a_beat}"
    );
    // The bass swap is half-way through the 16-beat blend counted from B's bar 1.
    r.until(10.0, |r| r.beat(DeckId::B) > 2.0 + 8.5);
    let m = r.snap().mixer;
    assert_eq!(m.channels[1].eq_db[EqBand::Low as usize], 0.0);
    r.until(20.0, |r| r.c.phase() == Phase::Playing);
    // One toast for the whole transition (plus the one for turning Auto-DJ on).
    let texts: Vec<&str> = r.notices.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[0].starts_with("Auto-DJ on") && texts[1].contains("mixing into"));
}

#[test]
fn double_drop_guard_keeps_the_mix_away_from_a_rising_outgoing_track() {
    // A: 64 s (128 beats) at 120 BPM, quiet until a drop at beat 100 — inside the blend
    // the plain plan would start at beat 96 (16 beats long).
    let a = shaped_track(1, 120.0, 64.0, "8A", |b| if b < 100.0 { 0.05 } else { 0.4 });
    let mut r = Rig::new(
        settings(Style::EqSwap),
        vec![a, track(2, 121.0, 64.0, "8A")],
    );
    r.features.insert(1, meter_features(120.0, 0.0));
    let mut r = arm(r, 2);
    let bars = r.info(&r.snap())[0].clone().unwrap().bar_energy;
    assert!(
        bars[26] > 2.0 * bars[23],
        "the drop shows in the bar levels: {bars:?}"
    );
    // Postponing past the drop would start in the last phrase only after the last bar
    // (beat 128 > 124): the latest calm phrase before it is taken, beat 64.
    r.until(60.0, |r| r.snap().decks[1].playing);
    let a_beat = r.beat(DeckId::A);
    assert!(
        (64.0..64.4).contains(&a_beat),
        "B started at A beat {a_beat}"
    );
}

#[test]
fn blend_is_capped_by_the_incoming_intro_and_shortened_for_tempo_jumps() {
    let s = AutoDjSettings {
        transition_bars: 16,
        ..settings(Style::FilterBlend)
    };
    // B: an 8-bar intro (32 beats) at a quarter of its main level.
    let b = shaped_track(2, 121.0, 120.0, "8A", |x| if x < 32.0 { 0.05 } else { 0.2 });
    // C: no intro, but 5.5 % away in tempo.
    let c = track(3, 127.0, 120.0, "8A");
    let tracks = vec![track(1, 120.0, 150.0, "8A"), b, c];
    let mut r = Rig::new(s.clone(), tracks.clone());
    r.features.insert(2, meter_features(121.0, 0.0));
    let r = arm(r, 2);
    let mix = r.c.status(&r.snap()).mix.unwrap();
    assert_eq!(mix.total_bars, 8, "intro of 8 bars caps the 16-bar setting");

    let r = arm(Rig::new(s, tracks), 3);
    let mix = r.c.status(&r.snap()).mix.unwrap();
    assert_eq!(
        mix.total_bars, 4,
        "−5.5 % tempo change: a quarter of 16 bars"
    );
}

#[test]
fn service_can_start_enabled_for_headless_runs() {
    use crate::service::{AutoDj, AutoDjConfig};
    use std::sync::Mutex;
    let (_engine, h) = Engine::new(SR);
    let library = Arc::new(Mutex::new(
        wheelsync_library::Library::open_in_memory().unwrap(),
    ));
    let dj = AutoDj::start(AutoDjConfig {
        engine: h,
        library,
        settings_file: None,
        notify: None,
        start_enabled: true,
    });
    // No command from any UI: it turns itself on.
    let t = std::time::Instant::now();
    while dj.status().phase == Phase::Off {
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    dj.send(Command::Disable);
    let t = std::time::Instant::now();
    while dj.status().phase != Phase::Off {
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn an_empty_plan_says_why() {
    let mut r = Rig::new(settings(Style::Cut), vec![track(1, 120.0, 30.0, "1A")]);
    r.human_plays(DeckId::A, 1);
    r.command(Command::Enable);
    let id = r.plans.last().unwrap().id;
    let a = r.c.planned(PlanReply {
        id,
        items: vec![],
        pool_size: 5,
        limited: true,
    });
    r.perform(a);
    let msg = r.c.status(&r.snap()).message.unwrap();
    assert!(
        msg.contains("±6 % tempo") && msg.contains("tempo jumps"),
        "{msg}"
    );
    // Played out instead (after a re-plan): a different reason, replacing the first.
    r.command(Command::SetSettings(AutoDjSettings {
        queue_len: 2,
        ..r.c.settings().clone()
    }));
    let id = r.plans.last().unwrap().id;
    let a = r.c.planned(PlanReply {
        id,
        items: vec![],
        pool_size: 5,
        limited: false,
    });
    r.perform(a);
    let msg = r.c.status(&r.snap()).message.unwrap();
    assert!(msg.contains("played recently"), "{msg}");
}
