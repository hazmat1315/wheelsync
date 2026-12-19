//! Offline track analysis: tempo + beat phase, and waveform summaries.
//! Key detection lives in [`crate::key`].

use crate::decode::AudioBuffer;
use wheelsync_core::WaveBin;

/// Result of tempo analysis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatInfo {
    pub bpm: f32,
    /// Time of a beat-grid line (the first beat), seconds; grid = offset + k·60/bpm.
    pub beat_offset_s: f64,
}

const HOP: usize = 256;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 200.0;
const MAX_ANALYSIS_SECONDS: f64 = 240.0;

/// Onset-strength envelope: half-wave-rectified difference of log energy per hop.
fn onset_envelope(buf: &AudioBuffer) -> Vec<f32> {
    let max_frames = (MAX_ANALYSIS_SECONDS * buf.sample_rate as f64) as usize;
    let frames = buf.frames().min(max_frames);
    let hops = frames / HOP;
    let mut energy = Vec::with_capacity(hops);
    for h in 0..hops {
        let s = &buf.samples[h * HOP * 2..(h + 1) * HOP * 2];
        let e: f32 = s
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| {
                let m = 0.5 * (f[0] + f[1]);
                m * m
            })
            .sum();
        energy.push((1.0 + 1000.0 * e / HOP as f32).ln());
    }
    let mut onset = vec![0.0f32; hops];
    for i in 1..hops {
        onset[i] = (energy[i] - energy[i - 1]).max(0.0);
    }
    onset
}

/// Linear interpolation into the onset envelope.
fn sample_at(o: &[f32], pos: f64) -> f32 {
    let i = pos.floor() as usize;
    let f = (pos - i as f64) as f32;
    match (o.get(i), o.get(i + 1)) {
        (Some(a), Some(b)) => a + (b - a) * f,
        (Some(a), None) => *a,
        _ => 0.0,
    }
}

/// Comb score: best over phase of the mean onset strength at grid positions of `period`
/// hops. Returns (score, best phase in hops).
fn comb_score(o: &[f32], period: f64) -> (f32, f64) {
    let mut best = (f32::MIN, 0.0);
    let steps = (period.ceil() as usize).max(1) * 2;
    for p in 0..steps {
        let phase = p as f64 * period / steps as f64;
        let (mut sum, mut n) = (0.0f32, 0u32);
        let mut t = phase;
        while t < o.len() as f64 {
            // Max of a ±1 hop window tolerates small timing jitter.
            sum += sample_at(o, t)
                .max(sample_at(o, (t - 1.0).max(0.0)))
                .max(sample_at(o, t + 1.0));
            n += 1;
            t += period;
        }
        if n > 0 && sum / n as f32 > best.0 {
            best = (sum / n as f32, phase);
        }
    }
    best
}

/// Estimate tempo and beat phase. Returns `None` for silence / too-short input.
///
/// Method: autocorrelation of the onset envelope over 60–200 BPM lags, weighted by a
/// log-normal tempo prior centred on 125 BPM (reduces half/double-time errors), then
/// refined to ±0.02 BPM with a long comb filter which also yields the beat phase.
pub fn estimate_beats(buf: &AudioBuffer) -> Option<BeatInfo> {
    let mut o = onset_envelope(buf);
    let hop_s = HOP as f64 / buf.sample_rate as f64;
    let min_lag = (60.0 / (MAX_BPM * hop_s)).floor() as usize;
    let max_lag = (60.0 / (MIN_BPM * hop_s)).ceil() as usize;
    if o.len() < max_lag * 4 {
        return None;
    }
    let mean = o.iter().sum::<f32>() / o.len() as f32;
    if mean <= 1e-6 {
        return None;
    }
    let centered: Vec<f32> = o.iter().map(|x| x - mean).collect();

    let acf = |lag: usize| -> f32 {
        let n = centered.len() - lag;
        centered[..n]
            .iter()
            .zip(&centered[lag..])
            .map(|(a, b)| a * b)
            .sum::<f32>()
            / n as f32
    };
    let lag_to_bpm = |lag: f64| 60.0 / (lag * hop_s);
    let mut best_lag = 0;
    let mut best_score = f32::MIN;
    for lag in min_lag..=max_lag {
        let bpm = lag_to_bpm(lag as f64);
        let octaves = (bpm / 125.0).log2();
        let prior = (-0.5 * (octaves / 0.6).powi(2)).exp() as f32;
        let score = acf(lag) * prior;
        if score > best_score {
            best_score = score;
            best_lag = lag;
        }
    }
    if best_score <= 0.0 {
        return None;
    }
    // Coarse BPM from the integer lag, then fine comb search around it.
    let coarse = lag_to_bpm(best_lag as f64);
    for x in o.iter_mut() {
        *x = x.max(0.0);
    }
    let mut best = (f32::MIN, coarse, 0.0);
    let mut bpm = coarse * 0.97;
    while bpm <= coarse * 1.03 {
        let period = 60.0 / (bpm * hop_s);
        let (score, phase) = comb_score(&o, period);
        if score > best.0 {
            best = (score, bpm, phase);
        }
        bpm += 0.02;
    }
    let (_, bpm, phase_hops) = best;
    // An onset at hop i reflects energy rising during hop i; its time is ~ i·hop.
    Some(BeatInfo {
        bpm: (bpm * 100.0).round() as f32 / 100.0,
        beat_offset_s: phase_hops * hop_s,
    })
}

/// Detail-waveform resolution in source frames per bin (≈172 bins/s at 44.1 kHz).
pub const DETAIL_SAMPLES_PER_BIN: u32 = 256;
/// Target overview width.
pub const OVERVIEW_BINS: usize = 2048;

/// Waveform summary at a fixed resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct Waveform {
    pub samples_per_bin: u32,
    pub bins: Vec<WaveBin>,
}

fn to_u8(v: f32) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Detail waveform: per bin the peak |amplitude| and the RMS of low (<200 Hz),
/// mid and high (>4 kHz) bands, split with one-pole filters.
pub fn detail_waveform(buf: &AudioBuffer) -> Waveform {
    let spp = DETAIL_SAMPLES_PER_BIN as usize;
    let sr = buf.sample_rate as f32;
    let a_low = 1.0 - (-2.0 * std::f32::consts::PI * 200.0 / sr).exp();
    let a_high = 1.0 - (-2.0 * std::f32::consts::PI * 4000.0 / sr).exp();
    let (mut lp_low, mut lp_high) = (0.0f32, 0.0f32);
    let mut bins = Vec::with_capacity(buf.frames() / spp + 1);
    for chunk in buf.samples.chunks(spp * 2) {
        let (mut peak, mut el, mut em, mut eh) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let n = (chunk.len() / 2).max(1) as f32;
        for f in chunk.as_chunks::<2>().0 {
            let x = 0.5 * (f[0] + f[1]);
            peak = peak.max(f[0].abs()).max(f[1].abs());
            lp_low += a_low * (x - lp_low);
            lp_high += a_high * (x - lp_high);
            let low = lp_low;
            let high = x - lp_high;
            let mid = x - low - high;
            el += low * low;
            em += mid * mid;
            eh += high * high;
        }
        let rms = |e: f32| (e / n).sqrt() * std::f32::consts::SQRT_2;
        bins.push(WaveBin {
            peak: to_u8(peak),
            low: to_u8(rms(el)),
            mid: to_u8(rms(em)),
            high: to_u8(rms(eh)),
        });
    }
    Waveform {
        samples_per_bin: DETAIL_SAMPLES_PER_BIN,
        bins,
    }
}

/// Overview: reduce the detail waveform to at most [`OVERVIEW_BINS`] columns. `peak` is
/// max-held (it is a sample peak); the bands are averaged as power (RMS over the group), so
/// the overview keeps the track's loudness structure. Max-holding band RMS over ~150 ms
/// groups catches a kick in every group and flattens a dance track to a solid bar.
pub fn overview_waveform(detail: &Waveform) -> Waveform {
    let group = detail.bins.len().div_ceil(OVERVIEW_BINS).max(1);
    let rms = |c: &[WaveBin], f: fn(&WaveBin) -> u8| -> u8 {
        let e: f32 = c.iter().map(|b| (f(b) as f32).powi(2)).sum();
        (e / c.len().max(1) as f32).sqrt().round().clamp(0.0, 255.0) as u8
    };
    let bins = detail
        .bins
        .chunks(group)
        .map(|c| WaveBin {
            peak: c.iter().map(|b| b.peak).max().unwrap_or(0),
            low: rms(c, |b| b.low),
            mid: rms(c, |b| b.mid),
            high: rms(c, |b| b.high),
        })
        .collect();
    Waveform {
        samples_per_bin: detail.samples_per_bin * group as u32,
        bins,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Synthetic kick/click track: decaying 60 Hz + noise burst on every beat.
    pub fn click_track(bpm: f64, offset_s: f64, seconds: f64, sr: u32) -> AudioBuffer {
        let frames = (seconds * sr as f64) as usize;
        let mut samples = vec![0.0f32; frames * 2];
        let beat = 60.0 / bpm;
        let mut seed = 0x1234_5678u32;
        let mut t = offset_s;
        while t < seconds {
            let start = (t * sr as f64) as usize;
            for i in 0..(sr as usize / 20) {
                let idx = start + i;
                if idx >= frames {
                    break;
                }
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                let env = (-(i as f32) / (sr as f32 * 0.01)).exp();
                let v = env
                    * (0.6 * (2.0 * std::f32::consts::PI * 60.0 * i as f32 / sr as f32).sin()
                        + 0.4 * noise);
                samples[idx * 2] += v;
                samples[idx * 2 + 1] += v;
            }
            t += beat;
        }
        AudioBuffer {
            sample_rate: sr,
            samples,
        }
    }

    fn phase_error(offset: f64, expected: f64, bpm: f64) -> f64 {
        let beat = 60.0 / bpm;
        let d = (offset - expected).rem_euclid(beat);
        d.min(beat - d)
    }

    #[test]
    fn detects_128_bpm_and_phase() {
        let buf = click_track(128.0, 0.25, 30.0, 44_100);
        let b = estimate_beats(&buf).unwrap();
        assert!((b.bpm - 128.0).abs() < 0.1, "bpm {}", b.bpm);
        assert!(
            phase_error(b.beat_offset_s, 0.25, 128.0) < 0.015,
            "offset {}",
            b.beat_offset_s
        );
    }

    #[test]
    fn detects_other_tempos() {
        for (bpm, sr) in [(100.0, 48_000), (140.0, 44_100), (122.5, 44_100)] {
            let buf = click_track(bpm, 0.1, 30.0, sr);
            let b = estimate_beats(&buf).unwrap();
            assert!(
                (b.bpm as f64 - bpm).abs() < 0.15,
                "expected {bpm}, got {}",
                b.bpm
            );
        }
    }

    #[test]
    fn silence_has_no_tempo() {
        let buf = AudioBuffer {
            sample_rate: 44_100,
            samples: vec![0.0; 44_100 * 2 * 20],
        };
        assert!(estimate_beats(&buf).is_none());
        let short = AudioBuffer {
            sample_rate: 44_100,
            samples: vec![0.1; 1000],
        };
        assert!(estimate_beats(&short).is_none());
    }

    #[test]
    fn waveform_bands_respond_to_frequency() {
        let sr = 44_100;
        let tone = |f: f32| AudioBuffer {
            sample_rate: sr,
            samples: (0..sr)
                .flat_map(|i| {
                    let v = (2.0 * std::f32::consts::PI * f * i as f32 / sr as f32).sin() * 0.8;
                    [v, v]
                })
                .collect(),
        };
        let lo = detail_waveform(&tone(50.0));
        let hi = detail_waveform(&tone(10_000.0));
        let mid_bin = lo.bins.len() / 2;
        assert!(
            lo.bins[mid_bin].low > 150 && lo.bins[mid_bin].high < 20,
            "{:?}",
            lo.bins[mid_bin]
        );
        // One-pole splits are gentle, so a 10 kHz tone leaks into "mid"; it must still
        // dominate the high band and be absent from the low band.
        let h = hi.bins[mid_bin];
        assert!(h.high > 100 && h.high > h.mid && h.low < 20, "{h:?}");
        assert!(lo.bins[mid_bin].peak >= 200);
        assert_eq!(lo.bins.len(), (sr as usize).div_ceil(256));
        let ov = overview_waveform(&lo);
        assert!(ov.bins.len() <= OVERVIEW_BINS);
        assert_eq!(ov.samples_per_bin, 256);
        let long = Waveform {
            samples_per_bin: 256,
            bins: vec![WaveBin::default(); 10_000],
        };
        let ov = overview_waveform(&long);
        assert_eq!(ov.bins.len(), 2000);
        assert_eq!(ov.samples_per_bin, 256 * 5);
    }

    #[test]
    fn overview_averages_band_power_and_holds_peaks() {
        let loud = WaveBin {
            peak: 250,
            low: 200,
            mid: 0,
            high: 0,
        };
        let quiet = WaveBin {
            peak: 10,
            low: 0,
            mid: 0,
            high: 0,
        };
        // 5 bins per overview bin: one "kick" and four gaps.
        let mut bins = Vec::new();
        for _ in 0..2048 {
            bins.extend([loud, quiet, quiet, quiet, quiet]);
        }
        let ov = overview_waveform(&Waveform {
            samples_per_bin: 256,
            bins,
        });
        let b = ov.bins[7];
        assert_eq!(b.peak, 250);
        // RMS of [200, 0, 0, 0, 0] = 200/√5 ≈ 89, not the max-held 200.
        assert_eq!(b.low, 89);
    }
}
