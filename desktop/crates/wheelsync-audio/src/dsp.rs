//! DSP building blocks. All maths is plain `f32`/`f64` so it can be unit-tested offline.

use std::f64::consts::PI;
use wheelsync_core::CrossfaderCurve;

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn gain_to_db(g: f32) -> f32 {
    20.0 * g.max(1e-9).log10()
}

/// Crossfader gains `(deck_a, deck_b)` for position `x` in -1 (A) ..= +1 (B).
pub fn crossfader_gains(x: f32, curve: CrossfaderCurve) -> (f32, f32) {
    let t = ((x.clamp(-1.0, 1.0) + 1.0) * 0.5) as f64;
    let (a, b) = match curve {
        // Constant power: a² + b² = 1 everywhere, so a centred fade has no level dip.
        CrossfaderCurve::Smooth => ((t * PI / 2.0).cos(), (t * PI / 2.0).sin()),
        CrossfaderCurve::Linear => (1.0 - t, t),
        // Cut curve for scratching: each side reaches full volume within 5% of travel.
        CrossfaderCurve::Sharp => (((1.0 - t) * 20.0).min(1.0), (t * 20.0).min(1.0)),
    };
    (a as f32, b as f32)
}

/// Channel fader taper (0..=1 → gain). Squared ≈ audio taper: -12 dB at half travel.
pub fn fader_gain(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    v * v
}

/// Transparent below ±0.9, then smoothly saturates towards ±1.0 so the master bus can
/// never exceed full scale (v0 safety limiter; a look-ahead limiter is on the roadmap).
pub fn soft_clip(x: f32) -> f32 {
    const KNEE: f32 = 0.9;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        let y = KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh();
        y.copysign(x)
    }
}

/// Normalised biquad coefficients (a0 == 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoeffs {
    pub const IDENTITY: BiquadCoeffs = BiquadCoeffs {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    fn norm(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        BiquadCoeffs {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn w0(f: f64, sr: f64) -> f64 {
        2.0 * PI * (f.clamp(1.0, sr * 0.49)) / sr
    }

    // Formulas: Robert Bristow-Johnson, "Cookbook formulae for audio EQ biquad filter
    // coefficients".
    pub fn low_pass(f: f64, q: f64, sr: f64) -> Self {
        let w0 = Self::w0(f, sr);
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        Self::norm(
            (1.0 - c) / 2.0,
            1.0 - c,
            (1.0 - c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        )
    }

    pub fn high_pass(f: f64, q: f64, sr: f64) -> Self {
        let w0 = Self::w0(f, sr);
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        Self::norm(
            (1.0 + c) / 2.0,
            -(1.0 + c),
            (1.0 + c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        )
    }

    pub fn peaking(f: f64, q: f64, gain_db: f64, sr: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = Self::w0(f, sr);
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        Self::norm(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        )
    }

    /// Shelf with slope S = 1.
    pub fn low_shelf(f: f64, gain_db: f64, sr: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = Self::w0(f, sr);
        let (s, c) = w0.sin_cos();
        let alpha = s / 2.0 * 2f64.sqrt();
        let sa = 2.0 * a.sqrt() * alpha;
        Self::norm(
            a * ((a + 1.0) - (a - 1.0) * c + sa),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - sa),
            (a + 1.0) + (a - 1.0) * c + sa,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - sa,
        )
    }

    pub fn high_shelf(f: f64, gain_db: f64, sr: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = Self::w0(f, sr);
        let (s, c) = w0.sin_cos();
        let alpha = s / 2.0 * 2f64.sqrt();
        let sa = 2.0 * a.sqrt() * alpha;
        Self::norm(
            a * ((a + 1.0) + (a - 1.0) * c + sa),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
            a * ((a + 1.0) + (a - 1.0) * c - sa),
            (a + 1.0) - (a - 1.0) * c + sa,
            2.0 * ((a - 1.0) - (a + 1.0) * c),
            (a + 1.0) - (a - 1.0) * c - sa,
        )
    }

    /// Magnitude response at frequency `f` (for tests and UI curves).
    pub fn magnitude_at(&self, f: f64, sr: f64) -> f64 {
        let w = 2.0 * PI * f / sr;
        let (z1r, z1i) = (w.cos(), -w.sin());
        let (z2r, z2i) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let nr = self.b0 + self.b1 * z1r + self.b2 * z2r;
        let ni = self.b1 * z1i + self.b2 * z2i;
        let dr = 1.0 + self.a1 * z1r + self.a2 * z2r;
        let di = self.a1 * z1i + self.a2 * z2i;
        ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()
    }
}

/// Stereo biquad, transposed direct form II, `f64` state (stable at low cutoffs).
#[derive(Debug, Clone)]
pub struct StereoBiquad {
    pub coeffs: BiquadCoeffs,
    s1: [f64; 2],
    s2: [f64; 2],
}

impl Default for StereoBiquad {
    fn default() -> Self {
        StereoBiquad {
            coeffs: BiquadCoeffs::IDENTITY,
            s1: [0.0; 2],
            s2: [0.0; 2],
        }
    }
}

impl StereoBiquad {
    #[inline]
    pub fn tick(&mut self, ch: usize, x: f32) -> f32 {
        let c = &self.coeffs;
        let x = x as f64;
        let y = c.b0 * x + self.s1[ch];
        self.s1[ch] = c.b1 * x - c.a1 * y + self.s2[ch];
        self.s2[ch] = c.b2 * x - c.a2 * y;
        y as f32
    }

    pub fn process_interleaved(&mut self, buf: &mut [f32]) {
        for fr in buf.as_chunks_mut::<2>().0 {
            fr[0] = self.tick(0, fr[0]);
            fr[1] = self.tick(1, fr[1]);
        }
    }

    pub fn reset(&mut self) {
        self.s1 = [0.0; 2];
        self.s2 = [0.0; 2];
    }
}

/// Linear per-sample ramp between parameter values to avoid zipper noise.
#[derive(Debug, Clone, Copy)]
pub struct Smoothed {
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
    ramp_len: u32,
}

impl Smoothed {
    pub fn new(value: f32, ramp_len: u32) -> Self {
        Smoothed {
            current: value,
            target: value,
            step: 0.0,
            remaining: 0,
            ramp_len: ramp_len.max(1),
        }
    }

    pub fn set(&mut self, target: f32) {
        if target != self.target {
            self.target = target;
            self.remaining = self.ramp_len;
            self.step = (target - self.current) / self.ramp_len as f32;
        }
    }

    #[inline]
    pub fn next_value(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            self.current = if self.remaining == 0 {
                self.target
            } else {
                self.current + self.step
            };
        }
        self.current
    }

    pub fn value(&self) -> f32 {
        self.current
    }

    pub fn target(&self) -> f32 {
        self.target
    }
}

/// Isolator-style 3-band EQ: low shelf 200 Hz, mid peak 1 kHz (Q 0.7), high shelf 4 kHz.
/// Gains are clamped to -26..=+6 dB (-26 dB is the "kill" position).
///
/// v0 uses shelving/peaking biquads; a true Linkwitz-Riley band-split isolator (full
/// -∞ kill) is on the roadmap.
#[derive(Debug, Clone, Default)]
pub struct ThreeBandEq {
    bands: [StereoBiquad; 3],
    gains_db: [f32; 3],
}

pub const EQ_MIN_DB: f32 = -26.0;
pub const EQ_MAX_DB: f32 = 6.0;
const EQ_LOW_HZ: f64 = 200.0;
const EQ_MID_HZ: f64 = 1000.0;
const EQ_HIGH_HZ: f64 = 4000.0;

impl ThreeBandEq {
    pub fn set_gains(&mut self, gains_db: [f32; 3], sr: f64) {
        for (i, g) in gains_db.iter().enumerate() {
            let g = g.clamp(EQ_MIN_DB, EQ_MAX_DB);
            if g == self.gains_db[i] && self.bands[i].coeffs != BiquadCoeffs::IDENTITY {
                continue;
            }
            self.gains_db[i] = g;
            self.bands[i].coeffs = if g.abs() < 0.01 {
                BiquadCoeffs::IDENTITY
            } else {
                match i {
                    0 => BiquadCoeffs::low_shelf(EQ_LOW_HZ, g as f64, sr),
                    1 => BiquadCoeffs::peaking(EQ_MID_HZ, 0.7, g as f64, sr),
                    _ => BiquadCoeffs::high_shelf(EQ_HIGH_HZ, g as f64, sr),
                }
            };
        }
    }

    pub fn is_flat(&self) -> bool {
        self.gains_db.iter().all(|g| g.abs() < 0.01)
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        if self.is_flat() {
            return;
        }
        for b in self.bands.iter_mut() {
            if b.coeffs != BiquadCoeffs::IDENTITY {
                b.process_interleaved(buf);
            }
        }
    }

    /// Combined magnitude response in dB at `f`.
    pub fn response_db(&self, f: f64, sr: f64) -> f64 {
        let m: f64 = self
            .bands
            .iter()
            .map(|b| b.coeffs.magnitude_at(f, sr))
            .product();
        20.0 * m.log10()
    }
}

/// One-knob DJ filter: -1 = low-pass down to 60 Hz, 0 = bypass, +1 = high-pass up to 8 kHz.
/// The knob value is smoothed per block and coefficients recomputed only on change.
#[derive(Debug, Clone)]
pub struct DjFilter {
    filt: StereoBiquad,
    target: f32,
    current: f32,
}

const FILTER_DEADZONE: f32 = 0.02;
const FILTER_Q: f64 = 0.9;

impl Default for DjFilter {
    fn default() -> Self {
        DjFilter {
            filt: StereoBiquad::default(),
            target: 0.0,
            current: 0.0,
        }
    }
}

impl DjFilter {
    pub fn set(&mut self, v: f32) {
        self.target = v.clamp(-1.0, 1.0);
    }

    /// Cutoff for a knob value (`None` = bypass).
    pub fn cutoff_for(v: f32) -> Option<(bool, f64)> {
        if v.abs() < FILTER_DEADZONE {
            None
        } else if v < 0.0 {
            Some((false, 20_000.0 * (60.0f64 / 20_000.0).powf(-v as f64)))
        } else {
            Some((true, 20.0 * (8_000.0f64 / 20.0).powf(v as f64)))
        }
    }

    pub fn process(&mut self, buf: &mut [f32], sr: f64) {
        // Move at most 0.1 knob-units per block (~5 ms) to avoid coefficient jumps.
        let delta = (self.target - self.current).clamp(-0.1, 0.1);
        let changed = delta != 0.0;
        self.current += delta;
        match Self::cutoff_for(self.current) {
            None => {
                if changed {
                    self.filt.reset();
                }
            }
            Some((hp, fc)) => {
                if changed || self.filt.coeffs == BiquadCoeffs::IDENTITY {
                    self.filt.coeffs = if hp {
                        BiquadCoeffs::high_pass(fc, FILTER_Q, sr)
                    } else {
                        BiquadCoeffs::low_pass(fc, FILTER_Q, sr)
                    };
                }
                self.filt.process_interleaved(buf);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn sine(freq: f64, n: usize) -> Vec<f32> {
        (0..n)
            .flat_map(|i| {
                let v = (2.0 * PI * freq * i as f64 / SR).sin() as f32 * 0.5;
                [v, v]
            })
            .collect()
    }

    fn rms_tail(buf: &[f32]) -> f32 {
        let tail = &buf[buf.len() / 2..];
        (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt()
    }

    #[test]
    fn constant_power_crossfader() {
        for i in 0..=20 {
            let x = -1.0 + i as f32 * 0.1;
            let (a, b) = crossfader_gains(x, CrossfaderCurve::Smooth);
            assert!((a * a + b * b - 1.0).abs() < 1e-5, "x={x}");
        }
        assert_eq!(crossfader_gains(-1.0, CrossfaderCurve::Smooth).1, 0.0);
        assert!(crossfader_gains(1.0, CrossfaderCurve::Smooth).0.abs() < 1e-6);
        let (a, b) = crossfader_gains(0.0, CrossfaderCurve::Smooth);
        assert!((a - b).abs() < 1e-6 && (a - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    }

    #[test]
    fn linear_and_sharp_crossfader() {
        assert_eq!(crossfader_gains(0.0, CrossfaderCurve::Linear), (0.5, 0.5));
        assert_eq!(crossfader_gains(0.0, CrossfaderCurve::Sharp), (1.0, 1.0));
        assert_eq!(crossfader_gains(0.8, CrossfaderCurve::Sharp), (1.0, 1.0));
        assert_eq!(crossfader_gains(1.0, CrossfaderCurve::Sharp), (0.0, 1.0));
        let (a, _) = crossfader_gains(0.95, CrossfaderCurve::Sharp);
        assert!((a - 0.5).abs() < 1e-5);
        // Out-of-range input is clamped.
        assert_eq!(crossfader_gains(-5.0, CrossfaderCurve::Linear), (1.0, 0.0));
    }

    #[test]
    fn fader_taper_and_db() {
        assert_eq!(fader_gain(0.0), 0.0);
        assert_eq!(fader_gain(1.0), 1.0);
        assert!((gain_to_db(fader_gain(0.5)) + 12.04).abs() < 0.01);
        assert!((db_to_gain(-6.0) - 0.501).abs() < 0.001);
        assert!((gain_to_db(db_to_gain(3.3)) - 3.3).abs() < 1e-4);
    }

    #[test]
    fn soft_clip_is_transparent_then_bounded_and_monotonic() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert_eq!(soft_clip(-0.9), -0.9);
        let mut prev = 0.0;
        for i in 0..1000 {
            let x = i as f32 * 0.01;
            let y = soft_clip(x);
            assert!(y <= 1.0 && y >= prev);
            assert_eq!(soft_clip(-x), -y);
            prev = y;
        }
    }

    #[test]
    fn shelf_and_peak_responses_hit_their_gains() {
        let ls = BiquadCoeffs::low_shelf(200.0, -12.0, SR);
        assert!((20.0 * ls.magnitude_at(10.0, SR).log10() + 12.0).abs() < 0.1);
        assert!((20.0 * ls.magnitude_at(15_000.0, SR).log10()).abs() < 0.1);
        let hs = BiquadCoeffs::high_shelf(4000.0, 6.0, SR);
        assert!((20.0 * hs.magnitude_at(20_000.0, SR).log10() - 6.0).abs() < 0.2);
        assert!((20.0 * hs.magnitude_at(50.0, SR).log10()).abs() < 0.05);
        let pk = BiquadCoeffs::peaking(1000.0, 0.7, -10.0, SR);
        assert!((20.0 * pk.magnitude_at(1000.0, SR).log10() + 10.0).abs() < 0.01);
    }

    #[test]
    fn lowpass_highpass_cutoffs_are_minus_3db() {
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let lp = BiquadCoeffs::low_pass(1000.0, q, SR);
        assert!((20.0 * lp.magnitude_at(1000.0, SR).log10() + 3.01).abs() < 0.05);
        assert!(lp.magnitude_at(10_000.0, SR) < 0.02);
        let hp = BiquadCoeffs::high_pass(1000.0, q, SR);
        assert!((20.0 * hp.magnitude_at(1000.0, SR).log10() + 3.01).abs() < 0.05);
        assert!(hp.magnitude_at(100.0, SR) < 0.02);
    }

    #[test]
    fn eq_low_kill_attenuates_bass_in_time_domain() {
        let mut eq = ThreeBandEq::default();
        eq.set_gains([EQ_MIN_DB, 0.0, 0.0], SR);
        let mut bass = sine(50.0, 48_000);
        let before = rms_tail(&bass);
        eq.process(&mut bass);
        let att = gain_to_db(rms_tail(&bass) / before);
        assert!(att < -23.0, "bass attenuation only {att} dB");
        // Highs pass untouched.
        let mut eq2 = ThreeBandEq::default();
        eq2.set_gains([EQ_MIN_DB, 0.0, 0.0], SR);
        let mut hi = sine(8000.0, 48_000);
        let before = rms_tail(&hi);
        eq2.process(&mut hi);
        assert!(gain_to_db(rms_tail(&hi) / before).abs() < 0.5);
    }

    #[test]
    fn flat_eq_is_bit_exact_passthrough() {
        let mut eq = ThreeBandEq::default();
        eq.set_gains([0.0; 3], SR);
        let orig = sine(440.0, 1000);
        let mut b = orig.clone();
        eq.process(&mut b);
        assert_eq!(b, orig);
        assert!(eq.response_db(440.0, SR).abs() < 1e-9);
    }

    #[test]
    fn dj_filter_sweeps() {
        assert_eq!(DjFilter::cutoff_for(0.0), None);
        let (hp, fc) = DjFilter::cutoff_for(-1.0).unwrap();
        assert!(!hp && (fc - 60.0).abs() < 0.01);
        let (hp, fc) = DjFilter::cutoff_for(1.0).unwrap();
        assert!(hp && (fc - 8000.0).abs() < 0.01);
        // Fully closed LPF kills a 5 kHz tone.
        let mut f = DjFilter::default();
        f.set(-1.0);
        let mut tone = sine(5000.0, 48_000);
        let before = rms_tail(&tone);
        for chunk in tone.chunks_mut(512) {
            f.process(chunk, SR);
        }
        assert!(gain_to_db(rms_tail(&tone) / before) < -40.0);
        // Centred filter is passthrough.
        let mut f = DjFilter::default();
        let orig = sine(5000.0, 1000);
        let mut b = orig.clone();
        f.process(&mut b, SR);
        assert_eq!(b, orig);
    }

    #[test]
    fn smoothing_ramps_linearly() {
        let mut s = Smoothed::new(0.0, 4);
        s.set(1.0);
        let v: Vec<f32> = (0..6).map(|_| s.next_value()).collect();
        assert_eq!(v, vec![0.25, 0.5, 0.75, 1.0, 1.0, 1.0]);
    }
}
