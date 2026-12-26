//! The guided first mix: a walkthrough that picks two tracks, has the learner cue,
//! start track A, bring track B in on a phrase line and finish the blend, while a normal
//! practice recording (session kind `guided`) runs — so the result lands in the Coach
//! report like any other session.
//!
//! This module is the walkthrough's logic, free of UI: pair picking, the phrase
//! countdown, and a state machine fed with [`Observation`]s of the engine that returns
//! [`Effect`]s for the app to carry out. Step copy comes from the content library
//! (curriculum lessons, onboarding), not from code.

use crate::content::content;
use wheelsync_core::MusicalKey;

/// Shortest guided recording that is kept, seconds.
pub const GUIDED_MIN_S: f64 = 30.0;
/// Bars per phrase the countdown counts to.
pub const PHRASE_BARS: u32 = 8;
/// Furthest apart two tracks' tempos may be for the first mix, percent.
pub const MAX_TEMPO_GAP_PCT: f32 = 6.0;
/// Shortest track worth picking, seconds.
pub const MIN_TRACK_S: f64 = 90.0;
/// Crossfader position (−1 A … +1 B) that counts as "over on B".
pub const CROSSFADER_DONE: f32 = 0.9;
/// Track B on its own after the blend before the recording stops, seconds (the gain and
/// grid checks need some solo audio).
pub const WRAP_S: f64 = 8.0;

/// A library track the walkthrough could use.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub id: u64,
    pub label: String,
    pub bpm: Option<f32>,
    pub key: Option<MusicalKey>,
    pub duration_s: f64,
}

/// The easiest pair for a first mix: both with a beat grid and long enough, the closest
/// tempos (within [`MAX_TEMPO_GAP_PCT`]), compatible keys breaking ties, then the lower
/// ids (deterministic). Returns `(outgoing, incoming)`.
pub fn pick_pair(c: &[Candidate]) -> Option<(Candidate, Candidate)> {
    let ok: Vec<&Candidate> = c
        .iter()
        .filter(|t| t.bpm.is_some_and(|b| b.is_finite() && b > 40.0) && t.duration_s >= MIN_TRACK_S)
        .collect();
    let mut best: Option<((f32, bool, u64, u64), (&Candidate, &Candidate))> = None;
    for (i, a) in ok.iter().enumerate() {
        for b in ok.iter().skip(i + 1) {
            let (ba, bb) = (a.bpm.unwrap(), b.bpm.unwrap());
            let gap = 100.0 * (ba.max(bb) / ba.min(bb) - 1.0);
            if gap > MAX_TEMPO_GAP_PCT {
                continue;
            }
            let clash = match (a.key, b.key) {
                (Some(x), Some(y)) => !x.is_compatible(y),
                _ => false,
            };
            let (lo, hi) = if a.id < b.id { (a, b) } else { (b, a) };
            let rank = ((gap * 10.0).round(), clash, lo.id, hi.id);
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, (*lo, *hi)));
            }
        }
    }
    best.map(|(_, (a, b))| (a.clone(), b.clone()))
}

/// Beats from `position_s` to the next phrase line of a track (grid: `bpm` at tempo 1,
/// first beat at `beat_offset_s`), counting [`PHRASE_BARS`] bars of `beats_per_bar`.
/// 0 exactly on a phrase line.
pub fn beats_to_phrase(bpm: f64, beat_offset_s: f64, position_s: f64, beats_per_bar: u32) -> f64 {
    let phrase = (PHRASE_BARS * beats_per_bar.max(1)) as f64;
    let beat = (position_s - beat_offset_s) * bpm / 60.0;
    let r = beat.rem_euclid(phrase);
    if r < 1e-6 { 0.0 } else { phrase - r }
}

/// "3 bars 2 beats", "1 beat", "now".
pub fn countdown_text(beats: f64, beats_per_bar: u32) -> String {
    let bpb = beats_per_bar.max(1) as i64;
    let whole = beats.ceil() as i64;
    if whole <= 0 {
        return "now".into();
    }
    let (bars, rest) = (whole / bpb, whole % bpb);
    let plural = |n: i64, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match (bars, rest) {
        (0, r) => plural(r, "beat"),
        (b, 0) => plural(b, "bar"),
        (b, r) => format!("{} {}", plural(b, "bar"), plural(r, "beat")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Two tracks chosen; waiting for the learner to begin.
    Pick,
    /// Tracks loading onto the decks; B cued on its first downbeat in the headphones.
    Cue,
    /// Recording; press play on deck A.
    StartA,
    /// Count A's phrases; start B on a phrase line.
    BringInB,
    /// Move the crossfader over to B.
    Blend,
    /// B on its own for a few seconds, then the recording stops.
    Wrap,
    /// Recording stopped; the report opens.
    Report,
}

impl Step {
    pub const ALL: [Step; 7] = [
        Step::Pick,
        Step::Cue,
        Step::StartA,
        Step::BringInB,
        Step::Blend,
        Step::Wrap,
        Step::Report,
    ];

    pub fn number(self) -> usize {
        Step::ALL.iter().position(|s| *s == self).unwrap() + 1
    }

    /// The curriculum lesson whose intro is this step's coaching copy.
    pub fn lesson_id(self) -> Option<&'static str> {
        match self {
            Step::Pick => None,
            Step::Cue => Some("beatmatching.headphone_cueing"),
            Step::StartA => Some("beatmatching.start_on_the_beat"),
            Step::BringInB => Some("phrasing.start_on_the_phrase"),
            Step::Blend => Some("beatmatching.long_hold"),
            Step::Wrap => Some("phrasing.clean_exit"),
            Step::Report => None,
        }
    }

    /// What to do now (short instruction; the "why" comes from the lesson).
    pub fn instruction(self) -> &'static str {
        match self {
            Step::Pick => "Two tracks with close tempos are ready. Start when you are.",
            Step::Cue => "Loading both decks and cueing track B on its first downbeat.",
            Step::StartA => "Press play on deck A.",
            Step::BringInB => "Count deck A's phrases and press play on deck B as a new phrase begins.",
            Step::Blend => "Keep the beats together and move the crossfader over to deck B.",
            Step::Wrap => "Let deck B play on its own for a moment.",
            Step::Report => "Done. Here is your first report card.",
        }
    }
}

/// Coaching copy for a step, from the content library.
#[derive(Debug, Clone, PartialEq)]
pub struct StepCopy {
    pub title: String,
    pub body: Vec<String>,
}

pub fn copy(step: Step, transitions_found: usize) -> StepCopy {
    let c = content();
    match step {
        Step::Pick => {
            let p = &c.pack("beatmatching").expect("beatmatching pack").pack;
            StepCopy {
                title: format!("Guided first mix · {}", p.name),
                body: c.onboarding.record_prompt.lines.clone(),
            }
        }
        Step::Report => StepCopy {
            title: "Your first report card".into(),
            body: if transitions_found >= 1 {
                c.onboarding.first_mix.lines.clone()
            } else {
                c.onboarding.first_mix_short.lines.clone()
            },
        },
        s => {
            let l = c
                .lesson(s.lesson_id().unwrap())
                .expect("guided step lesson in the content library");
            StepCopy {
                title: l.title.clone(),
                body: vec![l.intro.clone()],
            }
        }
    }
}

/// What the app sees of the engine each frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Observation {
    /// Monotonic seconds.
    pub now_s: f64,
    pub a_loaded: bool,
    pub b_loaded: bool,
    pub a_playing: bool,
    pub b_playing: bool,
    /// −1 = A … +1 = B.
    pub crossfader: f32,
}

/// Things the app must do when the walkthrough moves on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Load the pair: A on deck A (at its start, crossfader to A), B on deck B cued on its
    /// first downbeat with headphone cue on.
    LoadAndCue,
    /// Start the practice recording (kind `guided`).
    StartRecording,
    /// Stop the recording and analyse it.
    StopRecording,
}

/// The walkthrough's state.
#[derive(Debug, Clone, PartialEq)]
pub struct Guided {
    pub step: Step,
    pub out: Candidate,
    pub inc: Candidate,
    entered_s: Option<f64>,
}

impl Guided {
    pub fn new(out: Candidate, inc: Candidate) -> Guided {
        Guided {
            step: Step::Pick,
            out,
            inc,
            entered_s: None,
        }
    }

    /// The learner pressed "Start".
    pub fn begin(&mut self) -> Vec<Effect> {
        if self.step != Step::Pick {
            return vec![];
        }
        self.step = Step::Cue;
        self.entered_s = None;
        vec![Effect::LoadAndCue]
    }

    /// Advance on what the engine shows. Returns effects to carry out, in order.
    pub fn update(&mut self, o: &Observation) -> Vec<Effect> {
        let entered = *self.entered_s.get_or_insert(o.now_s);
        let next = match self.step {
            Step::Pick | Step::Report => None,
            Step::Cue if o.a_loaded && o.b_loaded => Some((Step::StartA, vec![Effect::StartRecording])),
            Step::StartA if o.a_playing => Some((Step::BringInB, vec![])),
            Step::BringInB if o.b_playing => Some((Step::Blend, vec![])),
            Step::Blend if o.b_playing && o.crossfader >= CROSSFADER_DONE => {
                Some((Step::Wrap, vec![]))
            }
            Step::Wrap if o.now_s - entered >= WRAP_S => {
                Some((Step::Report, vec![Effect::StopRecording]))
            }
            _ => None,
        };
        match next {
            Some((step, effects)) => {
                self.step = step;
                self.entered_s = Some(o.now_s);
                effects
            }
            None => vec![],
        }
    }

    /// Seconds left in the wrap-up step.
    pub fn wrap_left_s(&self, now_s: f64) -> Option<f64> {
        (self.step == Step::Wrap)
            .then(|| (WRAP_S - (now_s - self.entered_s.unwrap_or(now_s))).max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: u64, bpm: Option<f32>, key: &str, dur: f64) -> Candidate {
        Candidate {
            id,
            label: format!("T{id}"),
            bpm,
            key: MusicalKey::parse_camelot(key),
            duration_s: dur,
        }
    }

    #[test]
    fn picks_the_closest_tempos_preferring_compatible_keys() {
        let c = vec![
            cand(1, Some(128.0), "8A", 300.0),
            cand(2, Some(124.0), "8A", 300.0),
            cand(3, Some(128.5), "3B", 300.0), // closest to 1, but a key clash
            cand(4, Some(127.5), "9A", 300.0), // as close, compatible
            cand(5, Some(128.0), "8A", 30.0),  // too short
            cand(6, None, "8A", 300.0),        // no grid
        ];
        let (a, b) = pick_pair(&c).unwrap();
        assert_eq!((a.id, b.id), (1, 4));
        // Too far apart: nothing.
        assert!(pick_pair(&[cand(1, Some(100.0), "8A", 200.0), cand(2, Some(128.0), "8A", 200.0)]).is_none());
        assert!(pick_pair(&c[..1]).is_none());
    }

    #[test]
    fn phrase_countdown_counts_beats_to_the_next_eight_bar_line() {
        // 120 BPM = 2 beats/s, grid at 0.5 s; a phrase is 32 beats = 16 s.
        assert_eq!(beats_to_phrase(120.0, 0.5, 0.5, 4), 0.0);
        assert!((beats_to_phrase(120.0, 0.5, 1.0, 4) - 31.0).abs() < 1e-9);
        assert!((beats_to_phrase(120.0, 0.5, 16.0, 4) - 1.0).abs() < 1e-9);
        assert!((beats_to_phrase(120.0, 0.5, 0.0, 4) - 1.0).abs() < 1e-9, "before the grid");
        assert_eq!(countdown_text(0.0, 4), "now");
        assert_eq!(countdown_text(0.4, 4), "1 beat");
        assert_eq!(countdown_text(4.0, 4), "1 bar");
        assert_eq!(countdown_text(14.0, 4), "3 bars 2 beats");
        assert_eq!(countdown_text(31.0, 4), "7 bars 3 beats");
    }

    #[test]
    fn walkthrough_steps_through_to_the_report() {
        let mut g = Guided::new(cand(1, Some(128.0), "8A", 300.0), cand(2, Some(128.0), "8A", 300.0));
        let mut o = Observation::default();
        assert!(g.update(&o).is_empty(), "waits for Start");
        assert_eq!(g.begin(), vec![Effect::LoadAndCue]);
        assert!(g.begin().is_empty());
        assert_eq!(g.step, Step::Cue);
        o.a_loaded = true;
        assert!(g.update(&o).is_empty(), "both decks must load");
        o.b_loaded = true;
        assert_eq!(g.update(&o), vec![Effect::StartRecording]);
        assert_eq!(g.step, Step::StartA);
        o.a_playing = true;
        o.now_s = 2.0;
        g.update(&o);
        assert_eq!(g.step, Step::BringInB);
        o.crossfader = 1.0; // crossfader over before B plays doesn't count
        g.update(&o);
        assert_eq!(g.step, Step::BringInB);
        o.b_playing = true;
        o.crossfader = -1.0;
        g.update(&o);
        assert_eq!(g.step, Step::Blend);
        o.crossfader = 0.5;
        g.update(&o);
        assert_eq!(g.step, Step::Blend);
        o.crossfader = 1.0;
        o.now_s = 40.0;
        g.update(&o);
        assert_eq!(g.step, Step::Wrap);
        assert_eq!(g.wrap_left_s(43.0), Some(WRAP_S - 3.0));
        o.now_s = 40.0 + WRAP_S - 0.1;
        assert!(g.update(&o).is_empty());
        o.now_s = 40.0 + WRAP_S;
        assert_eq!(g.update(&o), vec![Effect::StopRecording]);
        assert_eq!(g.step, Step::Report);
        assert!(g.update(&o).is_empty());
        assert_eq!(Step::Report.number(), 7);
    }

    #[test]
    fn every_step_has_copy_from_the_content_library() {
        for s in Step::ALL {
            let c = copy(s, 1);
            assert!(!c.title.is_empty() && !c.body.is_empty(), "{s:?}");
            assert!(!s.instruction().is_empty());
            if let Some(id) = s.lesson_id() {
                assert_eq!(c.title, content().lesson(id).unwrap().title);
            }
        }
        assert_eq!(copy(Step::Report, 1).body, content().onboarding.first_mix.lines);
        assert_eq!(copy(Step::Report, 0).body, content().onboarding.first_mix_short.lines);
    }
}
