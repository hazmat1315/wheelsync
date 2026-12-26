//! Tier 1 (audio-only) versions of the axes that need to know which track is which.
//!
//! Dead air, gain match and clipping are measured from the mix exactly as for an in-app
//! recording (`score.rs`, with import-aware wording). These three can't be, so they say
//! what they did measure and no more:
//!
//! * **beat drift** — an *estimate*, never scored: how much of the beat's definition the
//!   blend kept compared with each track alone (share of onset strength within ±25 ms of
//!   the blend's own beat grid), and the tempo before vs after. No milliseconds, no
//!   "which deck": a flam and a loose-grooved track sound alike from the mix.
//! * **phrase alignment** — a **cut** is scored: the incoming track's first onset
//!   against its own bar grid (from the mix after the cut, bar 1 by accent analysis; if
//!   bar 1 can't be found the check is an estimate). A **blend** is an estimate, not
//!   scored: where the incoming track's bar 1 fell under the outgoing one is hidden in
//!   the mixture.
//! * **key** — keys detected from the mix just before and just after the transition
//!   (each track alone there), compared on the Camelot wheel: still "likely".

use crate::report::{Axis, AxisReport, Finding, clock};
use crate::score::{Ctx, PHRASE_BARS, clamp_score};
use serde_json::json;
use wheelsync_audio::analysis::{estimate_beats_in, spectral_flux};
use wheelsync_audio::features::{MIN_CONFIDENCE, estimate_meter};

/// Beat window for the definition measure, seconds.
const BEAT_WINDOW_S: f64 = 0.025;
/// Shortest solo stretch a tempo/key is read from, seconds.
const MIN_SOLO_S: f64 = 6.0;
/// Estimate bands (see [`estimated_beat_drift`]).
const LOOSE_RETAINED: f64 = 0.8;
const UNSTEADY_RETAINED: f64 = 0.6;
const LOOSE_TEMPO_PCT: f64 = 0.6;
const UNSTEADY_TEMPO_PCT: f64 = 1.5;

/// Tempo of a stretch of the recording, BPM.
fn tempo(c: &Ctx, a: f64, b: f64) -> Option<(f64, f64)> {
    if b - a < MIN_SOLO_S {
        return None;
    }
    let buf = c.audio_region(a, b);
    let g = estimate_beats_in(&buf, 0.0, b - a)?;
    Some((g.bpm as f64, a + g.beat_offset_s))
}

/// Share of the stretch's onset strength within ±[`BEAT_WINDOW_S`] of its own beat grid,
/// over the share of time those windows cover (1 = no concentration on the beat).
fn definition(c: &Ctx, a: f64, b: f64) -> Option<f64> {
    let (bpm, offset) = tempo(c, a, b)?;
    let buf = c.audio_region(a, b);
    let env = spectral_flux(&buf, 0.0, b - a);
    let beat = 60.0 / bpm;
    let (mut on, mut all) = (0.0f64, 0.0f64);
    for (i, v) in env.values.iter().enumerate() {
        let t = a + env.start_s + i as f64 * env.hop_s;
        let ph = ((t - offset) / beat).rem_euclid(1.0) * beat;
        let d = ph.min(beat - ph);
        all += *v as f64;
        if d <= BEAT_WINDOW_S {
            on += *v as f64;
        }
    }
    (all > 0.0).then(|| (on / all) / (2.0 * BEAT_WINDOW_S / beat))
}

/// Tempo ratio folded to the nearest of ½×/1×/2×, as a percentage gap.
fn tempo_gap_pct(a: f64, b: f64) -> f64 {
    [0.5, 1.0, 2.0]
        .iter()
        .map(|m| (b * m / a - 1.0).abs() * 100.0)
        .fold(f64::MAX, f64::min)
}

/// The estimate (module docs). `None` score; `metrics.estimate` drives the hedged tip.
pub fn estimated_beat_drift(c: &Ctx) -> AxisReport {
    let seg = c.seg;
    if !seg.blend || seg.end_s - seg.start_s < 4.0 {
        return AxisReport::not_applicable(Axis::BeatDrift, "A cut: no overlap to keep in time");
    }
    let (pre, post) = (c.pre(), c.post());
    let b1 = seg.end_s.min(seg.start_s + 60.0);
    let d_pre = definition(c, pre.0, pre.1);
    let d_post = definition(c, post.0, post.1);
    let d_blend = definition(c, seg.start_s, b1);
    let t_pre = tempo(c, pre.0, pre.1).map(|t| t.0);
    let t_post = tempo(c, post.0, post.1).map(|t| t.0);
    let unclear = |why: &str| AxisReport {
        axis: Axis::BeatDrift,
        score: None,
        fault: false,
        headline: format!("Not estimated: {why} (imported, audio only)"),
        findings: vec![],
        tips: vec![],
        metrics: json!({"estimate": "unclear", "attribution": "none", "not_applicable": why}),
    };
    let (Some(dp), Some(dq), Some(db)) = (d_pre, d_post, d_blend) else {
        return unclear("no steady beat to compare before, during and after the blend");
    };
    let retained = db / (0.5 * (dp + dq)).max(1e-6);
    let gap = match (t_pre, t_post) {
        (Some(a), Some(b)) => Some(tempo_gap_pct(a, b)),
        _ => None,
    };
    let g = gap.unwrap_or(0.0);
    let estimate = if retained < UNSTEADY_RETAINED || g > UNSTEADY_TEMPO_PCT {
        "unsteady"
    } else if retained < LOOSE_RETAINED || g > LOOSE_TEMPO_PCT {
        "loose"
    } else {
        "steady"
    };
    // Where it was least defined: 4 s windows through the blend.
    let mut worst: Option<(f64, f64)> = None;
    let mut t = seg.start_s;
    while t + 4.0 <= b1 + 1e-9 {
        if let Some(d) = definition(c, t, t + 4.0)
            && worst.is_none_or(|w| d < w.1)
        {
            worst = Some((t + 2.0, d));
        }
        t += 2.0;
    }
    let at = worst.map_or(seg.crossover_s, |w| w.0);
    let mut findings = Vec::new();
    if estimate != "steady" {
        findings.push(Finding {
            at_s: at,
            text: format!(
                "Estimated from the mix: the beat kept about {:.0}% of its definition through the blend (least around {})",
                (100.0 * retained).min(100.0),
                clock(at)
            ),
        });
        if let (Some(a), Some(b)) = (t_pre, t_post)
            && g > LOOSE_TEMPO_PCT
        {
            findings.push(Finding {
                at_s: seg.end_s,
                text: format!(
                    "Tempo before the blend ≈ {a:.1} BPM, after it ≈ {b:.1} BPM ({g:.1}% apart, estimated)"
                ),
            });
        }
    }
    let words = match estimate {
        "steady" => "beat stayed steady through the blend",
        "loose" => "beat may have loosened in the blend",
        _ => "beats likely drifted apart in the blend",
    };
    AxisReport {
        axis: Axis::BeatDrift,
        score: None,
        fault: false,
        headline: format!(
            "Estimated, not scored: {words}; which track drifted can't be told from the mix"
        ),
        findings,
        tips: vec![],
        metrics: json!({
            "estimate": estimate, "attribution": "none",
            "beat_definition_retained": retained,
            "bpm_before": t_pre, "bpm_after": t_post, "tempo_gap_pct": gap,
            "least_defined_at_s": worst.map(|w| w.0),
        }),
    }
}

/// Phrase alignment from the mix alone (module docs).
pub fn audio_phrase(c: &Ctx) -> AxisReport {
    let seg = c.seg;
    let post = c.post();
    if seg.blend {
        let bpm = tempo(c, c.pre().0, c.pre().1).map(|t| t.0);
        let bars = bpm.map(|b| (seg.end_s - seg.start_s) * b / 60.0 / 4.0);
        return AxisReport {
            axis: Axis::PhraseAlignment,
            score: None,
            fault: false,
            headline: match bars {
                Some(n) => format!(
                    "Estimated, not scored: a blend of about {n:.0} bars; where each track's bar 1 fell needs the source tracks"
                ),
                None => {
                    "Estimated, not scored: where each track's bar 1 fell needs the source tracks"
                        .into()
                }
            },
            findings: vec![],
            tips: vec![],
            metrics: json!({
                "estimate": "unattributed", "attribution": "none",
                "overlap_bars_estimated": bars, "bpm_before": bpm,
            }),
        };
    }
    // A cut: the incoming track's first onset on its own bar grid.
    let Some((bpm, offset)) = tempo(c, post.0, post.1) else {
        return AxisReport::not_applicable(
            Axis::PhraseAlignment,
            "No steady beat after the cut to count bars on",
        );
    };
    let entry = {
        let (a, b) = (seg.in_audible_s - 0.5, seg.in_audible_s + 1.5);
        let env = spectral_flux(&c.audio_region(a, b), 0.0, b - a);
        let max = env.values.iter().copied().fold(0.0f32, f32::max);
        env.values
            .iter()
            .position(|v| *v >= 0.3 * max && max > 0.0)
            .map(|i| a + env.start_s + i as f64 * env.hop_s)
    };
    let Some(entry) = entry else {
        return AxisReport::not_applicable(Axis::PhraseAlignment, "No clear start after the cut");
    };
    let buf = c.audio_region(post.0, post.1);
    let meter = estimate_meter(&buf, bpm as f32, offset - post.0, f64::NAN);
    let beat = 60.0 / bpm;
    let known = meter.is_some_and(|m| m.confidence >= MIN_CONFIDENCE);
    let (bpb, bar_line) = match meter {
        Some(m) => (m.beats_per_bar.max(1) as f64, post.0 + m.downbeat_offset_s),
        None => (4.0, offset),
    };
    let beats = (entry - bar_line) / beat;
    let off_beats = {
        let r = beats.rem_euclid(bpb);
        r.min(bpb - r)
    };
    let mut metrics = json!({
        "incoming_off_bar_beats": off_beats, "bar_one_assumed": !known,
        "attribution": "none", "bpm_after": bpm, "phrase_bars": PHRASE_BARS,
        "entry_s": entry,
    });
    if !known {
        metrics["estimate"] = json!("unattributed");
        return AxisReport {
            axis: Axis::PhraseAlignment,
            score: None,
            fault: false,
            headline: format!(
                "Estimated, not scored: the cut came in {off_beats:.1} beats from a beat-grid bar line (bar 1 not found in the mix)"
            ),
            findings: vec![],
            tips: vec![],
            metrics,
        };
    }
    let fault = off_beats > 0.5;
    AxisReport {
        axis: Axis::PhraseAlignment,
        score: Some(clamp_score(if fault { 65.0 } else { 100.0 })),
        fault,
        headline: if fault {
            format!("Cut: the incoming track started {off_beats:.1} beats off its bar line")
        } else {
            "Cut: the incoming track started on its bar line".into()
        },
        findings: if fault {
            vec![Finding {
                at_s: entry,
                text: format!("The incoming track started {off_beats:.1} beats off its bar line"),
            }]
        } else {
            vec![]
        },
        tips: if fault {
            vec!["Cue the incoming track on a downbeat (bar 1 of its intro) so the cut lands on the bar.".into()]
        } else {
            vec![]
        },
        metrics,
    }
}

/// Keys from the mix before and after the transition (module docs).
pub fn audio_key_check(c: &Ctx) -> (Option<String>, bool) {
    let (pre, post) = (c.pre(), c.post());
    if pre.1 - pre.0 < MIN_SOLO_S || post.1 - post.0 < MIN_SOLO_S {
        return (None, false);
    }
    let ko = wheelsync_audio::key::detect_key(&c.audio_region(pre.0, pre.1));
    let ki = wheelsync_audio::key::detect_key(&c.audio_region(post.0, post.1));
    let (Some(ko), Some(ki)) = (ko, ki) else {
        return (None, false);
    };
    if ko.is_compatible(ki) {
        return (None, true);
    }
    let d = (ki.number() as i32 - ko.number() as i32).rem_euclid(12);
    let steps = d.min(12 - d);
    (
        Some(format!(
            "Likely key clash: {} → {} as heard in the mix before and after the transition \
             ({steps} step{} apart on the Camelot wheel). Detected from the mixed audio and \
             key detection can mistake relative major/minor, so trust your ears.",
            ko.camelot(),
            ki.camelot(),
            if steps == 1 { "" } else { "s" }
        )),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_gap_folds_half_and_double_time() {
        assert!(tempo_gap_pct(128.0, 128.0) < 1e-9);
        assert!((tempo_gap_pct(128.0, 64.0)).abs() < 1e-9);
        assert!((tempo_gap_pct(120.0, 123.0) - 2.5).abs() < 1e-9);
    }
}
