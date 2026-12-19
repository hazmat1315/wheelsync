//! Beat-grid maths for the scheduler: where the bars and phrases of a track are, where a
//! transition may start, and where to cue the incoming track.
//!
//! Grids are the stored constant-tempo grids (`bpm`, `beat_offset_s`) plus, when the track
//! has been analysed for it, its **meter** (`wheelsync_audio::features`): beats per bar and
//! which grid line is beat 1. [`Grid::musical`] moves the grid origin to the **phrase
//! origin** — the first real downbeat at or after where the music starts — so bars and
//! phrases (`0, P, 2P, …` beats with `P = bars × beats per bar`) count from real bar 1.
//! Without meter information bar 1 is the stored grid line and bars are 4 beats (the old
//! behaviour; see the README's limits section).

use crate::script::BEATS_PER_BAR;
use std::sync::Arc;
use wheelsync_audio::TrackMeta;
use wheelsync_audio::analysis::Waveform;
use wheelsync_core::{Bpm, DeckState, Meter, TrackFeatures};

/// A constant-tempo beat grid in track time (seconds of the file, independent of tempo).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub bpm: f64,
    /// A grid line; with [`Grid::musical`], beat 1 of the first bar of the music.
    pub offset_s: f64,
    pub beats_per_bar: u32,
}

/// Used to time transitions on tracks without a beat grid (never to beatmatch them).
pub const NOMINAL_BPM: f64 = 120.0;

impl Grid {
    pub fn new(bpm: f32, offset_s: f64) -> Option<Grid> {
        Bpm(bpm).is_plausible().then_some(Grid {
            bpm: bpm as f64,
            offset_s,
            beats_per_bar: BEATS_PER_BAR as u32,
        })
    }

    /// A nominal 120 BPM 4/4 grid from `offset_s`.
    pub fn nominal(offset_s: f64) -> Grid {
        Grid {
            bpm: NOMINAL_BPM,
            offset_s,
            beats_per_bar: BEATS_PER_BAR as u32,
        }
    }

    /// The deck's grid, if its track has a BPM.
    pub fn of_deck(d: &DeckState) -> Option<Grid> {
        d.original_bpm.and_then(|b| Grid::new(b, d.beat_offset_s))
    }

    /// The deck's grid or a nominal 120 BPM one from the start of the file.
    pub fn of_deck_or_nominal(d: &DeckState) -> Grid {
        Grid::of_deck(d).unwrap_or(Grid::nominal(0.0))
    }

    /// The deck's grid moved to the track's phrase origin with its meter, when `info`
    /// knows them; else [`Grid::of_deck`].
    pub fn musical(d: &DeckState, info: Option<&DeckInfo>) -> Option<Grid> {
        let g = Grid::of_deck(d)?;
        let Some((origin_s, bpb)) = info
            .filter(|i| Some(i.track_id) == d.track_id)
            .and_then(|i| Some((i.phrase_origin_s?, i.beats_per_bar)))
        else {
            return Some(g);
        };
        // Snap to the deck's grid (a nudged offset must not move bars off its beats).
        Some(Grid {
            offset_s: g.time_of_beat(g.beat_at(origin_s).round()),
            beats_per_bar: bpb.max(1),
            ..g
        })
    }

    pub fn beat_s(&self) -> f64 {
        60.0 / self.bpm
    }

    pub fn bar_beats(&self) -> f64 {
        self.beats_per_bar.max(1) as f64
    }

    /// Beats since the first grid line (fractional; negative before it).
    pub fn beat_at(&self, pos_s: f64) -> f64 {
        (pos_s - self.offset_s) / self.beat_s()
    }

    pub fn time_of_beat(&self, beat: f64) -> f64 {
        self.offset_s + beat * self.beat_s()
    }
}

/// Facts about a loaded track the engine snapshot doesn't carry.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckInfo {
    pub track_id: u64,
    pub audible_start_s: f64,
    pub audible_end_s: f64,
    /// Beat 1 of the first bar of the music (first downbeat at or after the stored start
    /// offset), when the track's meter is known.
    pub phrase_origin_s: Option<f64>,
    pub beats_per_bar: u32,
    /// Level of each bar from the phrase origin (see [`crate::energy::bar_energies`]).
    pub bar_energy: Arc<[f32]>,
}

impl DeckInfo {
    /// From the deck's track metadata and its stored features (ignored if they were
    /// computed on another grid).
    pub fn from_meta(meta: &TrackMeta, features: Option<&TrackFeatures>) -> DeckInfo {
        let (start, end) = audible_bounds(&meta.detail, meta.sample_rate, meta.duration_s);
        let grid = meta.bpm.and_then(|b| Grid::new(b, meta.beat_offset_s));
        let meter = features
            .filter(|f| f.matches_grid(meta.bpm, meta.beat_offset_s))
            .and_then(|f| f.meter);
        let origin = match (grid, meter) {
            (Some(g), Some(m)) => Some(phrase_origin(g, m, meta.start_offset_s)),
            _ => None,
        };
        let bpb = meter.map_or(BEATS_PER_BAR as u32, |m| m.beats_per_bar as u32);
        let bar_energy = grid
            .map(|g| {
                let g = Grid {
                    offset_s: origin.unwrap_or(g.offset_s),
                    beats_per_bar: bpb,
                    ..g
                };
                crate::energy::bar_energies(&meta.detail, meta.sample_rate, g)
            })
            .unwrap_or_default();
        DeckInfo {
            track_id: meta.track_id,
            audible_start_s: start,
            audible_end_s: end,
            phrase_origin_s: origin,
            beats_per_bar: bpb,
            bar_energy: bar_energy.into(),
        }
    }
}

/// The first downbeat of `meter` at or after `start_s` (less half a beat of pre-attack),
/// never before the file start.
pub fn phrase_origin(g: Grid, meter: Meter, start_s: f64) -> f64 {
    let bar_s = meter.beats_per_bar.max(1) as f64 * g.beat_s();
    let from = if start_s.is_finite() {
        start_s - 0.5 * g.beat_s()
    } else {
        0.0
    };
    let mut k = ((from - meter.downbeat_offset_s) / bar_s).ceil();
    while meter.downbeat_offset_s + k * bar_s < -1e-9 {
        k += 1.0;
    }
    meter.downbeat_offset_s + k * bar_s
}

/// When the transition's events must be sent, in beats of the outgoing track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Where the outgoing track is now.
    pub now_beat: f64,
    /// Where its audible end is.
    pub end_beat: f64,
    /// Beats of script before the boundary (pre-roll) and after it.
    pub pre_beats: f64,
    pub post_beats: f64,
    /// Bar length of the outgoing track, beats.
    pub beats_per_bar: f64,
}

/// Time needed between arming and the first scripted event, in beats.
pub const ARM_MARGIN_BEATS: f64 = 1.0;

/// Where the boundary falls and whether it is a phrase boundary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Boundary {
    pub beat: f64,
    /// False only for the bar-boundary fallback (track ends within a phrase from here).
    pub on_phrase: bool,
    /// Moved off the first choice by the double-drop guard.
    pub guarded: bool,
}

/// Choose the boundary (beat of the outgoing track) where the incoming track starts:
///
/// 1. the **latest** phrase boundary that still lets the whole script finish before the
///    outgoing track's audible end, if its pre-roll hasn't already begun;
/// 2. otherwise the next phrase boundary that is still before the audible end (the blend
///    then runs past it — into the outro or silence);
/// 3. otherwise (less than a phrase of track left) the next *bar* boundary;
/// 4. `None` if the track ends before even that.
pub fn plan_boundary(w: Window, phrase_bars: u32) -> Option<Boundary> {
    let bar = w.beats_per_bar.max(1.0);
    let phrase = phrase_bars.max(1) as f64 * bar;
    let earliest = w.now_beat + ARM_MARGIN_BEATS + w.pre_beats;
    let latest_fit = ((w.end_beat - w.post_beats) / phrase).floor() * phrase;
    let b = |beat, on_phrase| Boundary {
        beat,
        on_phrase,
        guarded: false,
    };
    if latest_fit >= earliest && latest_fit >= 0.0 {
        return Some(b(latest_fit, true));
    }
    let next_phrase = (earliest.max(0.0) / phrase).ceil() * phrase;
    if next_phrase < w.end_beat {
        return Some(b(next_phrase, true));
    }
    let next_bar = (earliest.max(0.0) / bar).ceil() * bar;
    (next_bar < w.end_beat).then_some(b(next_bar, false))
}

/// The outgoing level must not rise above this multiple of its level just before the
/// boundary while the blend runs.
pub const RISE_RATIO: f32 = 1.25;

/// Does the outgoing track's energy rise during a blend from `beat` lasting `post_beats`?
/// (A drop or a build landing under the mix: the "double drop" the guard avoids.)
/// `bars`: per-bar level from the grid origin. Unknown bars don't count as rising.
pub fn energy_rises(bars: &[f32], beat: f64, post_beats: f64, beats_per_bar: f64) -> bool {
    let bar = beats_per_bar.max(1.0);
    let i = (beat / bar).round();
    if i < 1.0 {
        return false;
    }
    let i = i as usize;
    let before: Vec<f32> = bars[i.saturating_sub(2).min(bars.len())..i.min(bars.len())].to_vec();
    if before.is_empty() {
        return false;
    }
    let base = before.iter().sum::<f32>() / before.len() as f32;
    let n = ((post_beats / bar).ceil() as usize).max(1);
    bars.iter()
        .skip(i)
        .take(n)
        .any(|e| *e > base * RISE_RATIO + 1e-3)
}

/// [`plan_boundary`] with the **double-drop guard**: if the outgoing track's energy rises
/// during the blend that would start on the chosen phrase boundary (it is building or
/// dropping — keep listening), the boundary is **postponed** to the next phrase boundary
/// whose blend doesn't, as long as it is before the outgoing track's last bar; failing
/// that, the latest earlier one that doesn't; failing that, the first choice stands.
/// Nothing ever starts inside the outgoing track's last bar unless there is no other
/// choice. `bars`: per-bar level of the outgoing track from its grid origin (empty =
/// unknown, no guard).
pub fn plan_boundary_guarded(w: Window, phrase_bars: u32, bars: &[f32]) -> Option<Boundary> {
    let base = plan_boundary(w, phrase_bars)?;
    let bar = w.beats_per_bar.max(1.0);
    let last_bar = w.end_beat - bar;
    if !base.on_phrase {
        // Bar fallback: prefer a bar line before the last bar if one is left.
        return Some(base);
    }
    let rises = |b: f64| energy_rises(bars, b, w.post_beats, bar);
    let in_last_bar = base.beat > last_bar + 1e-9;
    if bars.is_empty() || (!rises(base.beat) && !in_last_bar) {
        return Some(base);
    }
    let phrase = phrase_bars.max(1) as f64 * bar;
    let guarded = |beat| Boundary {
        beat,
        on_phrase: true,
        guarded: true,
    };
    let mut b = base.beat + phrase;
    while b <= last_bar + 1e-9 {
        if !rises(b) {
            return Some(guarded(b));
        }
        b += phrase;
    }
    let earliest = w.now_beat + ARM_MARGIN_BEATS + w.pre_beats;
    let mut b = base.beat - phrase;
    while b >= earliest && b >= 0.0 {
        if !rises(b) {
            return Some(guarded(b));
        }
        b -= phrase;
    }
    Some(base)
}

/// Blend length in bars: `base` (the setting), shortened for bigger tempo changes (the
/// synced track is pitched by that much — no key lock — and a long overlap of two
/// stretched tracks sounds worse than a quick one), then capped by the incoming track's
/// intro (its main part shouldn't play under the outgoing one). Never below 4 bars (or
/// `base`, if that is shorter); multiples of 4 bars from 4 up.
///
/// | tempo change | share of `base` |
/// |---|---|
/// | ≤ 1.5 % | 1 |
/// | ≤ 3 % | ¾ |
/// | ≤ 5 % | ½ |
/// | more | ¼ |
pub fn adapt_blend_bars(base: u32, tempo_delta_pct: f32, intro_bars: Option<u32>) -> u32 {
    let floor = base.min(4);
    let d = if tempo_delta_pct.is_finite() {
        tempo_delta_pct.abs()
    } else {
        0.0
    };
    let share = if d <= 1.5 {
        1.0
    } else if d <= 3.0 {
        0.75
    } else if d <= 5.0 {
        0.5
    } else {
        0.25
    };
    let mut bars = (base as f32 * share).floor() as u32;
    if let Some(i) = intro_bars {
        bars = bars.min(i.max(4));
    }
    if bars >= 4 {
        bars -= bars % 4;
    }
    bars.clamp(floor, base.max(floor))
}

/// Is `beat` on a phrase boundary (4-beat bars)?
pub fn is_phrase_boundary(beat: f64, phrase_bars: u32) -> bool {
    let phrase = phrase_bars.max(1) as f64 * BEATS_PER_BAR;
    let r = beat.rem_euclid(phrase);
    r < 1e-6 || phrase - r < 1e-6
}

/// Where to cue the incoming track when its phrase origin is unknown: the first bar line
/// of `grid` at (or just before) the point where its audio starts, so it enters on a
/// downbeat (as far as the grid knows) and without a stretch of leading silence. Without
/// a grid, where the audio starts. (With a known meter the cue is the phrase origin.)
pub fn cue_point(grid: Option<Grid>, audible_start_s: f64) -> f64 {
    let start = audible_start_s.max(0.0);
    let Some(g) = grid else { return start };
    let bar = g.bar_beats();
    // Allow half a beat of pre-attack before the bar line.
    let beat = g.beat_at(start) - 0.5;
    let mut b = (beat / bar).ceil() * bar;
    while g.time_of_beat(b) < 0.0 {
        b += bar;
    }
    g.time_of_beat(b)
}

/// First and last moment a track is audible (above -24 dB of its loudest peak), from its
/// detail waveform. Falls back to the whole file if the waveform is empty (streams).
pub fn audible_bounds(w: &Waveform, sample_rate: u32, duration_s: f64) -> (f64, f64) {
    let max = w.bins.iter().map(|b| b.peak).max().unwrap_or(0);
    if max == 0 || sample_rate == 0 {
        return (0.0, duration_s);
    }
    let threshold = (max / 16).max(1);
    let bin_s = w.samples_per_bin as f64 / sample_rate as f64;
    let first = w.bins.iter().position(|b| b.peak >= threshold).unwrap_or(0);
    let last = w
        .bins
        .iter()
        .rposition(|b| b.peak >= threshold)
        .unwrap_or(w.bins.len().saturating_sub(1));
    (
        (first as f64 * bin_s).min(duration_s),
        ((last + 1) as f64 * bin_s).min(duration_s),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use wheelsync_core::WaveBin;

    fn window(now: f64, end: f64, pre: f64, post: f64) -> Window {
        Window {
            now_beat: now,
            end_beat: end,
            pre_beats: pre,
            post_beats: post,
            beats_per_bar: 4.0,
        }
    }

    #[test]
    fn picks_the_latest_phrase_that_fits_before_the_end() {
        // 120 BPM, 5:00 → 600 beats. 32-bar phrases = 128 beats, 16-bar blend = 64 beats.
        let b = plan_boundary(window(10.0, 600.0, 0.0, 64.0), 32).unwrap();
        assert_eq!(
            b,
            Boundary {
                beat: 512.0,
                on_phrase: true,
                guarded: false
            }
        );
        assert!(b.beat + 64.0 <= 600.0);
        // 8-bar phrases (32 beats): the latest multiple of 32 ≤ 536 is 512 as well; with an
        // end of 630 it is 544.
        assert_eq!(
            plan_boundary(window(10.0, 630.0, 0.0, 64.0), 8)
                .unwrap()
                .beat,
            544.0
        );
    }

    #[test]
    fn every_choice_is_on_the_phrase_grid_and_in_the_future() {
        for phrase in [8, 16, 32] {
            for now in (0..560).step_by(7) {
                for (pre, post) in [(0.0, 64.0), (16.0, 8.0), (0.0, 4.0)] {
                    let w = window(now as f64, 600.0, pre, post);
                    let Some(b) = plan_boundary(w, phrase) else {
                        continue;
                    };
                    assert!(b.beat - pre >= now as f64 + ARM_MARGIN_BEATS, "{w:?} {b:?}");
                    assert_eq!(b.on_phrase, is_phrase_boundary(b.beat, phrase));
                    if b.on_phrase {
                        assert!(b.beat < 600.0);
                    } else {
                        // Bar fallback only when no phrase boundary is left before the end.
                        let p = phrase as f64 * 4.0;
                        assert!(((now as f64 + 1.0 + pre) / p).ceil() * p >= 600.0);
                        assert_eq!(b.beat % 4.0, 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn late_arming_takes_the_next_phrase_then_a_bar() {
        // Past the latest fitting boundary (512 - 16 pre-roll): next phrase is 640 > end.
        let b = plan_boundary(window(500.0, 600.0, 16.0, 8.0), 32).unwrap();
        assert_eq!(
            b,
            Boundary {
                beat: 520.0,
                on_phrase: false,
                guarded: false
            }
        );
        // With 8-bar phrases one still fits: 576 + 8 ≤ 600 and 576 - 16 ≥ 501.
        let b = plan_boundary(window(500.0, 600.0, 16.0, 8.0), 8).unwrap();
        assert_eq!(
            b,
            Boundary {
                beat: 576.0,
                on_phrase: true,
                guarded: false
            }
        );
        // Too late for the fitting one (560 - 16 < 551): the next phrase, 576, before the end.
        let b = plan_boundary(window(550.0, 600.0, 16.0, 40.0), 8).unwrap();
        assert_eq!(
            b,
            Boundary {
                beat: 576.0,
                on_phrase: true,
                guarded: false
            }
        );
        assert_eq!(plan_boundary(window(598.0, 600.0, 0.0, 4.0), 32), None);
    }

    #[test]
    fn grid_maths_and_cue_points() {
        let g = Grid::new(128.0, 0.2).unwrap();
        assert!((g.beat_at(g.time_of_beat(37.5)) - 37.5).abs() < 1e-9);
        // Audio starts right at the grid origin → cue there.
        assert!((cue_point(Some(g), 0.2) - 0.2).abs() < 1e-9);
        // Audio starts 3.1 beats in → next bar line (beat 4).
        let cue = cue_point(Some(g), g.time_of_beat(3.1));
        assert!((g.beat_at(cue) - 4.0).abs() < 1e-9);
        // Slightly before a bar line still cues that bar line (pre-attack).
        let cue = cue_point(Some(g), g.time_of_beat(7.7));
        assert!((g.beat_at(cue) - 8.0).abs() < 1e-9);
        let cue = cue_point(Some(g), g.time_of_beat(8.3));
        assert!((g.beat_at(cue) - 8.0).abs() < 1e-9);
        // A negative grid origin never cues before the file start.
        let g = Grid::new(120.0, -1.7).unwrap();
        let cue = cue_point(Some(g), 0.0);
        assert!(cue >= 0.0 && (g.beat_at(cue) % 4.0).abs() < 1e-9);
        assert_eq!(cue_point(None, 1.25), 1.25);
        assert!(Grid::new(f32::NAN, 0.0).is_none());
    }

    #[test]
    fn three_four_phrases_count_three_beat_bars() {
        // 120 BPM 3/4: 8-bar phrases are 24 beats. End at beat 300, 12-beat blend.
        let w = Window {
            beats_per_bar: 3.0,
            ..window(10.0, 300.0, 0.0, 12.0)
        };
        let b = plan_boundary(w, 8).unwrap();
        assert_eq!(b.beat, 288.0);
        assert_eq!(b.beat % 24.0, 0.0);
        // Bar fallback uses 3-beat bars too.
        let w = Window {
            beats_per_bar: 3.0,
            ..window(290.0, 300.0, 0.0, 3.0)
        };
        let b = plan_boundary(w, 8).unwrap();
        assert_eq!((b.beat, b.on_phrase), (291.0, false));
    }

    /// Per-bar levels: `quiet` until bar `drop`, then `loud`, for `n` bars.
    fn levels(n: usize, drop: usize, quiet: f32, loud: f32) -> Vec<f32> {
        (0..n)
            .map(|i| if i < drop { quiet } else { loud })
            .collect()
    }

    #[test]
    fn double_drop_guard_postpones_past_a_rising_outgoing_track() {
        // 600 beats = 150 bars. 8-bar phrases (32 beats), 16-beat blend: first choice 576.
        let w = window(10.0, 600.0, 0.0, 16.0);
        assert_eq!(plan_boundary(w, 8).unwrap().beat, 576.0);
        // Flat outgoing energy: the guard changes nothing.
        let flat = vec![0.5; 150];
        assert_eq!(plan_boundary_guarded(w, 8, &flat), plan_boundary(w, 8),);
        // Unknown energy: nothing changes either.
        assert_eq!(plan_boundary_guarded(w, 8, &[]), plan_boundary(w, 8));
        // A drop lands at bar 145 (beat 580), inside the blend from 576: rising.
        let bars = levels(150, 145, 0.3, 0.9);
        assert!(energy_rises(&bars, 576.0, 16.0, 4.0));
        // Postponing past it would land in the last phrase without a free one before
        // the last bar: the latest earlier calm boundary is taken instead.
        let b = plan_boundary_guarded(w, 8, &bars).unwrap();
        assert!(b.guarded && b.on_phrase, "{b:?}");
        assert_eq!(b.beat, 544.0);
        assert!(!energy_rises(&bars, b.beat, 16.0, 4.0));
        // A longer track (end 700 beats): postponed to the next phrase after the drop,
        // where the level holds instead of rising.
        let w2 = window(10.0, 700.0, 0.0, 16.0);
        let bars = levels(175, 137, 0.3, 0.9); // drop at beat 548
        let first = plan_boundary(w2, 8).unwrap().beat; // 672
        assert!(!energy_rises(&bars, first, 16.0, 4.0));
        let w3 = window(10.0, 700.0, 0.0, 16.0);
        let early = plan_boundary_guarded(
            Window {
                end_beat: 580.0,
                ..w3
            },
            8,
            &bars,
        )
        .unwrap();
        // First choice 544 (blend over the drop at 548) → postponed to 576 (below the
        // last bar, 576 ≤ 576) where it no longer rises.
        assert_eq!((early.beat, early.guarded), (576.0, true), "{early:?}");
    }

    #[test]
    fn guard_never_moves_into_the_last_bar() {
        // Rising everywhere: the first choice stands (better than nothing).
        let w = window(10.0, 600.0, 0.0, 16.0);
        let rising: Vec<f32> = (0..150).map(|i| 0.1 * 1.3f32.powi(i)).collect();
        let b = plan_boundary_guarded(w, 8, &rising).unwrap();
        assert_eq!((b.beat, b.guarded), (576.0, false));
        for now in (0..590).step_by(13) {
            let w = window(now as f64, 600.0, 0.0, 16.0);
            let bars = levels(150, 100 + now % 40, 0.3, 0.9);
            if let Some(b) = plan_boundary_guarded(w, 8, &bars)
                && b.guarded
            {
                assert!(b.beat <= 596.0 && b.beat >= now as f64 + 1.0, "{now} {b:?}");
                assert!(is_phrase_boundary(b.beat, 8));
            }
        }
    }

    #[test]
    fn blend_length_adapts_to_tempo_and_intro() {
        assert_eq!(adapt_blend_bars(16, 0.5, None), 16);
        assert_eq!(adapt_blend_bars(16, -2.5, None), 12);
        assert_eq!(adapt_blend_bars(16, 4.0, None), 8);
        assert_eq!(adapt_blend_bars(16, 8.0, None), 4);
        assert_eq!(adapt_blend_bars(32, 8.0, None), 8);
        // Capped by the incoming intro; never under 4 bars.
        assert_eq!(adapt_blend_bars(16, 0.0, Some(8)), 8);
        assert_eq!(adapt_blend_bars(16, 0.0, Some(0)), 4);
        assert_eq!(adapt_blend_bars(16, 0.0, Some(10)), 8, "whole 4-bar steps");
        assert_eq!(adapt_blend_bars(16, 0.0, Some(64)), 16);
        // Short settings are kept as they are.
        assert_eq!(adapt_blend_bars(2, 9.0, Some(0)), 2);
        assert_eq!(adapt_blend_bars(4, 9.0, None), 4);
        assert_eq!(adapt_blend_bars(16, f32::NAN, None), 16);
        // Monotonic in the tempo change.
        let mut last = u32::MAX;
        for d in 0..12 {
            let b = adapt_blend_bars(32, d as f32, None);
            assert!(b <= last);
            last = b;
        }
    }

    #[test]
    fn phrase_origin_is_the_first_real_downbeat() {
        let g = Grid::new(120.0, 0.1).unwrap(); // beats at 0.1 + 0.5k
        // Bar 1 on grid line 2 (1.1 s); 4/4 bars of 2 s.
        let m = Meter {
            beats_per_bar: 4,
            downbeat_offset_s: 1.1,
            confidence: 2.0,
        };
        assert!(
            (phrase_origin(g, m, 0.1) - 1.1).abs() < 1e-9,
            "skips the pickup"
        );
        assert!((phrase_origin(g, m, 1.0) - 1.1).abs() < 1e-9, "pre-attack");
        assert!((phrase_origin(g, m, 1.5) - 3.1).abs() < 1e-9);
        assert!((phrase_origin(g, m, f64::NAN) - 1.1).abs() < 1e-9);
        let early = Meter {
            downbeat_offset_s: -0.9,
            ..m
        };
        assert!(
            (phrase_origin(g, early, 0.0) - 1.1).abs() < 1e-9,
            "never before 0"
        );
    }

    #[test]
    fn audible_bounds_skip_silence() {
        let bin = |peak| WaveBin {
            peak,
            ..Default::default()
        };
        let mut bins = vec![bin(0); 10];
        bins.extend(vec![bin(200); 80]);
        bins.extend(vec![bin(3); 10]);
        let w = Waveform {
            samples_per_bin: 100,
            bins,
        };
        let (s, e) = audible_bounds(&w, 1000, 10.0);
        assert!((s - 1.0).abs() < 1e-9 && (e - 9.0).abs() < 1e-9, "{s} {e}");
        let empty = Waveform {
            samples_per_bin: 100,
            bins: vec![],
        };
        assert_eq!(audible_bounds(&empty, 1000, 5.0), (0.0, 5.0));
    }
}
