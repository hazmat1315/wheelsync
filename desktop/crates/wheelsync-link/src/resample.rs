//! Streaming stereo resampler to 48 kHz, the only rate Opus streams use. Most sound cards
//! that don't run at 48 kHz run at 44.1 kHz.
//!
//! Polyphase windowed sinc: the ratio is reduced to `up / down` and every output frame uses
//! one of `up` precomputed filters, so there is no drift.

/// Filter length in input frames when upsampling. Longer when downsampling, because the
/// cutoff is lower.
const TAPS: usize = 48;
/// Cutoff relative to the lower of the two Nyquist frequencies; leaves room for the filter's
/// transition band.
const CUTOFF: f64 = 0.92;

pub(crate) struct Resampler {
    up: usize,
    down: usize,
    taps: usize,
    /// `up` filters of `taps` coefficients each.
    filters: Vec<f32>,
    /// Input frames still needed, starting at the next output's filter window.
    history: Vec<[f32; 2]>,
    /// Position of the next output between two input frames, in 1/`up`.
    phase: usize,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Resampler {
        let g = gcd(from, to);
        let (up, down) = ((to / g) as usize, (from / g) as usize);
        let scale = (up as f64 / down as f64).min(1.0);
        let half = (TAPS as f64 / 2.0 / scale).ceil() as usize;
        let cutoff = CUTOFF * scale;
        let mut filters = Vec::with_capacity(up * half * 2);
        for phase in 0..up {
            let row: Vec<f64> = (0..half * 2)
                .map(|tap| {
                    // Distance from the output's position, in input frames.
                    let t = tap as f64 - (half - 1) as f64 - phase as f64 / up as f64;
                    sinc(cutoff * t) * blackman(t / half as f64)
                })
                .collect();
            let sum: f64 = row.iter().sum();
            filters.extend(row.iter().map(|c| (c / sum) as f32));
        }
        let mut r = Resampler {
            up,
            down,
            taps: half * 2,
            filters,
            history: vec![],
            phase: 0,
        };
        r.reset();
        r
    }

    /// Forget the past. Output frame 0 lines up with the next input frame.
    pub fn reset(&mut self) {
        self.phase = 0;
        self.history.clear();
        self.history.resize(self.taps / 2 - 1, [0.0; 2]);
    }

    pub fn push(&mut self, input: &[[f32; 2]], mut out: impl FnMut([f32; 2])) {
        self.history.extend_from_slice(input);
        let mut start = 0;
        while let Some(window) = self.history.get(start..start + self.taps) {
            let filter = &self.filters[self.phase * self.taps..][..self.taps];
            let mut sum = [0.0f32; 2];
            for (frame, c) in window.iter().zip(filter) {
                sum[0] += frame[0] * c;
                sum[1] += frame[1] * c;
            }
            out(sum);
            self.phase += self.down;
            start += self.phase / self.up;
            self.phase %= self.up;
        }
        self.history.drain(..start);
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn sinc(x: f64) -> f64 {
    let x = x * std::f64::consts::PI;
    if x.abs() < 1e-9 { 1.0 } else { x.sin() / x }
}

/// `x` in −1…1.
fn blackman(x: f64) -> f64 {
    let x = x * std::f64::consts::PI;
    0.42 + 0.5 * x.cos() + 0.08 * (2.0 * x).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, rate: u32, frames: usize) -> Vec<[f32; 2]> {
        (0..frames)
            .map(|i| {
                let v = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() as f32;
                [v, -v]
            })
            .collect()
    }

    fn resample(from: u32, input: &[[f32; 2]], block: usize) -> Vec<[f32; 2]> {
        let mut r = Resampler::new(from, 48_000);
        let mut out = vec![];
        for b in input.chunks(block) {
            r.push(b, |f| out.push(f));
        }
        out
    }

    #[test]
    fn keeps_pitch_level_and_alignment() {
        for (from, hz) in [
            (44_100, 1000.0),
            (44_100, 15_000.0),
            (96_000, 1000.0),
            (192_000, 10_000.0),
            (32_000, 5000.0),
        ] {
            let out = resample(from, &sine(hz, from, from as usize / 5), 256);
            let want = sine(hz, 48_000, out.len());
            // All but the filter's look-ahead has come out.
            assert!((9_500..=9_600).contains(&out.len()), "{}", out.len());
            for i in 200..out.len() {
                for c in 0..2 {
                    let err = (out[i][c] - want[i][c]).abs();
                    assert!(err < 0.003, "{from} Hz, {hz} Hz tone, frame {i}: {err}");
                }
            }
        }
    }

    #[test]
    fn removes_what_48_khz_cannot_carry() {
        let out = resample(96_000, &sine(30_000.0, 96_000, 9600), 256);
        assert!(out[200..].iter().all(|f| f[0].abs() < 0.003));
    }

    #[test]
    fn block_size_does_not_matter() {
        let input = sine(440.0, 44_100, 3000);
        assert_eq!(resample(44_100, &input, 1), resample(44_100, &input, 3000));
    }
}
