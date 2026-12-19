//! Pure waveform maths for the deck displays: which slice of the detail waveform the
//! zoomed view shows, reducing bins to screen columns, beat-grid lines, and meter
//! ballistics. No egui types, so everything here is unit tested.

use std::ops::Range;
use wheelsync_core::WaveBin;

/// Seconds shown across the zoomed waveform.
pub const ZOOM_WINDOW_S: f64 = 8.0;

/// Bin range (fractional bin indices; may extend past either end of the track) that a
/// window of `window_s` seconds centred on `position_s` covers.
pub fn zoom_bins(
    position_s: f64,
    window_s: f64,
    samples_per_bin: u32,
    sample_rate: u32,
) -> Range<f64> {
    let bins_per_s = sample_rate.max(1) as f64 / samples_per_bin.max(1) as f64;
    let centre = position_s * bins_per_s;
    let half = window_s * 0.5 * bins_per_s;
    centre - half..centre + half
}

/// Reduce `bins[range]` to `cols` columns (max-hold on peak), writing into `out`.
/// Columns outside the track are silent. `out` is cleared and reused, so calling this every
/// frame with the same buffer does not allocate once it has grown to `cols`.
pub fn columns(bins: &[WaveBin], range: Range<f64>, cols: usize, out: &mut Vec<WaveBin>) {
    out.clear();
    if cols == 0 {
        return;
    }
    let span = (range.end - range.start).max(f64::EPSILON);
    let n = bins.len() as f64;
    for c in 0..cols {
        let a = range.start + span * c as f64 / cols as f64;
        let b = range.start + span * (c + 1) as f64 / cols as f64;
        let lo = a.floor().max(0.0);
        let hi = b.ceil().min(n);
        let mut best = WaveBin::default();
        if hi > lo {
            for bin in &bins[lo as usize..hi as usize] {
                if bin.peak >= best.peak {
                    best = *bin;
                }
            }
        }
        out.push(best);
    }
}

/// One beat-grid line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatLine {
    pub time_s: f64,
    /// First beat of a 4-beat bar (counted from the grid anchor).
    pub downbeat: bool,
}

/// Beat-grid lines between `from_s` and `to_s` for a grid of `bpm` anchored at `offset_s`.
/// Empty for a missing/implausible tempo. At most 512 lines (a guard for tiny tempos).
pub fn beat_lines(
    bpm: Option<f32>,
    offset_s: f64,
    from_s: f64,
    to_s: f64,
) -> impl Iterator<Item = BeatLine> {
    let period = bpm
        .filter(|b| b.is_finite() && *b >= 20.0 && *b <= 400.0)
        .map(|b| 60.0 / b as f64);
    let (first, period) = match period {
        Some(p) if to_s > from_s => (((from_s - offset_s) / p).ceil() as i64, p),
        _ => (0, 0.0),
    };
    let count = if period > 0.0 {
        (((to_s - offset_s) / period).floor() as i64 - first + 1).clamp(0, 512)
    } else {
        0
    };
    (first..first + count).map(move |k| BeatLine {
        time_s: offset_s + k as f64 * period,
        downbeat: k.rem_euclid(4) == 0,
    })
}

/// Platter angle in turns (0..1) for a playhead position: a 33⅓ rpm record turns once per
/// 1.8 s, matching the engine's jog scale.
pub fn platter_turns(position_s: f64) -> f32 {
    const SECONDS_PER_REV: f64 = 1.8;
    (position_s / SECONDS_PER_REV).rem_euclid(1.0) as f32
}

/// Signed shortest angle difference `b - a` in turns, in -0.5..0.5 (for jog drags).
pub fn turn_delta(a: f32, b: f32) -> f32 {
    let d = (b - a).rem_euclid(1.0);
    if d > 0.5 { d - 1.0 } else { d }
}

/// Level-meter ballistics: instant attack, smooth release and a peak-hold marker.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Ballistics {
    pub level: f32,
    pub peak: f32,
    peak_age_s: f32,
}

impl Ballistics {
    /// Release: fall to ~10% in this long.
    pub const RELEASE_S: f32 = 0.35;
    /// How long the peak marker holds before falling.
    pub const HOLD_S: f32 = 1.0;

    pub fn update(&mut self, input: f32, dt_s: f32) {
        let input = if input.is_finite() {
            input.max(0.0)
        } else {
            0.0
        };
        let dt = dt_s.clamp(0.0, 0.5);
        let fall = (-dt * 2.3 / Self::RELEASE_S).exp();
        self.level = input.max(self.level * fall);
        if input >= self.peak {
            self.peak = input;
            self.peak_age_s = 0.0;
        } else {
            self.peak_age_s += dt;
            if self.peak_age_s > Self::HOLD_S {
                self.peak = (self.peak * fall).max(self.level);
            }
        }
    }
}

/// Linear amplitude → meter position 0..1 on a dB scale (-48 dB .. 0 dB).
pub fn meter_position(linear: f32) -> f32 {
    const FLOOR_DB: f32 = -48.0;
    if linear <= 0.0 || !linear.is_finite() {
        return 0.0;
    }
    let db = 20.0 * linear.log10();
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(peak: u8) -> WaveBin {
        WaveBin {
            peak,
            low: peak,
            mid: 0,
            high: 0,
        }
    }

    #[test]
    fn zoom_window_is_centred_on_the_playhead() {
        // 441 samples per bin at 44.1 kHz = 100 bins per second.
        let r = zoom_bins(10.0, 8.0, 441, 44_100);
        assert!((r.start - 600.0).abs() < 1e-9 && (r.end - 1400.0).abs() < 1e-9);
        // Near the start the window reaches before the track.
        assert!(zoom_bins(1.0, 8.0, 441, 44_100).start < 0.0);
    }

    #[test]
    fn columns_max_hold_and_pad_outside_the_track() {
        let bins: Vec<WaveBin> = (0..10).map(|i| bin(i * 10)).collect();
        let mut out = Vec::new();
        columns(&bins, 0.0..10.0, 5, &mut out);
        assert_eq!(
            out.iter().map(|b| b.peak).collect::<Vec<_>>(),
            [10, 30, 50, 70, 90]
        );
        // Half the window before the track start → silent columns there.
        columns(&bins, -10.0..10.0, 4, &mut out);
        assert_eq!(
            out.iter().map(|b| b.peak).collect::<Vec<_>>(),
            [0, 0, 40, 90]
        );
        // More columns than bins: each column shows the bin under it.
        columns(&bins[..2], 0.0..2.0, 4, &mut out);
        assert_eq!(
            out.iter().map(|b| b.peak).collect::<Vec<_>>(),
            [0, 0, 10, 10]
        );
        // The buffer is reused: no growth past the column count.
        let cap = out.capacity();
        for _ in 0..10 {
            columns(&bins, 0.0..10.0, 4, &mut out);
        }
        assert_eq!(out.capacity(), cap);
        columns(&[], 0.0..1.0, 3, &mut out);
        assert!(out.iter().all(|b| b.peak == 0) && out.len() == 3);
    }

    #[test]
    fn beat_grid_lines() {
        // 120 BPM = 0.5 s per beat, anchored at 0.25 s.
        let v: Vec<BeatLine> = beat_lines(Some(120.0), 0.25, 0.0, 2.3).collect();
        let times: Vec<f64> = v.iter().map(|l| l.time_s).collect();
        assert_eq!(times, [0.25, 0.75, 1.25, 1.75, 2.25]);
        assert!(v[0].downbeat && !v[1].downbeat && v[4].downbeat);
        // Lines before the anchor keep the bar phase.
        let v: Vec<BeatLine> = beat_lines(Some(120.0), 2.25, 0.0, 1.0).collect();
        assert_eq!(v.iter().map(|l| l.time_s).collect::<Vec<_>>(), [0.25, 0.75]);
        assert!(v[0].downbeat);
        assert_eq!(beat_lines(None, 0.0, 0.0, 10.0).count(), 0);
        assert_eq!(beat_lines(Some(f32::NAN), 0.0, 0.0, 10.0).count(), 0);
        assert_eq!(beat_lines(Some(120.0), 0.0, 5.0, 1.0).count(), 0);
        assert_eq!(beat_lines(Some(400.0), 0.0, 0.0, 1e6).count(), 512);
    }

    #[test]
    fn platter_angles() {
        assert_eq!(platter_turns(0.0), 0.0);
        assert!((platter_turns(0.9) - 0.5).abs() < 1e-6);
        assert!((platter_turns(1.8 * 3.25) - 0.25).abs() < 1e-5);
        assert!(platter_turns(-0.45) > 0.7);
        assert!((turn_delta(0.9, 0.1) - 0.2).abs() < 1e-6);
        assert!((turn_delta(0.1, 0.9) + 0.2).abs() < 1e-6);
    }

    #[test]
    fn meter_ballistics() {
        let mut m = Ballistics::default();
        m.update(0.8, 0.033);
        assert_eq!(m.level, 0.8);
        assert_eq!(m.peak, 0.8);
        // Release is gradual, the peak holds.
        m.update(0.0, 0.1);
        assert!(m.level < 0.8 && m.level > 0.3, "{}", m.level);
        assert_eq!(m.peak, 0.8);
        for _ in 0..40 {
            m.update(0.0, 0.05);
        }
        assert!(m.level < 0.01 && m.peak < 0.8);
        m.update(f32::NAN, 0.03);
        assert!(m.level.is_finite());
    }

    #[test]
    fn meter_scale() {
        assert_eq!(meter_position(0.0), 0.0);
        assert_eq!(meter_position(1.0), 1.0);
        assert_eq!(meter_position(2.0), 1.0);
        assert!((meter_position(0.5) - (1.0 - 6.0206 / 48.0)).abs() < 1e-3);
    }
}
