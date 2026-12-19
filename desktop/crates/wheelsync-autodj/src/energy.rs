//! Energy, two ways:
//!
//! * **Per track** (for picking): the energy profile computed during analysis
//!   (`wheelsync_audio::features`: loudness, brightness and onset density per section,
//!   75th percentile over the track), stored in the library. The planner ranks it as a
//!   percentile over the candidate pool, so the scale is "this library", not absolute.
//! * **Per bar** (for timing): [`bar_energies`] reads the deck's detail waveform along the
//!   bar grid. The scheduler uses it to estimate where the incoming track's intro ends
//!   ([`intro_bars`]) and to avoid starting a mix while the outgoing track's energy is
//!   rising ([`crate::phrase::plan_boundary_guarded`]).
//!
//! Limits: band RMS from the waveform is loudness, not perceived intensity — a filtered
//! build-up that gets *quieter* before the drop reads as falling.

use crate::phrase::Grid;
use wheelsync_audio::analysis::Waveform;

/// Percentile rank (0..1) of each value within `values` (ties share the lower rank).
pub fn percentiles(values: &[f32]) -> Vec<f32> {
    if values.len() <= 1 {
        return vec![0.5; values.len()];
    }
    let mut sorted: Vec<f32> = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let n = (values.len() - 1) as f32;
    values
        .iter()
        .map(|v| sorted.partition_point(|x| x < v) as f32 / n)
        .collect()
}

/// RMS level (band RMS combined, 0..~1.7) of each bar of `grid`, from its origin to the end
/// of the waveform. Bar `k` covers beats `[k·bpb, (k+1)·bpb)` of the grid.
pub fn bar_energies(w: &Waveform, sample_rate: u32, grid: Grid) -> Vec<f32> {
    if w.bins.is_empty() || sample_rate == 0 || w.samples_per_bin == 0 {
        return vec![];
    }
    let bin_s = w.samples_per_bin as f64 / sample_rate as f64;
    let end_s = w.bins.len() as f64 * bin_s;
    let bar = grid.bar_beats();
    let mut out = vec![];
    let mut k = 0.0;
    loop {
        let (a, b) = (
            grid.time_of_beat(k * bar),
            grid.time_of_beat((k + 1.0) * bar),
        );
        if a >= end_s {
            break;
        }
        let (i, j) = (
            (a.max(0.0) / bin_s) as usize,
            ((b.max(0.0) / bin_s) as usize).min(w.bins.len()),
        );
        let e = if j > i {
            let sum: f64 = w.bins[i..j]
                .iter()
                .map(|x| {
                    let f = |v: u8| (v as f64 / 255.0).powi(2);
                    f(x.low) + f(x.mid) + f(x.high)
                })
                .sum();
            (sum / (j - i) as f64).sqrt() as f32
        } else {
            0.0
        };
        out.push(e);
        k += 1.0;
    }
    out
}

/// A bar counts as "in the body" once it reaches this share of the track's typical
/// (75th percentile) bar level.
const BODY_SHARE: f32 = 0.8;

/// Bars from the start of `bars` (the cue) until the first energy lift: the first bar at
/// [`BODY_SHARE`] of the track's 75th-percentile level. `None` if the track never gets
/// there (or is empty/silent).
pub fn intro_bars(bars: &[f32]) -> Option<u32> {
    let mut sorted: Vec<f32> = bars.iter().copied().filter(|e| e.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(f32::total_cmp);
    let body = sorted[((sorted.len() - 1) as f32 * 0.75).round() as usize];
    if body <= 1e-6 {
        return None;
    }
    bars.iter()
        .position(|e| *e >= BODY_SHARE * body)
        .map(|i| i as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wheelsync_core::WaveBin;

    #[test]
    fn percentile_ranks() {
        assert_eq!(percentiles(&[0.9, 0.1, 0.5]), vec![1.0, 0.0, 0.5]);
        assert_eq!(percentiles(&[0.3]), vec![0.5]);
        assert_eq!(percentiles(&[0.2, 0.2, 0.8]), vec![0.0, 0.0, 1.0]);
    }

    /// 1000 bins/s waveform with one level per second.
    fn wave(levels: &[u8]) -> Waveform {
        Waveform {
            samples_per_bin: 10,
            bins: levels
                .iter()
                .flat_map(|l| {
                    std::iter::repeat_n(
                        WaveBin {
                            peak: *l,
                            low: *l,
                            mid: *l / 2,
                            high: 0,
                        },
                        1000,
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn bars_follow_the_grid_and_intro_ends_at_the_first_lift() {
        // 60 BPM, 2/4-ish: use 4-beat bars of 4 s; levels per second.
        let mut levels = vec![40u8; 16]; // 4 quiet bars of intro
        levels.extend([200u8; 32]); // 8 loud bars
        levels.extend([60u8; 8]); // 2 bars of outro
        let w = wave(&levels);
        let g = Grid::new(60.0, 0.0).unwrap();
        let bars = bar_energies(&w, 10_000, g);
        assert_eq!(bars.len(), 14);
        assert!(bars[0] < bars[4] && bars[12] < bars[11]);
        assert_eq!(intro_bars(&bars), Some(4));
        assert_eq!(intro_bars(&bars[4..]), Some(0), "starts at full energy");
        assert_eq!(intro_bars(&[]), None);
        assert_eq!(intro_bars(&[0.0; 8]), None);
        // A grid origin 2 s in shifts the bars.
        let shifted = Grid { offset_s: 2.0, ..g };
        let b2 = bar_energies(&w, 10_000, shifted);
        assert!(b2[3] > b2[0] && b2[3] < bars[4], "half-intro bar: {b2:?}");
        assert!(bar_energies(&wave(&[]), 10_000, g).is_empty());
    }
}
