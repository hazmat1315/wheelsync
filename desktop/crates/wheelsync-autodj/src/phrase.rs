//! Beat-grid maths for the scheduler: where the bars and phrases of a track are, where a
//! transition may start, and where to cue the incoming track.
//!
//! Grids are the stored constant-tempo grids (`bpm`, `beat_offset_s`). The grid has no
//! downbeat information, so bar 1 is assumed to start on the stored grid line and phrases
//! are counted from there: phrase boundaries are beats `0, P, 2P, …` with `P = 4 × phrase
//! bars`. On a track whose first grid line is not a downbeat, "phrase boundaries" land a
//! fixed number of beats off the real ones (see the README's limits section).

use crate::script::BEATS_PER_BAR;
use wheelsync_audio::analysis::Waveform;
use wheelsync_core::{Bpm, DeckState};

/// A constant-tempo beat grid in track time (seconds of the file, independent of tempo).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub bpm: f64,
    pub offset_s: f64,
}

/// Used to time transitions on tracks without a beat grid (never to beatmatch them).
pub const NOMINAL_BPM: f64 = 120.0;

impl Grid {
    pub fn new(bpm: f32, offset_s: f64) -> Option<Grid> {
        Bpm(bpm).is_plausible().then_some(Grid {
            bpm: bpm as f64,
            offset_s,
        })
    }

    /// The deck's grid, if its track has a BPM.
    pub fn of_deck(d: &DeckState) -> Option<Grid> {
        d.original_bpm.and_then(|b| Grid::new(b, d.beat_offset_s))
    }

    /// The deck's grid or a nominal 120 BPM one from the start of the file.
    pub fn of_deck_or_nominal(d: &DeckState) -> Grid {
        Grid::of_deck(d).unwrap_or(Grid {
            bpm: NOMINAL_BPM,
            offset_s: 0.0,
        })
    }

    pub fn beat_s(&self) -> f64 {
        60.0 / self.bpm
    }

    /// Beats since the first grid line (fractional; negative before it).
    pub fn beat_at(&self, pos_s: f64) -> f64 {
        (pos_s - self.offset_s) / self.beat_s()
    }

    pub fn time_of_beat(&self, beat: f64) -> f64 {
        self.offset_s + beat * self.beat_s()
    }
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
}

/// Time needed between arming and the first scripted event, in beats.
pub const ARM_MARGIN_BEATS: f64 = 1.0;

/// Where the boundary falls and whether it is a phrase boundary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Boundary {
    pub beat: f64,
    /// False only for the bar-boundary fallback (track ends within a phrase from here).
    pub on_phrase: bool,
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
    let phrase = phrase_bars.max(1) as f64 * BEATS_PER_BAR;
    let earliest = w.now_beat + ARM_MARGIN_BEATS + w.pre_beats;
    let latest_fit = ((w.end_beat - w.post_beats) / phrase).floor() * phrase;
    if latest_fit >= earliest && latest_fit >= 0.0 {
        return Some(Boundary {
            beat: latest_fit,
            on_phrase: true,
        });
    }
    let next_phrase = (earliest.max(0.0) / phrase).ceil() * phrase;
    if next_phrase < w.end_beat {
        return Some(Boundary {
            beat: next_phrase,
            on_phrase: true,
        });
    }
    let next_bar = (earliest.max(0.0) / BEATS_PER_BAR).ceil() * BEATS_PER_BAR;
    (next_bar < w.end_beat).then_some(Boundary {
        beat: next_bar,
        on_phrase: false,
    })
}

/// Is `beat` on a phrase boundary?
pub fn is_phrase_boundary(beat: f64, phrase_bars: u32) -> bool {
    let phrase = phrase_bars.max(1) as f64 * BEATS_PER_BAR;
    let r = beat.rem_euclid(phrase);
    r < 1e-6 || phrase - r < 1e-6
}

/// Where to cue the incoming track: the first bar line at (or just before) the point where
/// its audio starts, so it enters on a downbeat (as far as the grid knows) and without a
/// stretch of leading silence. Without a grid, where the audio starts.
pub fn cue_point(grid: Option<Grid>, audible_start_s: f64) -> f64 {
    let start = audible_start_s.max(0.0);
    let Some(g) = grid else { return start };
    let bar = BEATS_PER_BAR;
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
                on_phrase: true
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
                on_phrase: false
            }
        );
        // With 8-bar phrases one still fits: 576 + 8 ≤ 600 and 576 - 16 ≥ 501.
        let b = plan_boundary(window(500.0, 600.0, 16.0, 8.0), 8).unwrap();
        assert_eq!(
            b,
            Boundary {
                beat: 576.0,
                on_phrase: true
            }
        );
        // Too late for the fitting one (560 - 16 < 551): the next phrase, 576, before the end.
        let b = plan_boundary(window(550.0, 600.0, 16.0, 40.0), 8).unwrap();
        assert_eq!(
            b,
            Boundary {
                beat: 576.0,
                on_phrase: true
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
