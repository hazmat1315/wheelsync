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

/// Loudness envelope of one bin, linear 0..~1.4: the RMS of the low/mid/high bands
/// combined (they partition the signal, so this is ≈ √2·RMS of the whole bin).
///
/// Deliberately *not* `WaveBin::peak`: a limited ("loud") master sits at 0 dBFS sample
/// peak in nearly every 6 ms bin, so a peak-height waveform of one is a solid bar. RMS
/// still moves with kicks, breakdowns and transients on the same material.
pub fn envelope(b: &WaveBin) -> f32 {
    let (l, m, h) = (b.low as f32, b.mid as f32, b.high as f32);
    (l * l + m * m + h * h).sqrt() / 255.0
}

/// Per-waveform display scaling, measured once per track from the envelope histogram.
///
/// Height is a blend of two normalisations:
/// * **level** — `(envelope / reference)^GAMMA`, with `reference` the 99th percentile of the
///   audible bins (one clipped spike or a quiet master does not set the scale);
/// * **rank** — the bin's percentile within the track (its CDF value).
///
/// The level term keeps transient shapes and the relative loudness of sections; the rank
/// term spends the lane height on the range the track actually uses, so a brick-walled
/// master whose body only moves 2–3 dB still draws distinct kicks and gaps instead of a
/// solid bar, while quiet passages keep visible detail. Both are invariant to the overall
/// gain, so quiet and loud masters fill the lane the same way.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveLevels {
    /// Envelope value drawn at full height.
    pub reference: f32,
    /// `edges[k]`: fraction of audible bins in histogram buckets below `k` (len BUCKETS+1).
    /// Empty when unmeasured: heights then use the level term alone.
    edges: Vec<f32>,
}

impl Default for WaveLevels {
    fn default() -> Self {
        WaveLevels {
            reference: 1.0,
            edges: Vec::new(),
        }
    }
}

impl WaveLevels {
    /// Percentile of the envelope drawn at full height.
    pub const PERCENTILE: f64 = 0.99;
    /// Level term: (envelope / reference)^GAMMA. Below 1 lifts quiet detail (−20 dB draws
    /// at ~16 % rather than 10 %).
    pub const GAMMA: f32 = 0.8;
    /// Weight of the level term; the rank term gets the rest.
    pub const LEVEL_WEIGHT: f32 = 0.3;
    /// Bins quieter than this (≈ −54 dBFS) don't count.
    const SILENT: f32 = 2.0 / 255.0;
    /// Never scale up more than ~+30 dB: near-silence must not turn into a full bar.
    const MIN_REFERENCE: f32 = 8.0 / 255.0;
    const BUCKETS: usize = 1024;
    /// Histogram covers the full envelope range (√3 at three full-scale bands).
    const RANGE: f32 = 1.75;

    /// Measure `bins` (O(n), one histogram pass).
    pub fn measure(bins: &[WaveBin]) -> Self {
        let mut hist = vec![0u32; Self::BUCKETS];
        let mut n = 0u64;
        for b in bins {
            let e = envelope(b);
            if e >= Self::SILENT {
                hist[Self::bucket(e)] += 1;
                n += 1;
            }
        }
        if n == 0 {
            return WaveLevels::default();
        }
        let target = (n as f64 * Self::PERCENTILE).ceil() as u64;
        let mut edges = Vec::with_capacity(Self::BUCKETS + 1);
        let mut seen = 0u64;
        let mut p99 = None;
        edges.push(0.0);
        for (k, c) in hist.iter().enumerate() {
            seen += *c as u64;
            edges.push((seen as f64 / n as f64) as f32);
            if p99.is_none() && seen >= target {
                p99 = Some(k);
            }
        }
        let bucket = p99.unwrap_or(Self::BUCKETS - 1);
        // Upper edge of the bucket: the percentile bin itself draws at (almost) full height.
        let reference = (bucket + 1) as f32 / Self::BUCKETS as f32 * Self::RANGE;
        WaveLevels {
            reference: reference.max(Self::MIN_REFERENCE),
            edges,
        }
    }

    fn bucket(e: f32) -> usize {
        ((e / Self::RANGE * Self::BUCKETS as f32) as usize).min(Self::BUCKETS - 1)
    }

    /// Percentile 0..1 of an envelope value within the measured track, normalised so the
    /// reference percentile is 1.
    fn rank(&self, e: f32) -> f32 {
        if e < Self::SILENT {
            return 0.0;
        }
        let x = e / Self::RANGE * Self::BUCKETS as f32;
        let k = Self::bucket(e);
        let f = (x - k as f32).clamp(0.0, 1.0);
        let r = self.edges[k] + (self.edges[k + 1] - self.edges[k]) * f;
        (r / Self::PERCENTILE as f32).min(1.0)
    }

    /// Display height 0..1 (fraction of the half-height) for an envelope value.
    pub fn height(&self, envelope: f32) -> f32 {
        if envelope.is_nan() || envelope <= 0.0 {
            return 0.0;
        }
        let level = (envelope / self.reference)
            .clamp(0.0, 1.0)
            .powf(Self::GAMMA);
        if self.edges.is_empty() {
            return level;
        }
        // The rank term fades out below MIN_REFERENCE (≈ −30 dBFS) so a near-silent
        // waveform (a silent file, a stream still loading) is not stretched to full height.
        let rank = self.rank(envelope) * (envelope / Self::MIN_REFERENCE).min(1.0);
        Self::LEVEL_WEIGHT * level + (1.0 - Self::LEVEL_WEIGHT) * rank
    }
}

/// One screen column of a waveform: a vertical line from `min` to `max` (fractions of the
/// half-height, −1..1, centre 0) plus the band levels that colour it.
///
/// The analysis stores rectified levels (|x| peak and band RMS — PROTOCOL.md §9.6), not
/// signed sample extremes, so a column is symmetric: `min == -max`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Column {
    pub min: f32,
    pub max: f32,
    /// Loudest bin under the column, for colouring.
    pub bin: WaveBin,
}

impl Column {
    pub fn is_silent(&self) -> bool {
        self.max <= 0.0
    }
}

/// Reduce `bins[range]` to `cols` columns, writing into `out`: per column the maximum
/// envelope over the bins it covers, normalised by `levels`. Columns outside the track are
/// silent. `out` is cleared and reused, so calling this every frame with the same buffer
/// does not allocate once it has grown to `cols`.
pub fn columns(
    bins: &[WaveBin],
    range: Range<f64>,
    cols: usize,
    levels: &WaveLevels,
    out: &mut Vec<Column>,
) {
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
        let mut col = Column::default();
        if b - a < 1.0 {
            // Zoomed in past one bin per column: interpolate the envelope between the two
            // nearest bin centres so the outline is smooth rather than stair-stepped.
            let centre = 0.5 * (a + b);
            let under = centre.floor();
            if under >= 0.0 && under < n {
                col.bin = bins[under as usize];
                let x = centre - 0.5;
                let i = x.floor();
                let f = (x - i) as f32;
                // Hold the edge bins (outside the track is handled above).
                let env = |k: f64| envelope(&bins[k.clamp(0.0, n - 1.0) as usize]);
                let e = env(i) * (1.0 - f) + env(i + 1.0) * f;
                col.max = levels.height(e);
                col.min = -col.max;
            }
        } else if hi > lo {
            let mut best = -1.0f32;
            for bin in &bins[lo as usize..hi as usize] {
                let e = envelope(bin);
                if e > best {
                    best = e;
                    col.bin = *bin;
                }
            }
            let h = levels.height(best);
            col.max = h;
            col.min = -h;
        }
        out.push(col);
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

    fn lows(out: &[Column]) -> Vec<u8> {
        out.iter().map(|c| c.bin.low).collect()
    }

    #[test]
    fn columns_max_hold_and_pad_outside_the_track() {
        let bins: Vec<WaveBin> = (0..10).map(|i| bin(i * 10)).collect();
        let lv = WaveLevels::default();
        let mut out = Vec::new();
        columns(&bins, 0.0..10.0, 5, &lv, &mut out);
        assert_eq!(lows(&out), [10, 30, 50, 70, 90]);
        assert!(out.iter().all(|c| c.min == -c.max));
        assert!(out.windows(2).all(|w| w[0].max < w[1].max));
        // Half the window before the track start → silent columns there.
        columns(&bins, -10.0..10.0, 4, &lv, &mut out);
        assert_eq!(lows(&out), [0, 0, 40, 90]);
        assert!(out[0].is_silent() && out[1].is_silent() && !out[2].is_silent());
        // More columns than bins: each column is coloured by the bin under it and its
        // height interpolates between bin centres (no stair steps).
        columns(&bins[..2], 0.0..2.0, 4, &lv, &mut out);
        assert_eq!(lows(&out), [0, 0, 10, 10]);
        let h: Vec<f32> = out.iter().map(|c| c.max).collect();
        assert!(h[1] > 0.0 && h[1] < h[2] && h[2] < h[3], "{h:?}");
        // The buffer is reused: no growth past the column count.
        let cap = out.capacity();
        for _ in 0..10 {
            columns(&bins, 0.0..10.0, 4, &lv, &mut out);
        }
        assert_eq!(out.capacity(), cap);
        columns(&[], 0.0..1.0, 3, &lv, &mut out);
        assert!(out.iter().all(Column::is_silent) && out.len() == 3);
    }

    // ------------------------------------------------ normalisation on real analysis

    use wheelsync_audio::AudioBuffer;
    use wheelsync_audio::analysis::{detail_waveform, overview_waveform};

    /// Four-on-the-floor test signal at 128 BPM, 30 s: kick + bass + hats + pad, times
    /// `gain`, optionally hard-clipped at ±1 (a brick-walled "loud master").
    fn dance_track(gain: f32, clip: bool) -> AudioBuffer {
        let sr = 44_100u32;
        let frames = sr as usize * 30;
        let beat = (60.0 / 128.0 * sr as f64) as usize;
        let mut seed = 0x9e37_79b9u32;
        let tau = std::f32::consts::TAU;
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / sr as f32;
            let in_beat = (i % beat) as f32 / sr as f32;
            let kick = (-in_beat / 0.06).exp()
                * (tau * (50.0 + 90.0 * (-in_beat / 0.02).exp()) * in_beat).sin();
            let bass = 0.35 * (tau * 55.0 * t).sin() * (in_beat * 8.0).min(1.0);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
            let off = ((i + beat / 2) % beat) as f32 / sr as f32;
            let hat = 0.3 * noise * (-off / 0.015).exp();
            let pad = 0.05 * (tau * 220.0 * t).sin();
            // A breakdown from 20 s to 24 s: pad only.
            let breakdown = (20.0..24.0).contains(&t);
            let x = if breakdown {
                pad
            } else {
                kick + bass + hat + pad
            };
            let mut v = x * gain;
            if clip {
                v = v.tanh();
            }
            samples.push(v);
            samples.push(v);
        }
        AudioBuffer {
            sample_rate: sr,
            samples,
        }
    }

    fn spread(v: &mut [f32]) -> (f32, f32) {
        v.sort_by(f32::total_cmp);
        let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize];
        (q(0.1), q(0.9))
    }

    /// Render a whole detail waveform at `cols` columns the way the zoomed view does.
    fn render(buf: &AudioBuffer, window_s: f64) -> Vec<Column> {
        let detail = detail_waveform(buf);
        let levels = WaveLevels::measure(&detail.bins);
        let mut out = Vec::new();
        let range = zoom_bins(10.0, window_s, detail.samples_per_bin, buf.sample_rate);
        columns(&detail.bins, range, 800, &levels, &mut out);
        out
    }

    #[test]
    fn loud_master_is_not_a_solid_bar() {
        // Driven ~+15 dB into a soft clipper: sample peaks pin near full scale.
        let loud = dance_track(6.0, true);
        let detail = detail_waveform(&loud);
        let bps = loud.sample_rate as f64 / detail.samples_per_bin as f64;
        // The bug: by sample peak nearly every bin is (almost) full scale, so the old
        // peak-height render of the drop was a solid bar.
        let pinned = detail.bins.iter().filter(|b| b.peak >= 230).count();
        assert!(
            pinned as f64 > 0.75 * detail.bins.len() as f64,
            "test signal should be brick-walled ({pinned}/{})",
            detail.bins.len()
        );
        let mut old: Vec<f32> = (0..800)
            .map(|c| {
                detail.bins[((6.0 + 8.0 * c as f64 / 800.0) * bps) as usize].peak as f32 / 255.0
            })
            .collect();
        let (old10, old90) = spread(&mut old);
        assert!(old90 - old10 < 0.1, "old render: p10 {old10} p90 {old90}");
        // The fix: the rendered columns over the same 8 s window span a wide range…
        let cols = render(&loud, 8.0);
        let mut h: Vec<f32> = cols.iter().map(|c| c.max).collect();
        let distinct = {
            let mut q: Vec<i32> = h.iter().map(|x| (x * 100.0) as i32).collect();
            q.sort();
            q.dedup();
            q.len()
        };
        let (p10, p90) = spread(&mut h);
        assert!(distinct > 20, "only {distinct} distinct heights");
        assert!(
            p90 > 0.85,
            "loud parts should reach near full height: p90 {p90}"
        );
        assert!(
            p90 - p10 > 0.25,
            "columns too uniform: p10 {p10} p90 {p90} (old {old10}..{old90})"
        );
        // …and every column is a line between its own min and max.
        assert!(
            cols.iter()
                .all(|c| c.min <= 0.0 && c.max >= 0.0 && c.min == -c.max)
        );
    }

    #[test]
    fn quiet_and_loud_masters_fill_the_same_height() {
        let loud = render(&dance_track(1.0, false), 8.0);
        let quiet = render(&dance_track(0.1, false), 8.0); // −20 dB
        let peak = |c: &[Column]| c.iter().map(|c| c.max).fold(0.0f32, f32::max);
        assert!(
            peak(&loud) > 0.9 && peak(&quiet) > 0.9,
            "{} {}",
            peak(&loud),
            peak(&quiet)
        );
        // Same shape, regardless of level (up to the 8-bit linear storage of the bins,
        // which is coarse 20 dB down: hence a mean bound plus a looser worst case).
        let diffs: Vec<f32> = loud
            .iter()
            .zip(&quiet)
            .map(|(a, b)| (a.max - b.max).abs())
            .collect();
        let mean = diffs.iter().sum::<f32>() / diffs.len() as f32;
        let worst = diffs.iter().copied().fold(0.0f32, f32::max);
        assert!(mean < 0.05 && worst < 0.25, "mean {mean} worst {worst}");
    }

    #[test]
    fn quiet_passages_keep_detail() {
        // The pad-only breakdown is ~−20 dB under the drop but must still be visible.
        let buf = dance_track(1.0, false);
        let detail = detail_waveform(&buf);
        let levels = WaveLevels::measure(&detail.bins);
        let bps = buf.sample_rate as f64 / detail.samples_per_bin as f64;
        let mut out = Vec::new();
        columns(&detail.bins, 21.0 * bps..23.0 * bps, 100, &levels, &mut out);
        let max = out.iter().map(|c| c.max).fold(0.0f32, f32::max);
        assert!((0.08..0.5).contains(&max), "breakdown height {max}");
        assert!(out.iter().all(|c| !c.is_silent()));
    }

    #[test]
    fn overview_of_a_loud_master_shows_its_structure() {
        // The overview averages band power per group, so the breakdown is still a dip and
        // the drops are not all pinned to the top.
        let buf = dance_track(8.0, true);
        let ov = overview_waveform(&detail_waveform(&buf));
        let levels = WaveLevels::measure(&ov.bins);
        let mut out = Vec::new();
        columns(&ov.bins, 0.0..ov.bins.len() as f64, 300, &levels, &mut out);
        let at = |s: f64| out[(s / 30.0 * 300.0) as usize].max;
        assert!(
            at(22.0) < 0.5 * at(10.0),
            "breakdown {} vs drop {}",
            at(22.0),
            at(10.0)
        );
    }

    #[test]
    fn levels_ignore_silence_and_outliers() {
        assert_eq!(WaveLevels::measure(&[]), WaveLevels::default());
        assert_eq!(
            WaveLevels::measure(&[WaveBin::default(); 100]),
            WaveLevels::default()
        );
        // 1 % of the bins are a full-scale spike: the reference follows the body of the
        // track, not the spike.
        let mut bins = vec![bin(100); 990];
        bins.extend(vec![bin(255); 10]);
        let lv = WaveLevels::measure(&bins);
        assert!(
            (lv.reference - 100.0 / 255.0).abs() < 0.01,
            "{}",
            lv.reference
        );
        assert_eq!(lv.height(1.0), 1.0);
        // Near-silence is not blown up to full height.
        let lv = WaveLevels::measure(&[bin(1), bin(2), bin(3)]);
        assert!(lv.height(3.0 / 255.0) < 0.5);
        assert_eq!(lv.height(f32::NAN), 0.0);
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
