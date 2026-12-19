//! Musical key detection.
//!
//! Method (Krumhansl–Schmuckler key finding on an audio chromagram):
//! 1. Mix to mono, low-pass and decimate to ≈ 11–12 kHz, and take up to [`MAX_FRAMES`]
//!    windows of ≈ 0.7 s spread evenly over the whole track.
//! 2. In each magnitude spectrum, keep local peaks between 100 Hz and 2 kHz (interpolated
//!    to sub-bin accuracy). Peaks favour notes over drums and noise, which are broadband.
//! 3. Estimate how far the track is tuned from A = 440 Hz, as the circular mean of the
//!    peaks' distances to the nearest semitone.
//! 4. Fold the peaks into 12 pitch classes. Each window is normalised so loud sections don't
//!    outvote quiet ones.
//! 5. Correlate the chroma with Temperley's major and minor key profiles in all 12
//!    rotations. The best of the 24 wins. (The better-known Krumhansl–Kessler profiles did
//!    clearly worse on the chord progressions in the tests: they favour the dominant and
//!    the relative minor.)
//!
//! Limits:
//! * One key per track: modulations are averaged out and the dominant section wins.
//! * Typical mistakes are musically close: the relative major/minor (8B ↔ 8A) or a fifth
//!   away (one Camelot step), because those keys share all or nearly all their notes.
//!   Natural-minor vamps without a V chord (Am–G–F–G) are the usual victims: the minor
//!   profile expects the raised seventh of harmonic minor.
//! * Only major and minor. Modal tracks are reported as the closest of the two.
//! * Tuning is resolved to ±50 cents, so a track pitched by more than that (varispeed) is
//!   reported in the key it actually sounds in.
//! * Below 100 Hz the kick drum masks the bass, so sub-bass-only tracks rely on harmonics.
//! * Drum-only, noisy or atonal audio gives `None` when the chroma is flat or fits no key,
//!   but tuned percussion can still be reported as a key.

use crate::decode::AudioBuffer;
use std::f64::consts::PI;
use wheelsync_core::MusicalKey;

const FFT_SIZE: usize = 8192;
/// Analysis windows per track (≈ 7 min without overlap).
const MAX_FRAMES: usize = 600;
const TARGET_RATE: f64 = 11_025.0;
const MIN_HZ: f64 = 100.0;
const MAX_HZ: f64 = 2000.0;
/// Peaks below this fraction of the window's strongest one are ignored (−40 dB).
const PEAK_FLOOR: f32 = 0.01;
/// Below this correlation the chroma doesn't look like any key.
const MIN_CORRELATION: f64 = 0.5;
/// Below this relative spread (σ/mean) the chroma is flat: noise or drums.
const MIN_SPREAD: f64 = 0.15;

/// How often each scale degree sounds in a key, from the tonic up in semitones. Temperley's
/// profiles from the Kostka–Payne corpus ("Music and Probability", 2007).
const MAJOR: [f64; 12] = [
    0.748, 0.060, 0.488, 0.082, 0.670, 0.460, 0.096, 0.715, 0.104, 0.366, 0.057, 0.400,
];
const MINOR: [f64; 12] = [
    0.712, 0.084, 0.474, 0.618, 0.049, 0.460, 0.105, 0.747, 0.404, 0.067, 0.133, 0.330,
];

/// In-place radix-2 FFT with precomputed twiddles.
struct Fft {
    twiddles: Vec<(f32, f32)>,
}

impl Fft {
    fn new(n: usize) -> Fft {
        assert!(n.is_power_of_two());
        let twiddles = (0..n / 2)
            .map(|k| {
                let (s, c) = (-2.0 * PI * k as f64 / n as f64).sin_cos();
                (c as f32, s as f32)
            })
            .collect();
        Fft { twiddles }
    }

    fn run(&self, x: &mut [(f32, f32)]) {
        let n = x.len();
        assert_eq!(n, self.twiddles.len() * 2);
        for i in 0..n {
            let j = i.reverse_bits() >> (usize::BITS - n.trailing_zeros());
            if i < j {
                x.swap(i, j);
            }
        }
        let mut half = 1;
        while half < n {
            let stride = n / (2 * half);
            for group in x.chunks_exact_mut(2 * half) {
                let (lo, hi) = group.split_at_mut(half);
                for (k, (a, b)) in lo.iter_mut().zip(hi).enumerate() {
                    let (wr, wi) = self.twiddles[k * stride];
                    let t = (b.0 * wr - b.1 * wi, b.0 * wi + b.1 * wr);
                    *b = (a.0 - t.0, a.1 - t.1);
                    *a = (a.0 + t.0, a.1 + t.1);
                }
            }
            half *= 2;
        }
    }
}

/// Windowed-sinc low-pass for decimating by `factor`, unity gain at DC. It passes
/// [`MAX_HZ`] and removes what would alias onto the analysed range.
fn decimation_filter(factor: usize) -> Vec<f32> {
    if factor == 1 {
        return vec![1.0];
    }
    let half = (4 * factor) as isize;
    let cutoff = 0.35 / factor as f64; // cycles per input sample
    let taps: Vec<f64> = (-half..=half)
        .map(|i| {
            let x = 2.0 * cutoff * i as f64;
            let sinc = if i == 0 {
                1.0
            } else {
                (PI * x).sin() / (PI * x)
            };
            sinc * (0.5 + 0.5 * (PI * i as f64 / (half + 1) as f64).cos())
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    taps.iter().map(|t| (t / sum) as f32).collect()
}

/// A spectral peak: fractional MIDI note number and normalised weight.
type Peak = (f64, f64);

fn spectral_peaks(buf: &AudioBuffer) -> Vec<Peak> {
    let factor = ((buf.sample_rate as f64 / TARGET_RATE).round() as usize).max(1);
    let rate = buf.sample_rate as f64 / factor as f64;
    let taps = decimation_filter(factor);
    let span = FFT_SIZE * factor + taps.len() - 1; // source frames per window
    if buf.frames() < span {
        return vec![];
    }
    let room = buf.frames() - span;
    let windows = (room / (FFT_SIZE * factor) + 1).min(MAX_FRAMES);
    let hann: Vec<f32> = (0..FFT_SIZE)
        .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / FFT_SIZE as f64).cos()) as f32)
        .collect();
    let fft = Fft::new(FFT_SIZE);
    let hz_per_bin = rate / FFT_SIZE as f64;
    let lo = (MIN_HZ / hz_per_bin).ceil() as usize;
    let hi = ((MAX_HZ / hz_per_bin) as usize).min(FFT_SIZE / 2 - 2);

    let mut mono = vec![0.0f32; span];
    let mut spectrum = vec![(0.0f32, 0.0f32); FFT_SIZE];
    let mut mags = vec![0.0f32; hi + 2];
    let mut peaks = vec![];
    for w in 0..windows {
        let start = room * w / (windows - 1).max(1);
        let frames = buf.samples[start * 2..(start + span) * 2]
            .as_chunks::<2>()
            .0;
        for (m, f) in mono.iter_mut().zip(frames) {
            *m = 0.5 * (f[0] + f[1]);
        }
        for (i, (x, h)) in spectrum.iter_mut().zip(&hann).enumerate() {
            let input = &mono[i * factor..][..taps.len()];
            let y: f32 = input.iter().zip(&taps).map(|(a, b)| a * b).sum();
            *x = (y * h, 0.0);
        }
        fft.run(&mut spectrum);
        for (m, c) in mags.iter_mut().zip(&spectrum) {
            *m = c.0.hypot(c.1);
        }
        let max = mags[lo..=hi].iter().copied().fold(0.0, f32::max);
        // Full scale is FFT_SIZE / 4 with a Hann window; skip windows below ≈ −80 dBFS.
        if max < FFT_SIZE as f32 / 4.0 * 1e-4 {
            continue;
        }
        let first = peaks.len();
        for k in lo..=hi {
            let (a, b, c) = (mags[k - 1], mags[k], mags[k + 1]);
            if b > max * PEAK_FLOOR && b > a && b >= c {
                // Parabola through the log magnitudes gives the true peak position.
                let (la, lb, lc) = (a.max(1e-9).ln(), b.ln(), c.max(1e-9).ln());
                let shift = 0.5 * (la - lc) / (la - 2.0 * lb + lc);
                let hz = (k as f64 + shift as f64) * hz_per_bin;
                // Square root: compress, so one loud lead doesn't hide the harmony.
                peaks.push((69.0 + 12.0 * (hz / 440.0).log2(), (b as f64).sqrt()));
            }
        }
        let total: f64 = peaks[first..].iter().map(|p| p.1).sum();
        for p in &mut peaks[first..] {
            p.1 /= total;
        }
    }
    peaks
}

/// Energy per pitch class (0 = C), corrected for the track's tuning.
fn chroma(peaks: &[Peak]) -> [f64; 12] {
    let (mut s, mut c) = (0.0, 0.0);
    for (note, w) in peaks {
        let (ps, pc) = (2.0 * PI * note).sin_cos();
        s += w * ps;
        c += w * pc;
    }
    let tuning = s.atan2(c) / (2.0 * PI); // semitones, −0.5..0.5
    let mut out = [0.0; 12];
    for (note, w) in peaks {
        let note = note - tuning;
        let nearest = note.round();
        // Notes between two semitones say little about either.
        let on_pitch = (PI * (note - nearest)).cos().powi(2);
        out[(nearest as i64).rem_euclid(12) as usize] += w * on_pitch;
    }
    out
}

/// Pearson correlation of `chroma`, read from `tonic` up, with a key profile.
fn correlation(chroma: &[f64; 12], tonic: usize, profile: &[f64; 12]) -> f64 {
    let mean = |v: &[f64; 12]| v.iter().sum::<f64>() / 12.0;
    let (mc, mp) = (mean(chroma), mean(profile));
    let (mut cp, mut cc, mut pp) = (0.0, 0.0, 0.0);
    for (i, p) in profile.iter().enumerate() {
        let (dc, dp) = (chroma[(tonic + i) % 12] - mc, p - mp);
        cp += dc * dp;
        cc += dc * dc;
        pp += dp * dp;
    }
    cp / (cc * pp).sqrt().max(1e-12)
}

/// Estimate the key of a track. `None` for silence, very short input (< 1 s) and audio
/// without a clear tonal centre. See the module docs for the method and its limits.
pub fn detect_key(buf: &AudioBuffer) -> Option<MusicalKey> {
    let chroma = chroma(&spectral_peaks(buf));
    let mean = chroma.iter().sum::<f64>() / 12.0;
    let variance = chroma.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / 12.0;
    if mean <= 0.0 || variance.sqrt() / mean < MIN_SPREAD {
        return None;
    }
    let (score, key) = (0..24)
        .map(|i| {
            let (tonic, major) = (i / 2, i % 2 == 1);
            let profile = if major { &MAJOR } else { &MINOR };
            let key = MusicalKey::from_tonic(tonic as u8, major);
            (correlation(&chroma, tonic, profile), key)
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    (score >= MIN_CORRELATION).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each chord (MIDI notes) is held for 1 s with six decaying harmonics per note.
    fn progression(chords: &[[i32; 3]], transpose: f64, seconds: usize, sr: u32) -> AudioBuffer {
        let mut samples = Vec::with_capacity(seconds * sr as usize * 2);
        for s in 0..seconds {
            let chord = chords[s % chords.len()];
            for i in 0..sr as usize {
                let t = i as f64 / sr as f64;
                let mut v = 0.0;
                for n in chord {
                    let f = 440.0 * 2f64.powf((n as f64 + transpose - 69.0) / 12.0);
                    for h in 1..=6 {
                        v += (2.0 * PI * f * h as f64 * t).sin() / (h * h) as f64;
                    }
                }
                let env = (t * 50.0).min(1.0) * ((1.0 - t) * 50.0).min(1.0);
                let v = (v * env * 0.12) as f32;
                samples.extend_from_slice(&[v, v]);
            }
        }
        AudioBuffer {
            sample_rate: sr,
            samples,
        }
    }

    // I–vi–IV–V in C major and i–iv–v–i in A minor (natural).
    const C_MAJOR: [[i32; 3]; 4] = [[60, 64, 67], [57, 60, 64], [53, 57, 60], [55, 59, 62]];
    const A_MINOR: [[i32; 3]; 4] = [[57, 60, 64], [62, 65, 69], [64, 67, 71], [57, 60, 64]];

    fn camelot(buf: &AudioBuffer) -> Option<String> {
        detect_key(buf).map(|k| k.camelot())
    }

    #[test]
    fn c_major_progression_in_any_octave() {
        for octave in [-12.0, 0.0, 12.0] {
            let buf = progression(&C_MAJOR, octave, 12, 44_100);
            assert_eq!(camelot(&buf).as_deref(), Some("8B"), "octave {octave}");
        }
    }

    #[test]
    fn common_progressions() {
        let maj = |root: i32| [root, root + 4, root + 7];
        let min = |root: i32| [root, root + 3, root + 7];
        let (c, d, e, f, g, a) = (60, 62, 64, 65, 67, 57);
        for (name, chords, want) in [
            ("I-V-vi-IV", [maj(c), maj(g), min(a), maj(f)], "8B"),
            ("I-IV-V-I", [maj(c), maj(f), maj(g), maj(c)], "8B"),
            ("ii-V-I-I", [min(d), maj(g), maj(c), maj(c)], "8B"),
            ("I-iii-IV-V", [maj(c), min(e), maj(f), maj(g)], "8B"),
            ("i-iv-V-i", [min(a), min(d), maj(e), min(a)], "8A"),
            ("i-i-VI-v", [min(a), min(a), maj(f), min(e)], "8A"),
        ] {
            let buf = progression(&chords, 0.0, 4, 44_100);
            assert_eq!(camelot(&buf).as_deref(), Some(want), "{name}");
        }
    }

    #[test]
    fn every_transposition_and_mode() {
        for semis in 0..12u8 {
            let buf = progression(&C_MAJOR, semis as f64 - 6.0, 8, 44_100);
            let want = MusicalKey::from_tonic((semis + 6) % 12, true);
            assert_eq!(detect_key(&buf), Some(want), "major {semis}");
            let buf = progression(&A_MINOR, semis as f64 - 6.0, 8, 44_100);
            let want = MusicalKey::from_tonic((9 + semis + 6) % 12, false);
            assert_eq!(detect_key(&buf), Some(want), "minor {semis}");
        }
    }

    #[test]
    fn tolerates_detuning_sample_rates_and_drums() {
        for (cents, sr) in [
            (0.0, 48_000),
            (0.35, 44_100),
            (-0.35, 96_000),
            (0.0, 22_050),
        ] {
            let buf = progression(&C_MAJOR, cents, 8, sr);
            assert_eq!(camelot(&buf).as_deref(), Some("8B"), "{cents} {sr}");
        }
        let mut buf = progression(&A_MINOR, 0.0, 12, 44_100);
        let drums = crate::analysis::tests::click_track(126.0, 0.1, 12.0, 44_100);
        for (a, b) in buf.samples.iter_mut().zip(&drums.samples) {
            *a += b;
        }
        assert_eq!(camelot(&buf).as_deref(), Some("8A"));
    }

    #[test]
    fn silence_noise_and_short_clips_have_no_key() {
        let buf = |samples| AudioBuffer {
            sample_rate: 44_100,
            samples,
        };
        assert_eq!(detect_key(&buf(vec![0.0; 44_100 * 2 * 5])), None);
        assert_eq!(detect_key(&buf(vec![])), None);
        assert_eq!(detect_key(&progression(&C_MAJOR, 0.0, 0, 44_100)), None);
        let mut seed = 1u32;
        let noise = (0..44_100 * 20)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                [v, v]
            })
            .collect();
        assert_eq!(detect_key(&buf(noise)), None);
    }
}
