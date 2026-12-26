//! Practice drills: constrained session templates over one track pair. A drill is one
//! ordinary practice recording (same recorder, analysis, storage and report as a free
//! mix) plus a [`DrillPlan`] stored with the session (`sessions.kind` /
//! `sessions.drill_json`): which two tracks, how many reps, the pass target, and the
//! recording time each rep began. Each rep the app re-cues both decks with
//! [`DrillPlan::rep_setup`] (sent as automation, so the event log keeps them apart from
//! the learner's moves); the learner mixes outgoing → incoming. Afterwards
//! [`DrillResult::score`] finds each rep's transition in the normal report and scores it.
//!
//! * **Loop** — the same transition N times; each rep scored on the session's overall
//!   transition score, pass at ≥ target.
//! * **Tempo ladder** — the incoming deck starts each rep further off the outgoing
//!   tempo (+2 %, −4 %, +6 %, … per the spec's "±2 % per rep"); the learner matches it by
//!   pitch fader. Scored on **beat drift** (the curriculum lesson's `scored_by`): an
//!   unmatched rung still scores ~80 overall because the other four axes are clean, so
//!   the overall score would let it pass.
//! * **Blind** — BPM and tempo readouts are hidden in the UI and the incoming deck starts
//!   slightly off tempo; each rep is scored on the **beat-drift** axis only (timing locked
//!   by ear), never on levels or phrasing.

use crate::content::content;
use crate::report::{Axis, SessionReport, clock};
use serde::{Deserialize, Serialize};
use wheelsync_core::{ControlEvent, DeckId, TransportAction};

/// Tempo-ladder step per rep, percent (spec 1.2: "BPM stepped ±2 % per rep").
pub const LADDER_STEP_PCT: f32 = 2.0;
/// Blind drill: how far off the incoming deck starts, percent (alternating sign).
pub const BLIND_OFFSET_PCT: f32 = 1.5;
/// Pitch range the drill sets on the incoming deck, percent.
pub const DRILL_PITCH_RANGE: u8 = 16;
/// Shortest drill recording that is kept, seconds (a free mix needs 2 min; one drill rep
/// is about 30 s).
pub const DRILL_MIN_S: f64 = 30.0;
pub const MAX_REPS: u32 = 8;
pub const DEFAULT_REPS: u32 = 4;
pub const DEFAULT_TARGET: f32 = 75.0;
/// Incoming deck is outgoing deck B; the drill always mixes A → B.
pub const OUT_DECK: DeckId = DeckId::A;
pub const IN_DECK: DeckId = DeckId::B;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrillKind {
    Loop,
    TempoLadder,
    Blind,
}

impl DrillKind {
    pub const ALL: [DrillKind; 3] = [DrillKind::Loop, DrillKind::TempoLadder, DrillKind::Blind];

    /// Also the session `kind` stored in the library.
    pub fn key(self) -> &'static str {
        match self {
            DrillKind::Loop => "loop",
            DrillKind::TempoLadder => "tempo_ladder",
            DrillKind::Blind => "blind",
        }
    }

    pub fn from_key(k: &str) -> Option<DrillKind> {
        DrillKind::ALL.into_iter().find(|d| d.key() == k)
    }

    pub fn label(self) -> &'static str {
        match self {
            DrillKind::Loop => "Loop drill",
            DrillKind::TempoLadder => "Tempo ladder",
            DrillKind::Blind => "Blind drill",
        }
    }

    /// The curriculum lesson whose copy introduces the drill.
    pub fn lesson_id(self) -> &'static str {
        match self {
            DrillKind::Loop => "beatmatching.start_on_the_beat",
            DrillKind::TempoLadder => "beatmatching.tempo_ladder",
            DrillKind::Blind => "beatmatching.blind_match",
        }
    }

    /// Lesson intro (content library), for the drill picker.
    pub fn intro(self) -> String {
        content()
            .lesson(self.lesson_id())
            .map(|l| l.intro.clone())
            .unwrap_or_default()
    }

    /// What a rep is scored on.
    pub fn scored_on(self) -> &'static str {
        match self {
            DrillKind::Blind => "beat drift only (timing locked by ear)",
            DrillKind::TempoLadder => "beat drift (did the tempos lock)",
            DrillKind::Loop => "the transition's overall score",
        }
    }

    /// The axis a rep is scored on (`None` = the transition's overall score).
    pub fn scoring_axis(self) -> Option<Axis> {
        match self {
            DrillKind::Loop => None,
            DrillKind::TempoLadder | DrillKind::Blind => Some(Axis::BeatDrift),
        }
    }

    /// BPM/tempo readouts hidden while the drill runs.
    pub fn hides_bpm(self) -> bool {
        self == DrillKind::Blind
    }
}

/// A drill's template plus what happened while it ran (stored as `drill_json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrillPlan {
    pub kind: DrillKind,
    /// Library track ids: outgoing (deck A) and incoming (deck B).
    pub out_track: u64,
    pub in_track: u64,
    pub out_label: String,
    pub in_label: String,
    pub reps: u32,
    /// Pass mark per rep, 0..=100.
    pub target: f32,
    /// Where the outgoing track restarts each rep, seconds of track time.
    pub out_start_s: f64,
    /// The incoming track's cue (its first downbeat), seconds of track time.
    pub in_cue_s: f64,
    /// Recording time each rep began, seconds (filled while the drill runs).
    #[serde(default)]
    pub marks: Vec<f64>,
}

impl DrillPlan {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: DrillKind,
        out_track: u64,
        in_track: u64,
        out_label: &str,
        in_label: &str,
        reps: u32,
        target: f32,
        out_start_s: f64,
        in_cue_s: f64,
    ) -> DrillPlan {
        DrillPlan {
            kind,
            out_track,
            in_track,
            out_label: out_label.to_owned(),
            in_label: in_label.to_owned(),
            reps: reps.clamp(1, MAX_REPS),
            target: if target.is_finite() {
                target.clamp(0.0, 100.0)
            } else {
                DEFAULT_TARGET
            },
            out_start_s: out_start_s.max(0.0),
            in_cue_s: in_cue_s.max(0.0),
            marks: vec![],
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("plain data")
    }

    pub fn from_json(s: &str) -> Option<DrillPlan> {
        serde_json::from_str(s).ok()
    }

    /// The incoming deck's starting tempo offset for rep `rep` (0-based), percent of the
    /// outgoing tempo.
    pub fn offset_pct(&self, rep: u32) -> f32 {
        let sign = if rep.is_multiple_of(2) { 1.0 } else { -1.0 };
        match self.kind {
            DrillKind::Loop => 0.0,
            DrillKind::TempoLadder => {
                sign * (LADDER_STEP_PCT * (rep + 1) as f32).min(DRILL_PITCH_RANGE as f32)
            }
            DrillKind::Blind => sign * BLIND_OFFSET_PCT,
        }
    }

    /// Re-cue both decks for rep `rep`: the outgoing track playing from its restart point
    /// on the master, the incoming track paused on its cue with its pitch fader set to the
    /// rep's offset (tempos from the tracks' analysed BPMs; `None` = unknown → native
    /// tempo). Send as automation.
    pub fn rep_setup(
        &self,
        rep: u32,
        out_bpm: Option<f32>,
        in_bpm: Option<f32>,
    ) -> Vec<ControlEvent> {
        let ratio = match (out_bpm, in_bpm) {
            (Some(o), Some(i)) if o > 0.0 && i > 0.0 => {
                // Incoming tempo = outgoing tempo × (1 + offset).
                o * (1.0 + self.offset_pct(rep) / 100.0) / i
            }
            _ => 1.0 + self.offset_pct(rep) / 100.0,
        };
        let position = ((ratio - 1.0) * 100.0 / DRILL_PITCH_RANGE as f32).clamp(-1.0, 1.0);
        vec![
            ControlEvent::Transport {
                deck: IN_DECK,
                action: TransportAction::Pause,
            },
            ControlEvent::Crossfader { position: -1.0 },
            ControlEvent::ChannelFader {
                deck: OUT_DECK,
                value: 1.0,
            },
            ControlEvent::ChannelFader {
                deck: IN_DECK,
                value: 1.0,
            },
            ControlEvent::Seek {
                deck: IN_DECK,
                position_s: self.in_cue_s,
            },
            ControlEvent::Pitch {
                deck: IN_DECK,
                position,
                range_pct: DRILL_PITCH_RANGE,
            },
            ControlEvent::Pitch {
                deck: OUT_DECK,
                position: 0.0,
                range_pct: DRILL_PITCH_RANGE,
            },
            ControlEvent::Seek {
                deck: OUT_DECK,
                position_s: self.out_start_s,
            },
            ControlEvent::Transport {
                deck: OUT_DECK,
                action: TransportAction::Play,
            },
        ]
    }

    /// Record that rep `marks.len()` began at recording time `t_s`.
    pub fn mark_rep(&mut self, t_s: f64) {
        if self.marks.last().is_none_or(|l| t_s >= *l) && (self.marks.len() as u32) < self.reps {
            self.marks.push(t_s);
        }
    }

    pub fn reps_started(&self) -> u32 {
        self.marks.len() as u32
    }

    pub fn done(&self) -> bool {
        self.reps_started() >= self.reps
    }
}

/// One rep's outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct RepResult {
    /// 0-based.
    pub rep: u32,
    pub offset_pct: f32,
    /// Index of the rep's transition in the report (None: no A → B transition found).
    pub transition: Option<usize>,
    /// The drill's score for this rep (see [`DrillKind::scored_on`]).
    pub score: Option<f32>,
    /// Per-axis scores of the rep's transition, [`Axis::ALL`] order.
    pub axes: [Option<f32>; 5],
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrillResult {
    pub kind: DrillKind,
    pub target: f32,
    pub reps: Vec<RepResult>,
}

impl DrillResult {
    /// Score each rep: the first outgoing → incoming transition that starts inside the
    /// rep's window (`marks[i]` up to the next mark). Re-cue transitions (incoming →
    /// outgoing) are ignored.
    pub fn score(plan: &DrillPlan, report: &SessionReport) -> DrillResult {
        let mut marks = plan.marks.clone();
        if marks.is_empty() {
            marks.push(0.0);
        }
        let reps = marks
            .iter()
            .enumerate()
            .map(|(i, &t0)| {
                let t1 = marks.get(i + 1).copied().unwrap_or(f64::INFINITY);
                let found = report.transitions.iter().position(|t| {
                    t.start_s >= t0
                        && t.start_s < t1
                        && t.from_track.id == Some(plan.out_track)
                        && t.to_track.id == Some(plan.in_track)
                });
                let mut axes = [None; 5];
                let mut score = None;
                if let Some(ix) = found {
                    let t = &report.transitions[ix];
                    for a in &t.axes {
                        axes[a.axis.index()] = a.score;
                    }
                    score = match plan.kind.scoring_axis() {
                        Some(a) => axes[a.index()],
                        None => t.overall,
                    };
                }
                RepResult {
                    rep: i as u32,
                    offset_pct: plan.offset_pct(i as u32),
                    transition: found,
                    score,
                    axes,
                    passed: score.is_some_and(|s| s >= plan.target),
                }
            })
            .collect();
        DrillResult {
            kind: plan.kind,
            target: plan.target,
            reps,
        }
    }

    pub fn passed(&self) -> usize {
        self.reps.iter().filter(|r| r.passed).count()
    }

    pub fn scored(&self) -> impl Iterator<Item = f32> + '_ {
        self.reps.iter().filter_map(|r| r.score)
    }

    pub fn best(&self) -> Option<f32> {
        self.scored().reduce(f32::max)
    }

    pub fn mean(&self) -> Option<f32> {
        let v: Vec<f32> = self.scored().collect();
        (!v.is_empty()).then(|| v.iter().sum::<f32>() / v.len() as f32)
    }

    /// Last scored rep minus the first (positive = improving through the drill).
    pub fn trend(&self) -> Option<f32> {
        let v: Vec<f32> = self.scored().collect();
        (v.len() >= 2).then(|| v[v.len() - 1] - v[0])
    }

    /// Tempo ladder: the largest offset (absolute %) of a passed rep.
    pub fn top_rung_pct(&self) -> Option<f32> {
        self.reps
            .iter()
            .filter(|r| r.passed)
            .map(|r| r.offset_pct.abs())
            .reduce(f32::max)
    }

    /// One line for the report header.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{}: {}/{} reps at or above {:.0}",
            self.kind.label(),
            self.passed(),
            self.reps.len(),
            self.target
        );
        if let Some(b) = self.best() {
            s.push_str(&format!(", best {b:.0}"));
        }
        if let Some(t) = self.trend() {
            s.push_str(&format!(", {t:+.0} first to last rep"));
        }
        if self.kind == DrillKind::TempoLadder
            && let Some(r) = self.top_rung_pct()
        {
            s.push_str(&format!(", matched up to {r:.0} % off"));
        }
        s
    }

    /// Markdown section (appended to the session report export).
    pub fn to_markdown(&self, plan: &DrillPlan, report: &SessionReport) -> String {
        let mut md = format!(
            "## {}\n\n**{}** → **{}** · scored on {} · target {:.0}\n\n{}\n\n",
            self.kind.label(),
            plan.out_label,
            plan.in_label,
            self.kind.scored_on(),
            self.target,
            self.summary()
        );
        md.push_str("| Rep | Start | Offset | Score | Passed |\n|---:|---|---:|---:|---|\n");
        for r in &self.reps {
            let at = r
                .transition
                .and_then(|i| report.transitions.get(i))
                .map_or("–".to_owned(), |t| clock(t.start_s));
            md.push_str(&format!(
                "| {} | {} | {:+.1}% | {} | {} |\n",
                r.rep + 1,
                at,
                r.offset_pct,
                r.score
                    .map_or("no transition".to_owned(), |s| format!("{s:.0}")),
                if r.passed { "yes" } else { "no" }
            ));
        }
        md.push('\n');
        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{AxisReport, MixedBy, TrackLabel, TransitionReport};
    use serde_json::json;

    fn plan(kind: DrillKind) -> DrillPlan {
        DrillPlan::new(kind, 1, 2, "One", "Two", 4, 70.0, 60.0, 0.5)
    }

    fn t(start: f64, from: u64, to: u64, overall: f32, drift: Option<f32>) -> TransitionReport {
        let axes = Axis::ALL
            .into_iter()
            .map(|a| AxisReport {
                axis: a,
                score: if a == Axis::BeatDrift {
                    drift
                } else {
                    Some(overall)
                },
                fault: false,
                headline: String::new(),
                findings: vec![],
                tips: vec![],
                metrics: json!({}),
            })
            .collect();
        TransitionReport {
            index: 0,
            start_s: start,
            end_s: start + 8.0,
            crossover_s: start + 4.0,
            from_deck: DeckId::A,
            to_deck: DeckId::B,
            from_track: TrackLabel {
                id: Some(from),
                label: String::new(),
            },
            to_track: TrackLabel {
                id: Some(to),
                label: String::new(),
            },
            blend: true,
            mixed_by: MixedBy::Human,
            axes,
            overall: Some(overall),
            key_warning: None,
            key_check: true,
            drift_point_s: None,
            from_position_s: None,
            to_position_s: None,
            attribution: crate::report::Attribution::Engine,
        }
    }

    fn report(ts: Vec<TransitionReport>) -> SessionReport {
        SessionReport {
            scoring_version: 1,
            duration_s: 200.0,
            transitions: ts
                .into_iter()
                .enumerate()
                .map(|(i, mut t)| {
                    t.index = i;
                    t
                })
                .collect(),
            overall: None,
            energy: vec![],
            energy_notes: vec![],
            notes: vec![],
            import: None,
        }
    }

    #[test]
    fn plans_clamp_and_round_trip_as_json() {
        let mut p = DrillPlan::new(DrillKind::Loop, 1, 2, "a", "b", 99, f32::NAN, -3.0, 1.0);
        assert_eq!(
            (p.reps, p.target, p.out_start_s),
            (MAX_REPS, DEFAULT_TARGET, 0.0)
        );
        p.mark_rep(0.0);
        p.mark_rep(30.5);
        p.mark_rep(10.0); // out of order: ignored
        assert_eq!(p.marks, vec![0.0, 30.5]);
        let back = DrillPlan::from_json(&p.to_json()).unwrap();
        assert_eq!(back, p);
        assert!(p.to_json().contains("\"kind\":\"loop\""));
        assert!(DrillPlan::from_json("{}").is_none());
        let mut q = plan(DrillKind::Loop);
        for i in 0..10 {
            q.mark_rep(i as f64);
        }
        assert_eq!(q.reps_started(), 4);
        assert!(q.done());
        for k in DrillKind::ALL {
            assert_eq!(DrillKind::from_key(k.key()), Some(k));
            assert!(!k.intro().is_empty(), "lesson copy for {k:?}");
        }
        assert!(DrillKind::Blind.hides_bpm() && !DrillKind::Loop.hides_bpm());
    }

    #[test]
    fn ladder_steps_two_percent_per_rep_alternating() {
        let p = DrillPlan::new(DrillKind::TempoLadder, 1, 2, "", "", 8, 70.0, 0.0, 0.0);
        let offs: Vec<f32> = (0..8).map(|r| p.offset_pct(r)).collect();
        assert_eq!(offs, vec![2.0, -4.0, 6.0, -8.0, 10.0, -12.0, 14.0, -16.0]);
        assert_eq!(plan(DrillKind::Loop).offset_pct(3), 0.0);
        assert_eq!(plan(DrillKind::Blind).offset_pct(1), -BLIND_OFFSET_PCT);
    }

    #[test]
    fn rep_setup_recues_and_sets_the_incoming_tempo_offset() {
        let p = DrillPlan::new(DrillKind::TempoLadder, 1, 2, "", "", 4, 70.0, 64.0, 0.25);
        // 126 BPM out, 120 BPM in: rep 1 (−4 %) wants 120.96 BPM → ratio 1.008.
        let ev = p.rep_setup(1, Some(126.0), Some(120.0));
        let pitch_in = ev
            .iter()
            .find_map(|e| match e {
                ControlEvent::Pitch {
                    deck,
                    position,
                    range_pct,
                } if *deck == IN_DECK => Some(*position * *range_pct as f32 / 100.0),
                _ => None,
            })
            .unwrap();
        assert!((pitch_in - 0.008).abs() < 1e-5, "{pitch_in}");
        assert!(ev.contains(&ControlEvent::Seek {
            deck: IN_DECK,
            position_s: 0.25
        }));
        assert!(ev.contains(&ControlEvent::Seek {
            deck: OUT_DECK,
            position_s: 64.0
        }));
        assert!(ev.contains(&ControlEvent::Crossfader { position: -1.0 }));
        assert_eq!(
            ev.first(),
            Some(&ControlEvent::Transport {
                deck: IN_DECK,
                action: TransportAction::Pause
            })
        );
        // Unknown BPMs: offset from native tempo; clamped to the fader.
        let ev = p.rep_setup(0, None, Some(120.0));
        assert!(ev.iter().any(
            |e| matches!(e, ControlEvent::Pitch { deck, position, range_pct }
            if *deck == IN_DECK && *range_pct == DRILL_PITCH_RANGE
                && (*position - 2.0 / DRILL_PITCH_RANGE as f32).abs() < 1e-5)
        ));
        let far = p.rep_setup(0, Some(170.0), Some(80.0));
        assert!(far.iter().any(|e| matches!(e, ControlEvent::Pitch { deck, position, .. } if *deck == IN_DECK && *position == 1.0)));
    }

    #[test]
    fn reps_take_the_first_forward_transition_in_their_window() {
        let mut p = plan(DrillKind::Loop);
        for m in [0.0, 40.0, 80.0, 120.0] {
            p.mark_rep(m);
        }
        let r = report(vec![
            t(10.0, 1, 2, 82.0, Some(90.0)),
            t(35.0, 2, 1, 20.0, None), // re-cue cut back to A: ignored
            t(50.0, 1, 2, 60.0, Some(40.0)),
            t(60.0, 1, 2, 99.0, Some(99.0)), // second in the same rep: ignored
            t(130.0, 1, 2, 75.0, Some(70.0)),
        ]);
        let res = DrillResult::score(&p, &r);
        let scores: Vec<Option<f32>> = res.reps.iter().map(|r| r.score).collect();
        assert_eq!(scores, vec![Some(82.0), Some(60.0), None, Some(75.0)]);
        assert_eq!(res.reps[1].transition, Some(2));
        assert_eq!(res.reps[0].axes[Axis::BeatDrift.index()], Some(90.0));
        assert_eq!(res.passed(), 2);
        assert_eq!(res.best(), Some(82.0));
        assert_eq!(res.trend(), Some(-7.0));
        assert!((res.mean().unwrap() - 72.333).abs() < 0.01);
        let md = res.to_markdown(&p, &r);
        assert!(
            md.contains("| 3 | – | +0.0% | no transition | no |"),
            "{md}"
        );
        assert!(
            res.summary()
                .starts_with("Loop drill: 2/4 reps at or above 70")
        );
    }

    #[test]
    fn blind_reps_are_scored_on_beat_drift_only() {
        let mut p = plan(DrillKind::Blind);
        p.mark_rep(0.0);
        p.mark_rep(40.0);
        let r = report(vec![
            t(10.0, 1, 2, 30.0, Some(88.0)),
            t(50.0, 1, 2, 95.0, None),
        ]);
        let res = DrillResult::score(&p, &r);
        assert_eq!(res.reps[0].score, Some(88.0));
        assert!(res.reps[0].passed, "levels don't count in a blind drill");
        assert_eq!(res.reps[1].score, None, "a cut has no drift to score");
        // No marks at all: the whole session is one rep. The ladder scores drift too.
        let q = plan(DrillKind::TempoLadder);
        let res = DrillResult::score(&q, &r);
        assert_eq!(res.reps.len(), 1);
        assert_eq!(res.reps[0].score, Some(88.0));
        assert_eq!(res.top_rung_pct(), Some(2.0));
        let l = plan(DrillKind::Loop);
        assert_eq!(DrillResult::score(&l, &r).reps[0].score, Some(30.0));
    }
}
