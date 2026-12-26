//! Offline track analysis: tempo + beat phase, and waveform summaries.
//! Key detection lives in [`crate::key`].
//!
//! Analysis windows: a whole-track tempo estimate looks at the first
//! [`MAX_ANALYSIS_SECONDS`] (a constant grid is assumed, so more audio costs time without
//! changing the answer). Anything longer — an hour-long practice recording — is analysed
//! **per region** ([`estimate_beats_in`], [`estimate_beats_chunked`], [`spectral_flux`],
//! [`band_energy_db`]): each call only touches the frames of its region, so the cap
//! bounds the cost of one window, never where in the buffer it may be.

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
/// Longest window one tempo estimate looks at, seconds.
pub const MAX_ANALYSIS_SECONDS: f64 = 240.0;

/// Frames `[start, end)` of `buf` for a region in seconds (clamped to the buffer).
fn frame_range(buf: &AudioBuffer, start_s: f64, end_s: f64) -> (usize, usize) {
    let sr = buf.sample_rate as f64;
    let clamp = |t: f64| ((t.max(0.0) * sr) as usize).min(buf.frames());
    let (a, b) = (clamp(start_s), clamp(end_s));
    (a, b.max(a))
}

/// Onset-strength envelope of frames `[start, end)`: half-wave-rectified difference of
/// log energy per hop. Hop `i` starts at frame `start + i·HOP`.
fn onset_envelope(buf: &AudioBuffer, start: usize, end: usize) -> Vec<f32> {
    let hops = end.saturating_sub(start) / HOP;
    let mut energy = Vec::with_capacity(hops);
    for h in 0..hops {
        let at = (start + h * HOP) * 2;
        let s = &buf.samples[at..at + HOP * 2];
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
    estimate_beats_in(buf, 0.0, MAX_ANALYSIS_SECONDS)
}

/// [`estimate_beats`] over the region `[start_s, end_s)` of `buf` (at most
/// [`MAX_ANALYSIS_SECONDS`] of it, from `start_s`), anywhere in a buffer of any length.
/// `beat_offset_s` is in buffer time (a grid line at or after `start_s`).
pub fn estimate_beats_in(buf: &AudioBuffer, start_s: f64, end_s: f64) -> Option<BeatInfo> {
    let end_s = end_s.min(start_s + MAX_ANALYSIS_SECONDS);
    let (start, end) = frame_range(buf, start_s, end_s);
    let b = estimate_from_envelope(onset_envelope(buf, start, end), buf.sample_rate)?;
    Some(BeatInfo {
        beat_offset_s: b.beat_offset_s + start as f64 / buf.sample_rate as f64,
        ..b
    })
}

/// Per-region beat grids over a long stretch: `[start_s, end_s)` cut into windows of
/// `chunk_s` (≤ [`MAX_ANALYSIS_SECONDS`]; a short remainder joins the last window), each
/// estimated on its own. Returns
/// `(window start s, grid)` for the windows that have a tempo. This is how tempo is
/// followed through a recording far longer than one analysis window.
pub fn estimate_beats_chunked(
    buf: &AudioBuffer,
    start_s: f64,
    end_s: f64,
    chunk_s: f64,
) -> Vec<(f64, BeatInfo)> {
    let chunk = chunk_s.clamp(5.0, MAX_ANALYSIS_SECONDS);
    let end_s = end_s.min(buf.duration_s());
    let mut out = Vec::new();
    let mut t = start_s.max(0.0);
    while t + 2.0 < end_s {
        let to = if end_s - t < 1.5 * chunk {
            end_s
        } else {
            t + chunk
        };
        if let Some(b) = estimate_beats_in(buf, t, to) {
            out.push((t, b));
        }
        t = to;
    }
    out
}

fn estimate_from_envelope(mut o: Vec<f32>, sample_rate: u32) -> Option<BeatInfo> {
    let hop_s = HOP as f64 / sample_rate as f64;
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

/// FFT size of [`spectral_flux`] and [`band_energy_db`] (≈ 21 ms at 48 kHz).
pub const FLUX_FFT: usize = 1024;
/// Hop of [`spectral_flux`], frames.
pub const FLUX_HOP: usize = 256;
/// Log compression of magnitudes before differencing (`ln(1 + γ|X|)`).
const FLUX_GAMMA: f32 = 100.0;

/// An onset-strength envelope over a region of a buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct OnsetEnvelope {
    /// Buffer time of value 0, seconds (the centre of its analysis window).
    pub start_s: f64,
    pub hop_s: f64,
    pub values: Vec<f32>,
}

impl OnsetEnvelope {
    /// Envelope value at buffer time `t_s` (linear interpolation; 0 outside).
    pub fn at(&self, t_s: f64) -> f32 {
        let pos = (t_s - self.start_s) / self.hop_s;
        if pos < 0.0 {
            return 0.0;
        }
        sample_at(&self.values, pos)
    }

    /// Largest value within ±`radius_s` of `t_s`.
    pub fn max_near(&self, t_s: f64, radius_s: f64) -> f32 {
        let a = ((t_s - radius_s - self.start_s) / self.hop_s)
            .floor()
            .max(0.0) as usize;
        let b = ((t_s + radius_s - self.start_s) / self.hop_s)
            .ceil()
            .max(0.0) as usize;
        self.values
            .get(a..=b.min(self.values.len().saturating_sub(1)))
            .map_or(0.0, |s| s.iter().copied().fold(0.0, f32::max))
    }

    pub fn mean(&self) -> f32 {
        self.values.iter().sum::<f32>() / self.values.len().max(1) as f32
    }
}

fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
        .collect()
}

/// Magnitude spectra of mono frames of a region, one per hop, each handed to `f` with
/// the buffer time of the frame centre. Only the region's frames are read.
fn spectra(
    buf: &AudioBuffer,
    start_s: f64,
    end_s: f64,
    hop: usize,
    mut f: impl FnMut(f64, &[f32]),
) {
    use rustfft::{FftPlanner, num_complex::Complex};
    let (start, end) = frame_range(buf, start_s, end_s);
    if end < start + FLUX_FFT {
        return;
    }
    let fft = FftPlanner::<f32>::new().plan_fft_forward(FLUX_FFT);
    let window = hann(FLUX_FFT);
    let mut x = vec![Complex::new(0.0f32, 0.0); FLUX_FFT];
    let mut scratch = vec![Complex::new(0.0f32, 0.0); fft.get_inplace_scratch_len()];
    let mut mag = vec![0.0f32; FLUX_FFT / 2 + 1];
    let sr = buf.sample_rate as f64;
    let mut at = start;
    while at + FLUX_FFT <= end {
        for (i, c) in x.iter_mut().enumerate() {
            let fr = (at + i) * 2;
            *c = Complex::new(
                0.5 * (buf.samples[fr] + buf.samples[fr + 1]) * window[i],
                0.0,
            );
        }
        fft.process_with_scratch(&mut x, &mut scratch);
        for (m, c) in mag.iter_mut().zip(&x) {
            *m = c.norm();
        }
        f((at + FLUX_FFT / 2) as f64 / sr, &mag);
        at += hop;
    }
}

/// Spectral-flux onset envelope of a region (the onset-strength feature of Ellis 2007 /
/// librosa `onset_strength`): per hop, the mean over frequency bins of the half-wave
/// rectified increase of log-compressed magnitude since the previous hop. Peaks sit on
/// note and drum onsets; unlike the energy envelope used for the track tempo it also sees
/// onsets that don't raise the overall level (a hi-hat over a held bass). Works on any
/// region of any buffer; cost is linear in the region length.
pub fn spectral_flux(buf: &AudioBuffer, start_s: f64, end_s: f64) -> OnsetEnvelope {
    let mut values = Vec::new();
    let mut first = None;
    let mut prev: Vec<f32> = Vec::new();
    spectra(buf, start_s, end_s, FLUX_HOP, |t, mag| {
        let logm: Vec<f32> = mag.iter().map(|m| (1.0 + FLUX_GAMMA * m).ln()).collect();
        if prev.is_empty() {
            first = Some(t);
            values.push(0.0);
        } else {
            let rise: f32 = logm.iter().zip(&prev).map(|(a, b)| (a - b).max(0.0)).sum();
            values.push(rise / logm.len() as f32);
        }
        prev = logm;
    });
    OnsetEnvelope {
        start_s: first.unwrap_or(start_s),
        hop_s: FLUX_HOP as f64 / buf.sample_rate.max(1) as f64,
        values,
    }
}

/// Mean power between `lo_hz` and `hi_hz` over a region, in dB relative to a full-scale
/// sine's total power (so a 0 dBFS sine inside the band reads ≈ 0 dB). `-120` for silence
/// or a region shorter than one FFT. Used for band-level checks such as two bass lines
/// playing at once ("sub-bass collision"), not for fine EQ advice.
pub fn band_energy_db(buf: &AudioBuffer, start_s: f64, end_s: f64, lo_hz: f64, hi_hz: f64) -> f32 {
    let bin_hz = buf.sample_rate as f64 / FLUX_FFT as f64;
    let lo = (lo_hz / bin_hz).ceil().max(1.0) as usize;
    let hi = ((hi_hz / bin_hz).floor() as usize).min(FLUX_FFT / 2);
    let (mut sum, mut n) = (0.0f64, 0usize);
    spectra(buf, start_s, end_s, FLUX_FFT / 2, |_, mag| {
        sum += mag[lo..=hi.max(lo)]
            .iter()
            .map(|m| (*m as f64).powi(2))
            .sum::<f64>();
        n += 1;
    });
    if n == 0 || sum <= 0.0 {
        return -120.0;
    }
    // A full-scale sine with a Hann window: peak bin |X| ≈ N/4, ~1.5 bins of energy.
    let reference = (FLUX_FFT as f64 / 4.0).powi(2) * 1.5;
    (10.0 * (sum / n as f64 / reference).log10()).max(-120.0) as f32
}

/// RMS window of the onset scan behind [`start_position`], seconds.
const START_WINDOW_S: f64 = 0.01;
/// An onset is the first window within this many dB of the loudest window.
const START_REL_DB: f32 = -20.0;
/// ...and never quieter than this (dBFS), so a near-silent file doesn't count noise.
const START_ABS_DB: f32 = -50.0;
/// A grid line this far before the detected onset still counts as "at" it: the onset is
/// found on a window grid and the beat phase has a few ms of error.
const START_TOLERANCE_S: f64 = 0.05;

fn db_to_amp(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Time of the first significant onset, seconds: the start of the first 10 ms window whose
/// RMS is within 20 dB of the loudest window (scanning at most the first
/// [`MAX_ANALYSIS_SECONDS`]) and above −50 dBFS. Lead-in silence, hiss and quiet intro
/// noise are skipped. `None` if nothing qualifies (silence).
pub fn first_onset_s(buf: &AudioBuffer) -> Option<f64> {
    let win = ((START_WINDOW_S * buf.sample_rate as f64) as usize).max(1);
    let max_frames = (MAX_ANALYSIS_SECONDS * buf.sample_rate as f64) as usize;
    let frames = buf.frames().min(max_frames);
    let rms: Vec<f32> = buf.samples[..frames * 2]
        .chunks(win * 2)
        .map(|c| {
            let n = (c.len() / 2).max(1) as f32;
            let e: f32 = c
                .as_chunks::<2>()
                .0
                .iter()
                .map(|f| {
                    let m = 0.5 * (f[0] + f[1]);
                    m * m
                })
                .sum();
            (e / n).sqrt()
        })
        .collect();
    let loudest = rms.iter().copied().fold(0.0f32, f32::max);
    let threshold = (loudest * db_to_amp(START_REL_DB)).max(db_to_amp(START_ABS_DB));
    let i = rms.iter().position(|r| *r >= threshold)?;
    Some((i * win) as f64 / buf.sample_rate as f64)
}

/// The first grid line (`offset + k·60/bpm`, k any integer) at or after `onset_s`, allowing
/// [`START_TOLERANCE_S`] of slack, and never before 0.
pub fn grid_start(onset_s: f64, bpm: f32, beat_offset_s: f64) -> f64 {
    let beat = 60.0 / bpm as f64;
    let tol = START_TOLERANCE_S.min(beat / 4.0);
    let k = ((onset_s - tol - beat_offset_s) / beat).ceil();
    let t = beat_offset_s + k * beat;
    if t < 0.0 { t + beat } else { t }
}

/// Where the music starts, seconds: the first beat-grid line at or after the first
/// significant onset ([`first_onset_s`]). Without a usable grid, the onset itself; for
/// silence, 0. Never past the end of the audio.
pub fn start_position(buf: &AudioBuffer, bpm: Option<f32>, beat_offset_s: f64) -> f64 {
    let Some(onset) = first_onset_s(buf) else {
        return 0.0;
    };
    let start = match bpm.filter(|b| b.is_finite() && *b > 0.0) {
        Some(bpm) if beat_offset_s.is_finite() => grid_start(onset, bpm, beat_offset_s),
        _ => onset,
    };
    start.clamp(0.0, buf.duration_s())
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
    fn regions_past_the_old_240_s_cap_are_analysed() {
        // 250 s at 120 BPM, then 30 s at 128 BPM: the second tempo lives entirely past
        // MAX_ANALYSIS_SECONDS from the start of the buffer.
        let sr = 16_000;
        let mut buf = click_track(120.0, 0.1, 250.0, sr);
        let tail = click_track(128.0, 0.2, 30.0, sr);
        buf.samples.extend_from_slice(&tail.samples);
        let whole = estimate_beats(&buf).unwrap();
        assert!((whole.bpm - 120.0).abs() < 0.15, "{}", whole.bpm);
        let late = estimate_beats_in(&buf, 250.0, 280.0).unwrap();
        assert!((late.bpm - 128.0).abs() < 0.15, "{}", late.bpm);
        // Offset is in buffer time: a grid line on the late kicks (250.2 + k·60/128).
        assert!(late.beat_offset_s >= 250.0);
        // 16 kHz → 16 ms hops: phase is resolved to about a hop and a half.
        assert!(
            phase_error(late.beat_offset_s, 250.2, 128.0) < 0.025,
            "{}",
            late.beat_offset_s
        );
        let chunks = estimate_beats_chunked(&buf, 200.0, 280.0, 25.0);
        let bpms: Vec<f32> = chunks.iter().map(|(_, b)| b.bpm).collect();
        // 200–225, 225–250, then 250–280 (the 5 s remainder joins the last window).
        assert_eq!(chunks.len(), 3, "{bpms:?}");
        assert_eq!(chunks[2].0, 250.0);
        assert!(
            (bpms[0] - 120.0).abs() < 0.2 && (bpms[2] - 128.0).abs() < 0.2,
            "{bpms:?}"
        );
    }

    #[test]
    fn spectral_flux_peaks_on_onsets_and_band_energy_finds_bass() {
        let sr = 44_100;
        let buf = click_track(120.0, 0.5, 10.0, sr);
        let env = spectral_flux(&buf, 2.0, 8.0);
        assert!((env.hop_s - 256.0 / 44_100.0).abs() < 1e-12);
        // On-beat (every 0.5 s from 0.5) vs half a beat later.
        let on: f32 = (5..15).map(|k| env.max_near(0.5 * k as f64, 0.02)).sum();
        let off: f32 = (5..15)
            .map(|k| env.max_near(0.5 * k as f64 + 0.25, 0.02))
            .sum();
        assert!(on > 10.0 * off.max(1e-6), "on {on} off {off}");
        assert!(env.start_s >= 2.0 && env.start_s < 2.02);
        // A 60 Hz tone is in the sub band, not above 1 kHz.
        let tone = AudioBuffer {
            sample_rate: sr,
            samples: (0..sr * 2)
                .flat_map(|i| {
                    let v = 0.5 * (2.0 * std::f32::consts::PI * 60.0 * i as f32 / sr as f32).sin();
                    [v, v]
                })
                .collect(),
        };
        let sub = band_energy_db(&tone, 0.0, 2.0, 20.0, 120.0);
        let high = band_energy_db(&tone, 0.0, 2.0, 1000.0, 8000.0);
        assert!((sub - (-6.0)).abs() < 1.5, "sub {sub}");
        assert!(high < sub - 50.0, "high {high}");
        assert_eq!(band_energy_db(&tone, 0.0, 0.001, 20.0, 120.0), -120.0);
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

    /// `lead_s` of quiet hiss (−45 dBFS), then kicks at `bpm` from `lead_s` on, with a
    /// sustained pad joining after four beats ("the music").
    pub fn late_start_track(bpm: f64, lead_s: f64, seconds: f64, sr: u32) -> AudioBuffer {
        let mut buf = click_track(bpm, lead_s, seconds, sr);
        let hiss = db_to_amp(-45.0) * 3f32.sqrt(); // uniform noise RMS = amp/√3
        let music_at = lead_s + 4.0 * 60.0 / bpm;
        let mut seed = 0x9e37_79b9u32;
        for (i, f) in buf.samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let t = i as f64 / sr as f64;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 2.0 * hiss;
            let pad = if t >= music_at {
                0.1 * (2.0 * std::f64::consts::PI * 220.0 * t).sin() as f32
            } else {
                0.0
            };
            f[0] += noise + pad;
            f[1] += noise + pad;
        }
        buf
    }

    #[test]
    fn start_lands_on_the_first_downbeat_not_zero() {
        for (bpm, lead) in [(128.0, 3.0), (100.0, 7.3), (140.0, 1.234)] {
            let buf = late_start_track(bpm, lead, 30.0, 44_100);
            let b = estimate_beats(&buf).unwrap();
            assert!((b.bpm as f64 - bpm).abs() < 0.15, "bpm {}", b.bpm);
            let onset = first_onset_s(&buf).unwrap();
            assert!((onset - lead).abs() < 0.011, "onset {onset} vs {lead}");
            let start = start_position(&buf, Some(b.bpm), b.beat_offset_s);
            assert!(
                (start - lead).abs() < 0.015,
                "start {start} vs first kick {lead}"
            );
            // It is a grid line.
            let beats = (start - b.beat_offset_s) * b.bpm as f64 / 60.0;
            assert!((beats - beats.round()).abs() < 1e-6);
        }
    }

    #[test]
    fn start_without_a_grid_is_the_onset_and_silence_starts_at_zero() {
        let buf = late_start_track(120.0, 2.5, 10.0, 48_000);
        let onset = first_onset_s(&buf).unwrap();
        assert_eq!(start_position(&buf, None, 0.0), onset);
        assert!((onset - 2.5).abs() < 0.011, "{onset}");
        // An implausible grid is ignored too.
        assert_eq!(start_position(&buf, Some(0.0), 0.0), onset);
        assert_eq!(start_position(&buf, Some(120.0), f64::NAN), onset);

        let silence = AudioBuffer {
            sample_rate: 44_100,
            samples: vec![0.0; 44_100 * 2 * 5],
        };
        assert_eq!(first_onset_s(&silence), None);
        assert_eq!(start_position(&silence, Some(120.0), 0.25), 0.0);
        let empty = AudioBuffer {
            sample_rate: 44_100,
            samples: vec![],
        };
        assert_eq!(start_position(&empty, None, 0.0), 0.0);
        // Music from the first sample starts at 0.
        let buf = click_track(128.0, 0.0, 10.0, 44_100);
        assert_eq!(start_position(&buf, Some(128.0), 0.0), 0.0);
    }

    #[test]
    fn grid_start_picks_the_first_line_at_or_after_the_onset() {
        // 120 BPM: lines every 0.5 s at 0.1 + k·0.5.
        assert_eq!(grid_start(2.0, 120.0, 0.1), 2.1);
        assert_eq!(grid_start(2.1, 120.0, 0.1), 2.1);
        // A line just before the onset (within the tolerance) is the start.
        assert!((grid_start(2.13, 120.0, 0.1) - 2.1).abs() < 1e-9);
        assert!((grid_start(2.2, 120.0, 0.1) - 2.6).abs() < 1e-9);
        // Grid offsets past the onset or negative still give the nearest line ≥ 0.
        assert!((grid_start(0.0, 120.0, 10.3) - 0.3).abs() < 1e-9);
        assert!((grid_start(0.0, 120.0, -0.2) - 0.3).abs() < 1e-9);
        assert!(grid_start(0.01, 120.0, 0.0) >= 0.0);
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
