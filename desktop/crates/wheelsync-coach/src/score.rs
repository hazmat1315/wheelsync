//! The five scoring axes and the passive key check. Every number in a headline, finding
//! or tip is measured from the recording, its timeline or the event log.
//!
//! | axis | measured from | fault when |
//! |---|---|---|
//! | dead air | BS.1770 100 ms windows vs the tracks' own level | ≥ 1 s more than 20 LU under it |
//! | gain match | gated LUFS of outgoing alone vs incoming alone | step > 3 LU (or blend bump > 3 LU) |
//! | clipping | master samples: limiter knee, full-scale runs, 4× true peak | limiter > 2 % of the blend, any hard clip, > 0 dBTP |
//! | beat drift | engine playheads on both grids, corrected by spectral-flux grid fit | 90th-percentile offset > 20 ms, or tempos unmatched |
//! | phrase alignment | track positions on bar/phrase grids (`phrase.rs` maths) | entry off the bar line / off the outgoing phrase, exit mid-phrase |

use crate::measure::{
    self, ClipStats, Dropout, LoudnessMap, PhaseResult, TrackGrid, deck_beat_times, frame_at,
    grid_fit_ms, percentile, timeline_median,
};
use crate::report::{Axis, AxisReport, Finding, clock};
use crate::segment::{AUDIBLE_GAIN, Segment};
use crate::session::{CoachEvent, Session, TrackRef};
use serde_json::json;
use wheelsync_audio::AudioBuffer;
use wheelsync_audio::analysis::band_energy_db;
use wheelsync_audio::dsp::gain_to_db;
use wheelsync_autodj::select::pitched_key;

/// Phrase length used for phrase checks, bars.
pub const PHRASE_BARS: u32 = 8;
/// Fault thresholds (see the module table).
pub const GAIN_STEP_FAULT_LU: f32 = 3.0;
pub const DRIFT_FAULT_MS: f64 = 20.0;
pub const LIMITER_FAULT_FRACTION: f32 = 0.02;
/// Sub-bass band for the band-level collision check, Hz.
pub const SUB_BASS_HZ: (f64, f64) = (20.0, 120.0);
/// Channel gain (−6 dB) above which a deck's bass counts as "up".
const BASS_GAIN: f32 = 0.5;
/// Both basses up for this many bars or more earns the sub-bass tip.
const BASS_OVERLAP_BARS: f64 = 4.0;
/// A track "has sub-bass" if its sub band alone is above this (dB re full-scale sine).
const SUB_PRESENT_DB: f32 = -45.0;
/// Longest stretch of a window read for audio measurements, seconds.
const MAX_AUDIO_WINDOW_S: f64 = 180.0;
/// Solo context used for gain and grid checks, seconds.
const SOLO_S: f64 = 15.0;
/// Imported recordings: the blend's sub band this far above either track alone is the
/// audio evidence of two bass lines at once (no EQ state to confirm it).
pub const SUB_RISE_DB: f32 = 2.5;

/// Everything the scorers look at for one transition.
pub struct Ctx<'a> {
    pub session: &'a Session,
    pub seg: &'a Segment,
    pub loudness: &'a LoudnessMap,
    /// Recording audio from `audio_start_s` covering pre, window and post.
    pub audio: &'a AudioBuffer,
    pub audio_start_s: f64,
}

impl Ctx<'_> {
    fn out_track(&self) -> Option<&TrackRef> {
        self.session.track(self.seg.from_track)
    }
    fn in_track(&self) -> Option<&TrackRef> {
        self.session.track(self.seg.to_track)
    }
    fn out_deck(&self) -> usize {
        self.seg.from_deck.index()
    }
    fn in_deck(&self) -> usize {
        self.seg.to_deck.index()
    }
    /// The recording came from another DJ app: no deck state or control log, so trims,
    /// faders, EQ and Wheelsync's master limiter are unknown and never quoted.
    pub(crate) fn imported(&self) -> bool {
        self.session.import.is_some()
    }
    pub(crate) fn deck_name(&self, incoming: bool) -> String {
        if self.imported() {
            return if incoming {
                "the incoming track".into()
            } else {
                "the outgoing track".into()
            };
        }
        let d = if incoming {
            self.seg.to_deck
        } else {
            self.seg.from_deck
        };
        format!("deck {d}")
    }
    /// Pre context limited to the last `SOLO_S`; post to the first.
    pub(crate) fn pre(&self) -> (f64, f64) {
        (self.seg.pre.0.max(self.seg.pre.1 - SOLO_S), self.seg.pre.1)
    }
    pub(crate) fn post(&self) -> (f64, f64) {
        (
            self.seg.post.0,
            self.seg.post.1.min(self.seg.post.0 + SOLO_S),
        )
    }
    pub(crate) fn audio_region(&self, t0: f64, t1: f64) -> AudioBuffer {
        let sr = self.audio.sample_rate as f64;
        let a = (((t0 - self.audio_start_s).max(0.0)) * sr) as usize;
        let b = (((t1 - self.audio_start_s).max(0.0)) * sr) as usize;
        let n = self.audio.frames();
        let (a, b) = (a.min(n), b.min(n).max(a.min(n)));
        AudioBuffer {
            sample_rate: self.audio.sample_rate,
            samples: self.audio.samples[a * 2..b * 2].to_vec(),
        }
    }
    fn grid(&self, t: Option<&TrackRef>) -> Option<TrackGrid> {
        let t = t?;
        let bpm = t.bpm.filter(|b| wheelsync_core::Bpm(*b).is_plausible())? as f64;
        Some(TrackGrid {
            bpm,
            offset_s: t.beat_offset_s,
        })
    }
    fn events_in(&self, t0: f64, t1: f64) -> impl Iterator<Item = &CoachEvent> {
        self.session
            .events
            .iter()
            .filter(move |e| e.t_s >= t0 && e.t_s <= t1)
    }
}

/// Channel gain above which a deck is "in the fade" (−40 dB).
const FADE_GAIN: f32 = 0.01;

/// The whole fade of a blend: from the incoming channel first opening (> −40 dB) to the
/// outgoing channel fully closing, scanning out from the audible window. Measures what
/// the DJ did with the faders rather than where each track crossed −20 dB.
fn fade_span(c: &Ctx) -> (f64, f64) {
    let tl = &c.session.timeline;
    let (od, id) = (c.out_deck(), c.in_deck());
    let step = wheelsync_audio::output::TIMELINE_STEP_S;
    let idx = |t: f64| ((t / step).round().max(0.0) as usize).min(tl.len().saturating_sub(1));
    let open = |i: usize, d: usize, track: Option<u64>| {
        let f = &tl[i].decks[d];
        f.playing && f.track_id == track && f.gain > FADE_GAIN
    };
    let mut a = idx(c.seg.in_audible_s);
    while a > 0 && open(a - 1, id, c.seg.to_track) {
        a -= 1;
    }
    let mut b = idx(c.seg.out_silent_s);
    while b + 1 < tl.len() && open(b + 1, od, c.seg.from_track) {
        b += 1;
    }
    (tl[a].t_s, tl[b].t_s)
}

pub(crate) fn clamp_score(v: f64) -> f32 {
    (v.clamp(0.0, 100.0) * 10.0).round() as f32 / 10.0
}

// ------------------------------------------------------------------ dead air

pub fn dead_air(c: &Ctx) -> AxisReport {
    let seg = c.seg;
    let base = match (
        c.loudness.gated_lufs(c.pre().0, c.pre().1),
        c.loudness.gated_lufs(c.post().0, c.post().1),
    ) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => -23.0,
    };
    let t0 = (seg.start_s - 3.0).max(seg.pre.0);
    let t1 = (seg.end_s + 3.0).min(seg.post.1.max(seg.end_s));
    let drops: Vec<Dropout> = measure::dropouts(c.loudness, t0, t1, base, &c.session.gaps);
    let total: f64 = drops.iter().map(Dropout::len_s).sum();
    let penalty: f64 = drops.iter().map(|d| 20.0 + 20.0 * d.len_s()).sum();
    let score = clamp_score(100.0 - penalty);
    let metrics = json!({
        "baseline_lufs": base,
        "dropouts": drops.iter().map(|d| json!({"start_s": d.start_s, "len_s": d.len_s(), "floor_lufs": d.floor_lufs})).collect::<Vec<_>>(),
        "total_s": total,
    });
    if drops.is_empty() {
        return AxisReport {
            axis: Axis::DeadAir,
            score: Some(score),
            fault: false,
            headline: "No gaps: the level never fell away during the transition".into(),
            findings: vec![],
            tips: vec![],
            metrics,
        };
    }
    let worst = drops
        .iter()
        .max_by(|a, b| a.len_s().total_cmp(&b.len_s()))
        .unwrap();
    let findings = drops
        .iter()
        .map(|d| Finding {
            at_s: d.start_s,
            text: format!(
                "{:.1} s of near-silence ({:.0} LU under the tracks' level)",
                d.len_s(),
                (base - d.floor_lufs).min(99.0)
            ),
        })
        .collect();
    let mut tips = Vec::new();
    if !seg.blend {
        tips.push(format!(
            "{} went quiet at {} and {} only came in at {}. Have the incoming track cued \
             and running (fader down) a phrase early, then open its fader as the outgoing \
             outro starts so there is always something playing.",
            capital(&c.deck_name(false)),
            clock(seg.out_silent_s),
            c.deck_name(true),
            clock(seg.in_audible_s),
        ));
    } else {
        tips.push(format!(
            "The level dropped away for {:.1} s at {} while both decks were up — if the \
             track has a silent break there, mix past it or choose a later mix-out point.",
            worst.len_s(),
            clock(worst.start_s)
        ));
    }
    if worst.len_s() >= 2.0 {
        tips.push(
            "On a cut, fire the incoming track on the outgoing track's last beat (cue it on \
             its first downbeat) so the gap is zero."
                .into(),
        );
    }
    AxisReport {
        axis: Axis::DeadAir,
        score: Some(score),
        fault: true,
        headline: format!(
            "{:.1} s of dead air in {} gap{}",
            total,
            drops.len(),
            if drops.len() == 1 { "" } else { "s" }
        ),
        findings,
        tips,
        metrics,
    }
}

pub(crate) fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

// ------------------------------------------------------------------ gain match

pub fn gain_match(c: &Ctx) -> AxisReport {
    let (pre, post) = (c.pre(), c.post());
    let (Some(lo), Some(li)) = (
        (pre.1 - pre.0 >= 3.0)
            .then(|| c.loudness.gated_lufs(pre.0, pre.1))
            .flatten(),
        (post.1 - post.0 >= 3.0)
            .then(|| c.loudness.gated_lufs(post.0, post.1))
            .flatten(),
    ) else {
        return AxisReport::not_applicable(
            Axis::GainMatch,
            "Not enough of each track alone (≥ 3 s) to compare levels",
        );
    };
    let step = li - lo;
    let blend = c
        .seg
        .blend
        .then(|| c.loudness.gated_lufs(c.seg.start_s, c.seg.end_s))
        .flatten();
    let bump = blend.map(|b| b - lo.max(li)).unwrap_or(0.0);
    let score = clamp_score(
        100.0 - 12.5 * (step.abs() - 1.0).max(0.0) as f64 - 10.0 * (bump - 3.0).max(0.0) as f64,
    );
    let tl = &c.session.timeline;
    let (od, id) = (c.out_deck(), c.in_deck());
    let in_trim =
        timeline_median(tl, post.0, post.1, |f| f.decks[id].trim_db as f64).unwrap_or(0.0);
    let in_gain = timeline_median(tl, post.0, post.1, |f| f.decks[id].gain as f64).unwrap_or(1.0);
    let out_trim = timeline_median(tl, pre.0, pre.1, |f| f.decks[od].trim_db as f64).unwrap_or(0.0);
    let known = !c.imported();
    let metrics = json!({
        "outgoing_lufs": lo, "incoming_lufs": li, "step_lu": step,
        "blend_lufs": blend, "blend_bump_lu": bump,
        "incoming_trim_db": known.then_some(in_trim),
        "outgoing_trim_db": known.then_some(out_trim),
        "incoming_gain_db": known.then(|| gain_to_db(in_gain as f32)),
    });
    let step_fault = step.abs() > GAIN_STEP_FAULT_LU;
    let bump_fault = bump > 3.0;
    let mut findings = Vec::new();
    let mut tips = Vec::new();
    if step_fault {
        let louder = if step > 0.0 { "louder" } else { "quieter" };
        findings.push(Finding {
            at_s: c.seg.end_s,
            text: format!(
                "Incoming track settled {:.1} LU {louder} than the outgoing one ({lo:.1} → {li:.1} LUFS)",
                step.abs()
            ),
        });
        if known {
            tips.push(format!(
                "Match levels before the blend: {} trim was {in_trim:+.1} dB — set it about \
                 {:+.0} dB so both channel meters peak in the same place while you cue.",
                c.deck_name(true),
                in_trim - step as f64,
            ));
        } else {
            tips.push(format!(
                "Match levels before the blend: turn the incoming track's trim {} about \
                 {:.0} dB so both channel meters peak in the same place while you cue.",
                if step > 0.0 { "down" } else { "up" },
                step.abs()
            ));
        }
        if known && step > 0.0 && in_gain < 0.99 {
            tips.push(format!(
                "Riding the incoming channel fader down ({:.1} dB) didn't cover it — fix it \
                 with trim so the fader can sit at the top.",
                gain_to_db(in_gain as f32)
            ));
        }
    }
    if bump_fault {
        findings.push(Finding {
            at_s: c.seg.crossover_s,
            text: format!("The blend was {bump:.1} LU louder than either track alone"),
        });
        tips.push(
            "Both tracks were at full level together: bring the incoming fader up while \
             taking the outgoing one down (or use the smooth crossfader curve) so the \
             overlap doesn't jump in level."
                .into(),
        );
    }
    AxisReport {
        axis: Axis::GainMatch,
        score: Some(score),
        fault: step_fault || bump_fault,
        headline: format!(
            "{lo:.1} → {li:.1} LUFS ({step:+.1} LU){}",
            if c.seg.blend {
                format!(", blend {:+.1} LU", bump)
            } else {
                String::new()
            }
        ),
        findings,
        tips,
        metrics,
    }
}

// ------------------------------------------------------------------ clipping

pub fn clipping(c: &Ctx) -> AxisReport {
    let seg = c.seg;
    let (t0, t1) = if seg.blend {
        (seg.start_s, seg.end_s.min(seg.start_s + MAX_AUDIO_WINDOW_S))
    } else {
        (seg.start_s - 2.0, seg.end_s + 2.0)
    };
    let region = c.audio_region(t0, t1.max(t0 + 1.0));
    let s: ClipStats = measure::clip_stats(&region);
    let tl = &c.session.timeline;
    let deck_peak = |d: usize| {
        tl.iter()
            .filter(|f| f.t_s >= t0 && f.t_s < t1)
            .map(|f| f.decks[d].peak)
            .fold(0.0f32, f32::max)
    };
    let (po, pi) = (deck_peak(c.out_deck()), deck_peak(c.in_deck()));
    let over = s.true_peak_dbtp > 0.0;
    let known = !c.imported();
    // 15 points per percent of the time on the limiter: the fault line (2 %) scores 70,
    // and a blend that squashes its kicks a tenth of the time scores 0.
    let score = clamp_score(
        100.0
            - 1500.0 * s.limiter_fraction as f64
            - 3.0 * s.hard_clips.min(20) as f64
            - if over { 10.0 } else { 0.0 },
    );
    let fault = s.limiter_fraction > LIMITER_FAULT_FRACTION || s.hard_clips > 0 || over;
    let mut findings = Vec::new();
    let mut tips = Vec::new();
    // Band-level check: two bass lines at once. The engine knows each channel's gain and
    // low EQ, so "both basses up" is measured per deck; the band energy of each track
    // alone confirms both actually have sub-bass to collide.
    let mut sub = json!(null);
    if seg.blend && seg.end_s - seg.start_s >= 2.0 {
        let band = |a: f64, b: f64| {
            band_energy_db(
                &c.audio_region(a, b),
                0.0,
                b - a,
                SUB_BASS_HZ.0,
                SUB_BASS_HZ.1,
            )
        };
        let (pre, post) = (c.pre(), c.post());
        let b_pre = band((pre.1 - 8.0).max(pre.0), pre.1);
        let b_post = band(post.0, (post.0 + 8.0).min(post.1));
        let b_blend = band(seg.start_s, seg.end_s.min(seg.start_s + MAX_AUDIO_WINDOW_S));
        let (od, id) = (c.out_deck(), c.in_deck());
        let both_bass: Vec<f64> = tl
            .iter()
            .filter(|f| f.t_s >= seg.start_s && f.t_s <= seg.end_s)
            .filter(|f| {
                let (o, i) = (&f.decks[od], &f.decks[id]);
                o.gain >= BASS_GAIN
                    && i.gain >= BASS_GAIN
                    && o.eq_low_db > -6.0
                    && i.eq_low_db > -6.0
            })
            .map(|f| f.t_s)
            .collect();
        let both_s = both_bass.len() as f64 * wheelsync_audio::output::TIMELINE_STEP_S;
        let bar_s = c.grid(c.out_track()).map_or(2.0, |g| 4.0 * 60.0 / g.bpm);
        let has_sub = b_pre > SUB_PRESENT_DB && b_post > SUB_PRESENT_DB;
        sub = json!({"pre_db": b_pre, "post_db": b_post, "blend_db": b_blend, "both_bass_open_s": both_s, "both_bass_open_bars": both_s / bar_s});
        // An imported recording has no channel/EQ state: only the audio evidence counts
        // (the sub band during the blend clearly above either track alone, long enough
        // to matter), and the wording stays "possible".
        let rise = b_blend - b_pre.max(b_post);
        let blend_bars = (seg.end_s - seg.start_s) / bar_s;
        if !known {
            sub["both_bass_open_s"] = json!(null);
            sub["both_bass_open_bars"] = json!(null);
            sub["blend_rise_db"] = json!(rise);
        }
        if !known && has_sub && rise >= SUB_RISE_DB && blend_bars >= BASS_OVERLAP_BARS {
            findings.push(Finding {
                at_s: seg.start_s,
                text: format!(
                    "Sub-bass ran {rise:.1} dB above either track alone through the blend"
                ),
            });
            tips.push(
                "Possible sub-bass collision: swap the bass instead of stacking it — cut the \
                 outgoing track's low EQ as the incoming bass comes in."
                    .into(),
            );
        } else if known && has_sub && both_s >= BASS_OVERLAP_BARS * bar_s {
            findings.push(Finding {
                at_s: both_bass[0],
                text: format!(
                    "Both channels were up with their low EQ open for {:.0} bars ({both_s:.1} s)",
                    both_s / bar_s
                ),
            });
            tips.push(format!(
                "Possible sub-bass collision: swap the bass instead of stacking it — cut \
                 {}'s low EQ as the incoming bass comes in.",
                c.deck_name(false)
            ));
        }
    }
    if !known && s.limiter_fraction > LIMITER_FAULT_FRACTION {
        // Another app's master: whether a limiter caught it is unknown; what was measured
        // is how long the mix sat right at the ceiling.
        findings.push(Finding {
            at_s: t0,
            text: format!(
                "The mix sat above −1 dBFS for {:.0}% of the {} ({:.1} s), true peak {:.1} dBTP",
                100.0 * s.limiter_fraction,
                if seg.blend { "blend" } else { "cut" },
                s.limiter_s,
                s.true_peak_dbtp
            ),
        });
        tips.insert(
            0,
            "Leave headroom for two tracks: pull both channel trims down ~3 dB before the \
             overlap instead of leaning on the master or a limiter."
                .into(),
        );
    } else if s.limiter_fraction > LIMITER_FAULT_FRACTION {
        findings.push(Finding {
            at_s: t0,
            text: format!(
                "Master limiter working on {:.0}% of the {} ({:.1} s), true peak {:.1} dBTP",
                100.0 * s.limiter_fraction,
                if seg.blend { "blend" } else { "cut" },
                s.limiter_s,
                s.true_peak_dbtp
            ),
        });
        tips.insert(
            0,
            format!(
                "Leave headroom for two tracks: deck peaks into the master reached {:.1} dB \
                 ({}) and {:.1} dB ({}). Pull both channels (or the master) down ~3 dB \
                 before the overlap.",
                gain_to_db(po),
                c.deck_name(false),
                gain_to_db(pi),
                c.deck_name(true)
            ),
        );
    }
    if s.hard_clips > 0 {
        findings.push(Finding {
            at_s: t0,
            text: format!(
                "{} hard clip{} (full-scale runs) in the recording",
                s.hard_clips,
                if s.hard_clips == 1 { "" } else { "s" }
            ),
        });
        tips.push(
            "Full-scale runs mean the source itself is clipped or gain was pushed past the \
             limiter — lower the trim of the hotter track."
                .into(),
        );
    }
    tips.truncate(3);
    // Imported: no Wheelsync limiter and no per-deck peaks; the near-ceiling time is
    // stored as `hot_*` so tips written about "the limiter" are never chosen for it.
    let metrics = if known {
        json!({
            "limiter_fraction": s.limiter_fraction, "limiter_s": s.limiter_s,
            "hard_clips": s.hard_clips, "true_peak_dbtp": s.true_peak_dbtp,
            "sample_peak_dbfs": s.sample_peak_dbfs,
            "deck_peak_out_db": gain_to_db(po), "deck_peak_in_db": gain_to_db(pi),
            "sub_bass": sub,
        })
    } else {
        json!({
            "hot_fraction": s.limiter_fraction, "hot_s": s.limiter_s,
            "hard_clips": s.hard_clips, "true_peak_dbtp": s.true_peak_dbtp,
            "sample_peak_dbfs": s.sample_peak_dbfs,
            "sub_bass": sub,
        })
    };
    AxisReport {
        axis: Axis::Clipping,
        score: Some(score),
        fault,
        headline: if !known && (s.limiter_fraction > 0.0 || s.hard_clips > 0) {
            format!(
                "Above −1 dBFS on {:.0}% of it, {} hard clips, peak {:.1} dBTP",
                100.0 * s.limiter_fraction,
                s.hard_clips,
                s.true_peak_dbtp
            )
        } else if !known {
            format!(
                "Clean: peak {:.1} dBTP, never above −1 dBFS",
                s.true_peak_dbtp
            )
        } else if s.limiter_fraction > 0.0 || s.hard_clips > 0 {
            format!(
                "Limiter on {:.0}% of it, {} hard clips, peak {:.1} dBTP",
                100.0 * s.limiter_fraction,
                s.hard_clips,
                s.true_peak_dbtp
            )
        } else {
            format!(
                "Clean: peak {:.1} dBTP, limiter never engaged",
                s.true_peak_dbtp
            )
        },
        findings,
        tips,
        metrics,
    }
}

// ------------------------------------------------------------------ beat drift

/// The grid-fit correction of one deck in its solo context: (ms, measured?).
fn solo_fit(c: &Ctx, incoming: bool, grid: TrackGrid) -> Option<f64> {
    let (deck, track, (a, b)) = if incoming {
        (c.in_deck(), c.seg.to_track, c.post())
    } else {
        (c.out_deck(), c.seg.from_track, c.pre())
    };
    if b - a < 3.0 {
        return None;
    }
    let beats = deck_beat_times(&c.session.timeline, deck, track, grid, a, b);
    let audio = c.audio_region(a - 0.5, b + 0.5);
    grid_fit_ms(&audio, a - 0.5, &beats)
}

pub fn beat_drift(c: &Ctx) -> (AxisReport, Option<f64>) {
    let seg = c.seg;
    if !seg.blend || seg.end_s - seg.start_s < 1.0 {
        return (
            AxisReport::not_applicable(Axis::BeatDrift, "A cut: no overlap to keep in time"),
            None,
        );
    }
    let (Some(go), Some(gi)) = (c.grid(c.out_track()), c.grid(c.in_track())) else {
        return (
            AxisReport::not_applicable(Axis::BeatDrift, "No beat grid for one of the tracks"),
            None,
        );
    };
    let tl = &c.session.timeline;
    // Only where both are actually heard.
    let both: Vec<f64> = tl
        .iter()
        .filter(|f| f.t_s >= seg.start_s && f.t_s <= seg.end_s)
        .filter(|f| {
            f.decks[c.out_deck()].gain >= AUDIBLE_GAIN && f.decks[c.in_deck()].gain >= AUDIBLE_GAIN
        })
        .map(|f| f.t_s)
        .collect();
    let (Some(&t0), Some(&t1)) = (both.first(), both.last()) else {
        return (
            AxisReport::not_applicable(Axis::BeatDrift, "Both decks were never up together"),
            None,
        );
    };
    let r = measure::phase_track(
        tl,
        c.out_deck(),
        seg.from_track,
        go,
        c.in_deck(),
        seg.to_track,
        gi,
        t0,
        t1 + 1e-6,
    );
    let p = match r {
        PhaseResult::NoData => {
            return (
                AxisReport::not_applicable(
                    Axis::BeatDrift,
                    "One deck wasn't playing through the blend",
                ),
                None,
            );
        }
        PhaseResult::Unmatched { bpm_out, bpm_in } => {
            let pct = 100.0 * (bpm_in / bpm_out - 1.0);
            return (
                AxisReport {
                    axis: Axis::BeatDrift,
                    score: Some(0.0),
                    fault: true,
                    headline: format!("Tempos not matched: {bpm_out:.1} vs {bpm_in:.1} BPM"),
                    findings: vec![Finding {
                        at_s: t0,
                        text: format!(
                            "Incoming ran at {bpm_in:.2} BPM against {bpm_out:.2} ({pct:+.1}%) — the beats never lined up"
                        ),
                    }],
                    tips: vec![format!(
                        "Set {}'s pitch fader to match {bpm_out:.1} BPM (or press Sync) \
                         before you open its channel.",
                        c.deck_name(true)
                    )],
                    metrics: json!({"bpm_out": bpm_out, "bpm_in": bpm_in, "matched": false}),
                },
                Some(t0),
            );
        }
        PhaseResult::Tracked(p) => p,
    };
    // Audio check of each deck's stored grid in its solo context.
    let fit_o = solo_fit(c, false, go);
    let fit_i = solo_fit(c, true, gi);
    let corr = fit_i.unwrap_or(0.0) - fit_o.unwrap_or(0.0);
    let pts: Vec<(f64, f64)> = p.points.iter().map(|(t, ms)| (*t, ms + corr)).collect();
    let abs: Vec<f64> = pts.iter().map(|(_, ms)| ms.abs()).collect();
    let p90 = percentile(&abs, 0.9);
    let (worst_t, worst) = pts
        .iter()
        .copied()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .unwrap();
    let window = |a: f64, b: f64| -> Vec<f64> {
        pts.iter()
            .filter(|(t, _)| *t >= a && *t <= b)
            .map(|(_, m)| *m)
            .collect()
    };
    let start_off = percentile(&window(t0, t0 + 2.0), 0.5);
    let end_off = percentile(&window(t1 - 2.0, t1), 0.5);
    let accumulated = end_off - start_off;
    let tempo_pct = 100.0 * (p.bpm_in / (p.bpm_out * p.multiple) - 1.0);
    let bars = (t1 - t0) * p.bpm_out / 60.0 / 4.0;
    let score = clamp_score(100.0 * (60.0 - p90) / 50.0);
    let fault = p90 > DRIFT_FAULT_MS;
    let nudges = c
        .events_in(t0, t1)
        .filter(|e| {
            e.human && e.deck == Some(seg.to_deck) && matches!(e.kind.as_str(), "jog" | "pitch")
        })
        .count();
    let mut findings = Vec::new();
    let mut tips = Vec::new();
    if fault {
        findings.push(Finding {
            at_s: worst_t,
            text: format!(
                "Kicks {:.0} ms apart ({} {}) — audible as a flam",
                worst.abs(),
                c.deck_name(true),
                if worst > 0.0 { "late" } else { "early" }
            ),
        });
        if accumulated.abs() >= 15.0 {
            tips.push(format!(
                "Tempo: {} ran at {:.2} BPM against {:.2} ({tempo_pct:+.2}%), so the beats \
                 slid {:.0} ms apart over {bars:.0} bars. Match the pitch fader before you \
                 open the channel, or engage Sync.",
                c.deck_name(true),
                p.bpm_in,
                p.bpm_out * p.multiple,
                accumulated.abs()
            ));
        }
        if start_off.abs() >= 15.0 {
            tips.push(format!(
                "Phase: the kicks were already {:.0} ms apart when {} came in — nudge the \
                 jog in the headphones until they merge before the fader goes up.",
                start_off.abs(),
                c.deck_name(true)
            ));
        }
        tips.push(format!(
            "Worst point at {} ({:.0} ms) — play it back with “Jump to drift”.",
            clock(worst_t),
            worst.abs()
        ));
    }
    if nudges > 0 && fault {
        findings.push(Finding {
            at_s: t0,
            text: format!(
                "You nudged {} {nudges} times during the blend",
                c.deck_name(true)
            ),
        });
    }
    let mut hedge = Vec::new();
    for (fit, name) in [(fit_o, c.deck_name(false)), (fit_i, c.deck_name(true))] {
        match fit {
            Some(ms) if ms.abs() > 25.0 => hedge.push(format!(
                "{}'s {} beat grid sits {ms:+.0} ms off its audio; figures are corrected for it, but re-check that grid.",
                capital(&name),
                if c.imported() { "detected" } else { "stored" }
            )),
            None => hedge.push(format!(
                "Couldn't confirm {name}'s beat grid against its audio; drift figures rely on the {} grid.",
                if c.imported() { "detected" } else { "stored" }
            )),
            _ => {}
        }
    }
    if fault {
        tips.truncate(3);
    }
    let metrics = json!({
        "p90_ms": p90, "max_ms": worst.abs(), "worst_at_s": worst_t,
        "start_offset_ms": start_off, "end_offset_ms": end_off, "accumulated_ms": accumulated,
        "bpm_out": p.bpm_out, "bpm_in": p.bpm_in, "multiple": p.multiple, "tempo_pct": tempo_pct,
        "grid_fit_out_ms": fit_o, "grid_fit_in_ms": fit_i, "grid_correction_ms": corr,
        "jog_nudges": nudges, "notes": hedge,
        "series": pts.iter().step_by(10).map(|(t, m)| json!([t, (m * 10.0).round() / 10.0])).collect::<Vec<_>>(),
    });
    let headline = format!(
        "{:.0} ms typical, {:.0} ms worst over {bars:.0} bars{}",
        p90,
        worst.abs(),
        if hedge.is_empty() {
            ""
        } else {
            " (grid unconfirmed)"
        }
    );
    (
        AxisReport {
            axis: Axis::BeatDrift,
            score: Some(score),
            fault,
            headline,
            findings,
            tips,
            metrics,
        },
        Some(worst_t),
    )
}

// ------------------------------------------------------------------ phrase alignment

/// A track's bar grid: origin (beat 1 of bar 1) and beats per bar.
struct Bars {
    grid: TrackGrid,
    bpb: f64,
    known_meter: bool,
}

impl Bars {
    fn of(t: &TrackRef, grid: TrackGrid) -> Bars {
        let origin = t.phrase_origin_s.unwrap_or(t.beat_offset_s);
        // Snap the origin onto the grid (as phrase.rs does).
        let k = grid.beat_at(origin).round();
        Bars {
            grid: TrackGrid {
                offset_s: grid.time_of_beat(k),
                ..grid
            },
            bpb: t.beats_per_bar.max(1) as f64,
            known_meter: t.phrase_origin_s.is_some(),
        }
    }
    fn beat(&self, pos_s: f64) -> f64 {
        self.grid.beat_at(pos_s)
    }
    /// Beats from the nearest bar line.
    fn off_bar(&self, pos_s: f64) -> f64 {
        off_multiple(self.beat(pos_s), self.bpb)
    }
    fn phrase_beats(&self) -> f64 {
        PHRASE_BARS as f64 * self.bpb
    }
    /// Beats from the nearest phrase boundary.
    fn off_phrase(&self, pos_s: f64) -> f64 {
        off_multiple(self.beat(pos_s), self.phrase_beats())
    }
    /// 1-based bar within its phrase.
    fn bar_in_phrase(&self, pos_s: f64) -> u32 {
        ((self.beat(pos_s) + 0.5).div_euclid(self.bpb) as i64).rem_euclid(PHRASE_BARS as i64) as u32
            + 1
    }
}

/// Distance of `x` from the nearest multiple of `m`.
fn off_multiple(x: f64, m: f64) -> f64 {
    let r = x.rem_euclid(m);
    r.min(m - r)
}

/// Phrase alignment, by bar counting only (no section naming):
///
/// * **blend** — where the incoming track's bars and phrases fall against the outgoing
///   track's while both play: `beat_in − beat_out` at the moment the incoming deck became
///   audible, off a bar line (e.g. "in on the 2") or off a phrase boundary (incoming
///   phrase starting on bar 3 of the outgoing one). This doesn't depend on how slowly the
///   fader came up. Plus: was the overlap a whole number of phrases?
/// * **cut** — did the incoming track start on its own bar line?
/// * **both** — did the outgoing track go out on (within a bar of) a phrase boundary?
pub fn phrase_alignment(c: &Ctx) -> AxisReport {
    let seg = c.seg;
    let (Some(to), Some(ti)) = (c.out_track(), c.in_track()) else {
        return AxisReport::not_applicable(Axis::PhraseAlignment, "Unknown track on one deck");
    };
    let (Some(go), Some(gi)) = (c.grid(Some(to)), c.grid(Some(ti))) else {
        return AxisReport::not_applicable(
            Axis::PhraseAlignment,
            "No beat grid for one of the tracks",
        );
    };
    let tl = &c.session.timeline;
    let (bo, bi) = (Bars::of(to, go), Bars::of(ti, gi));
    let (fade_in, fade_out) = if seg.blend {
        fade_span(c)
    } else {
        (seg.in_audible_s, seg.out_silent_s)
    };
    let (Some(fe), Some(fx)) = (frame_at(tl, seg.in_audible_s), frame_at(tl, fade_out)) else {
        return AxisReport::not_applicable(Axis::PhraseAlignment, "No timeline");
    };
    let in_pos = fe.decks[c.in_deck()].position_s;
    let out_at_entry = fe.decks[c.out_deck()].position_s;
    let out_at_exit = fx.decks[c.out_deck()].position_s;
    let bpb = bo.bpb;
    let phrase = bo.phrase_beats();
    let exit_off_phrase = bo.off_phrase(out_at_exit);
    let exit_bar = bo.bar_in_phrase(out_at_exit);
    let eff_bpm = go.bpm * fe.decks[c.out_deck()].tempo_ratio as f64;
    let overlap_bars = if seg.blend {
        (fade_out - fade_in) * eff_bpm / 60.0 / bpb
    } else {
        0.0
    };
    let mut score = 100.0;
    let mut findings = Vec::new();
    let mut tips = Vec::new();
    let mut fault = false;
    let mut metrics = json!({
        "phrase_bars": PHRASE_BARS,
        "outgoing_bar_at_exit": exit_bar,
        "outgoing_off_phrase_beats_at_exit": exit_off_phrase,
        "overlap_bars": overlap_bars,
        "incoming_bar_in_own_phrase": bi.bar_in_phrase(in_pos),
    });
    if seg.blend {
        // Incoming beat 0 of a bar/phrase vs outgoing: their offset in outgoing beats.
        let rel = bo.beat(out_at_entry) - bi.beat(in_pos);
        let bar_off = off_multiple(rel, bpb);
        let phrase_off_bars = off_multiple(rel, phrase) / bpb;
        // On which outgoing bar (1-based, in its phrase) the incoming phrase started.
        let on_bar = ((rel / bpb).round() as i64).rem_euclid(PHRASE_BARS as i64) as u32 + 1;
        metrics["bar_offset_beats"] = json!(bar_off);
        metrics["phrase_offset_bars"] = json!(phrase_off_bars);
        metrics["incoming_phrase_on_outgoing_bar"] = json!(on_bar);
        if bar_off > 0.5 {
            score -= 35.0;
            fault = true;
            findings.push(Finding {
                at_s: seg.in_audible_s,
                text: format!(
                    "The two tracks' bars were {bar_off:.0} beat{} apart — the incoming downbeat landed mid-bar",
                    if (bar_off - 1.0).abs() < 0.5 { "" } else { "s" }
                ),
            });
            tips.push(format!(
                "Cue {} on its downbeat (beat 1 of a bar) and start it on the outgoing \
                 track's beat 1, not on any beat.",
                c.deck_name(true)
            ));
        } else if phrase_off_bars > 0.5 {
            score -= 35.0;
            fault = true;
            findings.push(Finding {
                at_s: seg.in_audible_s,
                text: format!(
                    "The incoming phrase started on bar {on_bar} of the outgoing track's {PHRASE_BARS}-bar phrase"
                ),
            });
            let later = PHRASE_BARS + 1 - on_bar;
            tips.push(format!(
                "Start the incoming track {later} bar{} later (or {} earlier), on the \
                 outgoing track's phrase change, so both phrases turn over together.",
                if later == 1 { "" } else { "s" },
                on_bar - 1
            ));
        }
        let overlap_off = off_multiple(overlap_bars, PHRASE_BARS as f64);
        if overlap_bars >= 4.0 && overlap_off > 1.0 {
            score -= 10.0;
            findings.push(Finding {
                at_s: fade_in,
                text: format!(
                    "The fade lasted {overlap_bars:.1} bars (not a multiple of {PHRASE_BARS})"
                ),
            });
        }
    } else {
        let off = bi.off_bar(in_pos);
        metrics["incoming_off_bar_beats"] = json!(off);
        if off > 0.5 {
            score -= 35.0;
            fault = true;
            findings.push(Finding {
                at_s: seg.in_audible_s,
                text: format!("The incoming track started {off:.1} beats off its bar line"),
            });
            tips.push(format!(
                "Cue {} on a downbeat (bar 1 of its intro) so the cut lands on the bar.",
                c.deck_name(true)
            ));
        }
    }
    if exit_off_phrase > bpb {
        score -= 25.0;
        fault = true;
        findings.push(Finding {
            at_s: fade_out,
            text: format!(
                "The outgoing track went out on bar {exit_bar} of {PHRASE_BARS}, mid-phrase"
            ),
        });
        tips.push(
            "Finish taking the outgoing track out on a phrase change, not mid-phrase — count \
             the bars of the blend."
                .into(),
        );
    }
    tips.truncate(3);
    let assumed = !(bo.known_meter && bi.known_meter);
    metrics["bar_one_assumed"] = json!(assumed);
    let headline = if seg.blend {
        format!(
            "Phrases {}, {overlap_bars:.0}-bar overlap, out on bar {exit_bar}/{PHRASE_BARS}{}",
            if fault { "misaligned" } else { "aligned" },
            if assumed {
                " (bar 1 assumed at the grid)"
            } else {
                ""
            }
        )
    } else {
        format!(
            "Cut: out on bar {exit_bar}/{PHRASE_BARS}{}",
            if assumed {
                " (bar 1 assumed at the grid)"
            } else {
                ""
            }
        )
    };
    AxisReport {
        axis: Axis::PhraseAlignment,
        score: Some(clamp_score(score)),
        fault,
        headline,
        findings,
        tips,
        metrics,
    }
}

// ------------------------------------------------------------------ key (passive)

/// "Likely key clash" warning from Camelot distance of the keys as heard (pitched by
/// each deck's tempo, no key lock). Not scored. The bool is `key_check`: the coach
/// actually compared the two keys (both detected, both decks framed at the crossover);
/// a missing key or frame means the check never ran, so "no warning" proves nothing.
pub fn key_check(c: &Ctx) -> (Option<String>, bool) {
    let (Some(to), Some(ti)) = (c.out_track(), c.in_track()) else {
        return (None, false);
    };
    let (Some(ko), Some(ki)) = (to.key, ti.key) else {
        return (None, false);
    };
    let Some(f) = frame_at(&c.session.timeline, c.seg.crossover_s) else {
        return (None, false);
    };
    let ho = pitched_key(ko, f.decks[c.out_deck()].tempo_ratio);
    let hi = pitched_key(ki, f.decks[c.in_deck()].tempo_ratio);
    if ho.is_compatible(hi) {
        return (None, true);
    }
    let d = (hi.number() as i32 - ho.number() as i32).rem_euclid(12);
    let steps = d.min(12 - d);
    let w = format!(
        "Likely key clash: {} → {} as played ({steps} step{} apart on the Camelot wheel). \
         Key detection can mistake relative major/minor, so trust your ears.",
        ho.camelot(),
        hi.camelot(),
        if steps == 1 { "" } else { "s" }
    );
    (Some(w), true)
}

/// The "likely key clash" warning text alone (`key_check().0`).
pub fn key_warning(c: &Ctx) -> Option<String> {
    key_check(c).0
}
