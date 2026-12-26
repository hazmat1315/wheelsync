//! Synthetic tracks and scripted mixes rendered through the real engine, for tests (unit
//! and integration) and demos. A scripted mix goes down exactly the same path as a live
//! one: engine → master tap → [`RecordingTap`] → [`Session`], with the control events
//! logged as human or automation.

use crate::session::{Session, TrackRef};
use std::path::Path;
use wheelsync_audio::engine::{AnalysisSource, Engine, PreparedTrack, prepare_buffer};
use wheelsync_audio::output::{BitDepth, MemorySink, RecordingTap, render_offline};
use wheelsync_audio::{AudioBuffer, LoggedEvent};
use wheelsync_core::{ControlEvent, DeckId, MusicalKey, TrackAnalysis, TransportAction};

pub const SR: u32 = 48_000;

/// A synthetic dance track: a kick on every beat, an off-beat hat, a sustained bass note
/// and a quiet pad chord, so there is never silence and the beat grid is exact.
#[derive(Debug, Clone)]
pub struct Synth {
    pub bpm: f64,
    pub seconds: f64,
    /// Time of the first beat (a downbeat), seconds.
    pub offset_s: f64,
    /// Bass note, Hz (in the sub band).
    pub bass_hz: f32,
    /// Overall level multiplier (0.5 peaks ≈ −8 dBFS; 1.0 is 6 dB hotter).
    pub level: f32,
    pub key: Option<MusicalKey>,
    /// Stored grid offset error added to the analysis, seconds (a wrong grid).
    pub grid_error_s: f64,
    /// Musical structure, seeded: the bass note changes every bar (a seeded line over
    /// scale degrees) and the kick drops out for 2 bars in every 16. `None` = one
    /// sustained note, identical every bar (an exactly periodic loop). Imported-mix
    /// alignment needs structure: a periodic loop matches itself at every beat.
    pub pattern: Option<u32>,
    /// A different production: 16th-note hats, a clap on 2 and 4 and a brighter pad,
    /// so two synths sound like two different records rather than one with new notes.
    pub bright: bool,
}

impl Synth {
    pub fn new(bpm: f64, seconds: f64) -> Synth {
        Synth {
            bpm,
            seconds,
            offset_s: 0.0,
            bass_hz: 55.0,
            level: 0.5,
            key: MusicalKey::parse_camelot("8A"),
            grid_error_s: 0.0,
            pattern: None,
            bright: false,
        }
    }

    /// With a seeded musical structure (see [`Synth::pattern`]).
    pub fn patterned(mut self, seed: u32) -> Synth {
        self.pattern = Some(seed);
        self
    }
}

/// Bass frequency multiplier and kick-on flag for bar `bar` of a patterned synth.
fn bar_shape(seed: u32, bar: i64) -> (f32, bool) {
    const DEGREES: [f32; 6] = [1.0, 1.122, 1.189, 1.335, 1.498, 1.682];
    let mut x = (bar as u32).wrapping_mul(0x9E37_79B9) ^ seed.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    let kick = bar.rem_euclid(16) < 14;
    (DEGREES[(x % 6) as usize], kick)
}

pub fn synth_audio(s: &Synth) -> AudioBuffer {
    let frames = (s.seconds * SR as f64) as usize;
    let mut out = vec![0.0f32; frames * 2];
    let beat = 60.0 / s.bpm;
    let two_pi = 2.0 * std::f32::consts::PI;
    let mut seed = 0x2545_f491u32;
    for (i, fr) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let t = i as f64 / SR as f64;
        let mut v = 0.0f32;
        // Sustained bass + pad (no silences between kicks).
        let tf = t as f32;
        let since = t - s.offset_s;
        let (mult, kick_on) = match s.pattern {
            Some(seed) => bar_shape(seed, (since / (4.0 * beat)).floor() as i64),
            None => (1.0, true),
        };
        // Phase-continuous only within a bar for patterned synths (a note change).
        let bass = s.bass_hz * mult;
        v += 0.12 * (two_pi * bass * tf).sin();
        let pad: [(f32, f32); 3] = if s.bright {
            [(3.0, 0.03), (6.0, 0.025), (10.0, 0.02)]
        } else {
            [(4.0, 0.03), (5.0, 0.025), (6.0, 0.02)]
        };
        for (m, a) in pad {
            v += a * (two_pi * bass * m * tf).sin();
        }
        if since >= 0.0 {
            let k = (since / beat).floor();
            let dt = (since - k * beat) as f32;
            // Kick: pitch-dropping sine with a fast decay.
            if dt < 0.15 && kick_on {
                let f = 50.0 + 90.0 * (-dt / 0.02).exp();
                v += 0.55 * (-dt / 0.06).exp() * (two_pi * f * dt).sin();
            }
            if s.bright {
                // 16th hats and a clap on 2 and 4.
                let q = beat / 4.0;
                let d16 = (since - (since / q).floor() * q) as f32;
                if d16 < 0.02 {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let n = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                    v += 0.08 * (-d16 / 0.005).exp() * n;
                }
                if (k as i64).rem_euclid(2) == 1 && dt < 0.12 {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let n = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                    v += 0.2 * (-dt / 0.04).exp() * n;
                }
            }
            // Off-beat hat.
            let dh = (since - (k + 0.5) * beat) as f32;
            if (0.0..0.03).contains(&dh) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                v += 0.15 * (-dh / 0.008).exp() * n;
            }
        }
        v *= s.level;
        fr[0] = v;
        fr[1] = v;
    }
    AudioBuffer {
        sample_rate: SR,
        samples: out,
    }
}

/// A prepared deck track with an exact stored grid (plus `grid_error_s`).
pub fn synth_track(id: u64, title: &str, s: &Synth) -> PreparedTrack {
    let a = AnalysisSource::Stored(TrackAnalysis {
        bpm: Some(s.bpm as f32),
        beat_offset_s: s.offset_s + s.grid_error_s,
        key: s.key,
        start_offset_s: Some(s.offset_s),
    });
    prepare_buffer(synth_audio(s), id, title, "Synth", a)
}

/// One scripted action.
pub enum Step {
    Load(DeckId, PreparedTrack),
    Human(ControlEvent),
    Auto(ControlEvent),
}

/// A mix as a list of timed actions.
#[derive(Default)]
pub struct MixScript {
    steps: Vec<(f64, Step)>,
}

impl MixScript {
    pub fn new() -> MixScript {
        MixScript::default()
    }

    pub fn at(mut self, t: f64, step: Step) -> MixScript {
        self.steps.push((t, step));
        self
    }

    pub fn human(self, t: f64, ev: ControlEvent) -> MixScript {
        self.at(t, Step::Human(ev))
    }

    pub fn load(self, t: f64, deck: DeckId, track: PreparedTrack) -> MixScript {
        self.at(t, Step::Load(deck, track))
    }

    pub fn play(self, t: f64, deck: DeckId) -> MixScript {
        self.human(
            t,
            ControlEvent::Transport {
                deck,
                action: TransportAction::Play,
            },
        )
    }

    /// `n` evenly spaced events from `t0` to `t1`, `f(0..=1)` giving each.
    pub fn ramp(
        mut self,
        t0: f64,
        t1: f64,
        n: usize,
        human: bool,
        f: impl Fn(f32) -> ControlEvent,
    ) -> MixScript {
        for i in 0..=n {
            let x = i as f32 / n as f32;
            let ev = f(x);
            let t = t0 + (t1 - t0) * x as f64;
            self.steps.push((
                t,
                if human {
                    Step::Human(ev)
                } else {
                    Step::Auto(ev)
                },
            ));
        }
        self
    }

    /// A crossfade from `from` to the other deck over `[t0, t1]` with the crossfader.
    pub fn crossfade(self, t0: f64, t1: f64, from: DeckId, human: bool) -> MixScript {
        let sign = if from == DeckId::A { 1.0 } else { -1.0 };
        self.ramp(t0, t1, 64, human, move |x| ControlEvent::Crossfader {
            position: sign * (2.0 * x - 1.0),
        })
    }
}

/// Render `seconds` of the scripted mix through a fresh engine at [`SR`] into a session in
/// `dir` (saved). Actions land at the start of the 10 ms chunk containing their time.
pub fn record(script: MixScript, seconds: f64, dir: &Path, bits: BitDepth) -> Session {
    let (mut engine, h) = Engine::new(SR);
    let mut steps = script.steps;
    steps.sort_by(|a, b| a.0.total_cmp(&b.0));
    let tap = h.tap_master().expect("tap");
    let log = h.log_events();
    let mut rec =
        RecordingTap::new(tap, &dir.join(crate::session::WAV_FILE), SR, bits, None).expect("wav");
    let mut tracks: Vec<TrackRef> = Vec::new();
    let mut events: Vec<LoggedEvent> = Vec::new();
    let chunk = (SR / 100) as usize;
    let total = (seconds * SR as f64) as usize;
    let mut sink = MemorySink::default();
    let mut next = 0;
    let mut done = 0;
    while done < total {
        let t = done as f64 / SR as f64;
        while next < steps.len() && steps[next].0 <= t + 1e-9 {
            match std::mem::replace(
                &mut steps[next].1,
                Step::Human(ControlEvent::MasterVolume { value: 0.8 }),
            ) {
                Step::Load(d, track) => {
                    tracks.retain(|r| r.track_id != track.meta.track_id);
                    tracks.push(TrackRef::from_meta(&track.meta, None));
                    h.load(d, track);
                }
                Step::Human(ev) => {
                    h.control(ev);
                }
                Step::Auto(ev) => {
                    h.control_automation(ev);
                }
            }
            next += 1;
        }
        let n = chunk.min(total - done);
        render_offline(&mut engine, n, &mut sink);
        sink.samples.clear();
        rec.drain();
        events.extend(log.try_iter());
        done += n;
    }
    let recording = rec.finish().expect("finish");
    let session = Session::from_recording(dir, recording, tracks, &events);
    session.save().expect("save");
    session
}

/// The standard practice setup: `out` on deck A playing from 0 at full fader, crossfader
/// hard A; `inc` loaded on deck B (fader up, playing from `in_start_s`). The caller adds
/// the transition.
pub fn two_deck_script(out: PreparedTrack, inc: PreparedTrack, in_start_s: f64) -> MixScript {
    MixScript::new()
        .load(0.0, DeckId::A, out)
        .load(0.0, DeckId::B, inc)
        .human(0.0, ControlEvent::Crossfader { position: -1.0 })
        .human(0.0, ControlEvent::MasterVolume { value: 0.8 })
        .play(0.0, DeckId::A)
        .play(in_start_s, DeckId::B)
}

/// One source in a synthetic external mix ([`render_mix`]): `audio` plays from source
/// position `src_start_s` at recording time `at_s`, at `speed` (no key lock, like a
/// pitched deck), scaled by `gain(t)` (recording time).
pub struct MixPart<'a> {
    pub audio: &'a AudioBuffer,
    pub at_s: f64,
    pub src_start_s: f64,
    pub speed: f64,
    pub gain: Box<dyn Fn(f64) -> f32 + 'a>,
}

/// A mix as another DJ app would record it: the parts summed (no limiter), at [`SR`].
/// For import tests — the recording Wheelsync never saw being made.
pub fn render_mix(parts: &[MixPart], seconds: f64) -> AudioBuffer {
    let n = (seconds * SR as f64) as usize;
    let mut out = vec![0.0f32; n * 2];
    for p in parts {
        let src = p.audio;
        let ratio = p.speed * src.sample_rate as f64 / SR as f64;
        let first = (p.at_s.max(0.0) * SR as f64) as usize;
        for i in first..n {
            let t = i as f64 / SR as f64;
            let g = (p.gain)(t);
            if g == 0.0 {
                continue;
            }
            let pos = p.src_start_s * src.sample_rate as f64 + (i - first) as f64 * ratio;
            let k = pos.floor() as usize;
            if k + 1 >= src.frames() {
                break;
            }
            let f = (pos - k as f64) as f32;
            for c in 0..2 {
                let a = src.samples[k * 2 + c];
                let b = src.samples[(k + 1) * 2 + c];
                out[i * 2 + c] += g * (a + (b - a) * f);
            }
        }
    }
    AudioBuffer {
        sample_rate: SR,
        samples: out,
    }
}

/// A linear fade: 1 before `t0` falling to 0 at `t1` (`up` = the reverse), as a gain.
pub fn fade(t0: f64, t1: f64, up: bool) -> impl Fn(f64) -> f32 {
    move |t| {
        let x = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32;
        if up { x } else { 1.0 - x }
    }
}
