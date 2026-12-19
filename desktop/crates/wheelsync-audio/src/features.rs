//! Offline per-track features for the Auto-DJ: meter / downbeat estimation over the stored
//! beat grid, and an energy profile. Pure functions of the decoded audio and the grid.
//!
//! ## Meter and downbeat
//!
//! 1. Per hop (~5.8 ms at 44.1 kHz) the mono signal is split into low (< 200 Hz), mid and
//!    high (> 4 kHz) bands with one-pole filters (the same split the waveforms use).
//! 2. Per grid beat an **accent strength** is taken: the largest rise of low-band log energy
//!    near the beat (kick / bass entries), the largest rise of full-band log energy (any
//!    hit), and the timbral change from the previous beat (band-energy vector distance;
//!    chord and bass-note changes cluster on bar lines). Each is normalised by its mean
//!    and they are summed (weights 1 : 0.6 : 0.6).
//! 3. For each bar length B ∈ {4, 3, 6} and phase p < B the **accent contrast** is
//!    `(mean strength of beats ≡ p mod B − mean of the others) / std`. This is the
//!    autocorrelation of the strength sequence folded at lag B, read per phase.
//! 4. 4/4 wins unless 3/4 is clearly stronger (×1.25 and +0.3); 6 (6/8 on an eighth-note
//!    grid) only beats 3 by ×1.15 + 0.1. A small bonus (+0.15) goes to the phase of the
//!    beat the music starts on (tracks nearly always start on bar 1). If the best contrast
//!    is under [`MIN_CONFIDENCE`], the result is 4/4 with bar 1 where the music starts.
//!
//! Limits: four-on-the-floor tracks with no bar-level accent (identical kicks, no bass or
//! chord changes on bar lines) can't be phased from the audio, so they fall back to the
//! music-start rule, which is right for nearly all DJ edits but wrong for tracks that
//! start on a pickup. Meter changes within a track and tempo drift aren't modelled (the
//! grid is constant-tempo). 2/4 and 4/4 are not told apart (both count as 4).
//!
//! ## Energy profile
//!
//! The track is cut into sections (8 bars on the grid, else 15 s). Per section: RMS
//! loudness, a three-band log-frequency centroid ("brightness") and onset density
//! (full-band onset peaks per second). Section energy is
//! `0.55·loudness + 0.25·brightness + 0.20·density` (loudness −30…−6 dBFS → 0…1, density
//! 0…8 /s → 0…1). The track's energy is the 75th percentile over sections, so intros,
//! breakdowns and outros don't drag it down. Loudness, centroid, onset rate and the
//! low/mid/high shape are averaged over the "body" (sections within 10 dB of the loudest).
//!
//! Limits: still not perceived energy. Mastering loudness carries the most weight; three
//! bands can't see vocals or harmonic tension; onset density counts hits, not groove.

use crate::decode::{AudioBuffer, DecodeError, decode_file};
use crate::engine::AnalysisSource;
use std::path::Path;
use wheelsync_core::{EnergyProfile, Meter, MusicalKey, TrackAnalysis, TrackFeatures};

/// Analysis hop, frames.
const HOP: usize = 256;
/// At most this much audio is analysed (long mixes: the first 10 minutes).
const MAX_SECONDS: f64 = 600.0;
/// Below this accent contrast the downbeat phase is taken from where the music starts.
pub const MIN_CONFIDENCE: f32 = 0.3;
/// Fewer beats than this and the meter isn't estimated (4/4 from the start is assumed).
const MIN_BEATS: usize = 16;

/// Per-hop band energies (mean square) of the mono signal.
struct Hops {
    hop_s: f64,
    low: Vec<f32>,
    mid: Vec<f32>,
    high: Vec<f32>,
}

impl Hops {
    fn new(buf: &AudioBuffer) -> Hops {
        let sr = buf.sample_rate.max(1) as f32;
        let frames = buf
            .frames()
            .min((MAX_SECONDS * buf.sample_rate as f64) as usize);
        let n = frames / HOP;
        let a_low = 1.0 - (-2.0 * std::f32::consts::PI * 200.0 / sr).exp();
        let a_high = 1.0 - (-2.0 * std::f32::consts::PI * 4000.0 / sr).exp();
        let (mut lp_low, mut lp_high) = (0.0f32, 0.0f32);
        let (mut low, mut mid, mut high) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for h in 0..n {
            let (mut el, mut em, mut eh) = (0.0f32, 0.0f32, 0.0f32);
            for f in buf.samples[h * HOP * 2..(h + 1) * HOP * 2]
                .as_chunks::<2>()
                .0
            {
                let x = 0.5 * (f[0] + f[1]);
                lp_low += a_low * (x - lp_low);
                lp_high += a_high * (x - lp_high);
                let hi = x - lp_high;
                let mi = x - lp_low - hi;
                el += lp_low * lp_low;
                em += mi * mi;
                eh += hi * hi;
            }
            low.push(el / HOP as f32);
            mid.push(em / HOP as f32);
            high.push(eh / HOP as f32);
        }
        Hops {
            hop_s: HOP as f64 / sr as f64,
            low,
            mid,
            high,
        }
    }

    fn len(&self) -> usize {
        self.low.len()
    }

    fn all(&self, i: usize) -> f32 {
        self.low[i] + self.mid[i] + self.high[i]
    }
}

/// Half-wave-rectified rise of log energy per hop.
fn onset(e: impl Iterator<Item = f32>) -> Vec<f32> {
    let log: Vec<f32> = e.map(|v| (1.0 + 1000.0 * v).ln()).collect();
    let mut o = vec![0.0; log.len()];
    for i in 1..log.len() {
        o[i] = (log[i] - log[i - 1]).max(0.0);
    }
    o
}

fn mean(v: &[f32]) -> f32 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f32>() / v.len() as f32
    }
}

/// Divide by the mean (a feature that is flat everywhere contributes nothing).
fn normalise(v: &mut [f32]) {
    let m = mean(v);
    for x in v.iter_mut() {
        *x = if m > 1e-9 { *x / m } else { 0.0 };
    }
}

/// Accent strength per grid beat, for beats `first_k..` (absolute grid indices) that lie
/// inside the analysed audio. Returns `(first_k, strengths)`.
fn beat_strengths(h: &Hops, bpm: f64, offset_s: f64) -> (i64, Vec<f32>) {
    let beat = 60.0 / bpm;
    let first_k = (-offset_s / beat).ceil() as i64;
    let low_on = onset(h.low.iter().copied());
    let all_on = onset((0..h.len()).map(|i| h.all(i)));
    let hop_of = |t: f64| (t / h.hop_s).round() as i64;
    let (pre, post) = (hop_of(0.035).max(1), hop_of(0.07).max(1));
    let peak = |o: &[f32], c: i64| {
        let a = (c - pre).max(0) as usize;
        let b = ((c + post).max(0) as usize).min(o.len());
        o.get(a..b)
            .map_or(0.0, |s| s.iter().copied().fold(0.0, f32::max))
    };
    let (mut low, mut all, mut nov) = (vec![], vec![], vec![]);
    let mut prev: Option<[f32; 3]> = None;
    let mut k = first_k;
    loop {
        let t = offset_s + k as f64 * beat;
        let (c, end) = (hop_of(t), hop_of(t + beat));
        if end as usize > h.len() || c < 0 {
            break;
        }
        low.push(peak(&low_on, c));
        all.push(peak(&all_on, c));
        // Band shape over the beat, in log energy.
        let span = c as usize..(end as usize).max(c as usize + 1);
        let n = span.len() as f32;
        let band = |v: &[f32]| (1.0 + 1000.0 * v[span.clone()].iter().sum::<f32>() / n).ln();
        let v = [band(&h.low), band(&h.mid), band(&h.high)];
        nov.push(prev.map_or(0.0, |p| {
            p.iter().zip(&v).map(|(a, b)| (a - b).abs()).sum::<f32>()
        }));
        prev = Some(v);
        k += 1;
    }
    if !nov.is_empty() {
        nov[0] = mean(&nov[1..]); // no previous beat: neutral
    }
    normalise(&mut low);
    normalise(&mut all);
    normalise(&mut nov);
    let s = (0..low.len())
        .map(|i| low[i] + 0.6 * all[i] + 0.6 * nov[i])
        .collect();
    (first_k, s)
}

/// Accent contrast of phase `p` (absolute grid index mod `bpb`) in `s` (starting at
/// absolute index `first_k`), in standard deviations of `s`.
pub fn accent_contrast(s: &[f32], first_k: i64, bpb: u8, p: u8) -> f32 {
    let m = mean(s);
    let var = s.iter().map(|x| (x - m).powi(2)).sum::<f32>() / s.len().max(1) as f32;
    let sd = var.sqrt();
    if sd < 1e-6 {
        return 0.0;
    }
    let (mut a, mut na, mut b, mut nb) = (0.0f32, 0u32, 0.0f32, 0u32);
    for (i, x) in s.iter().enumerate() {
        if (first_k + i as i64).rem_euclid(bpb as i64) == p as i64 {
            a += x;
            na += 1;
        } else {
            b += x;
            nb += 1;
        }
    }
    if na == 0 || nb == 0 {
        return 0.0;
    }
    (a / na as f32 - b / nb as f32) / sd
}

/// Choose beats-per-bar and the downbeat phase from per-beat accent strengths.
/// `start_k`: grid index of the beat the music starts on (prior for bar 1).
/// Returns `(beats_per_bar, phase, confidence)`; phase is an absolute grid index mod bpb.
pub fn meter_from_strengths(s: &[f32], first_k: i64, start_k: Option<i64>) -> (u8, u8, f32) {
    let fallback_phase = |bpb: u8| start_k.unwrap_or(0).rem_euclid(bpb as i64) as u8;
    if s.len() < MIN_BEATS {
        return (4, fallback_phase(4), 0.0);
    }
    // Best phase per bar length: (score with prior, raw contrast, phase).
    let best = |bpb: u8| {
        (0..bpb)
            .map(|p| {
                let c = accent_contrast(s, first_k, bpb, p);
                let bonus = if start_k.is_some() && fallback_phase(bpb) == p {
                    0.15
                } else {
                    0.0
                };
                (c + bonus, c, p)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0).then(b.2.cmp(&a.2)))
            .unwrap()
    };
    let (b4, b3, b6) = (best(4), best(3), best(6));
    let mut pick = (4u8, b4);
    if b3.1 > (b4.1 * 1.25).max(b4.1 + 0.3) {
        pick = (3, b3);
        if b6.1 > b3.1 * 1.15 + 0.1 {
            pick = (6, b6);
        }
    }
    let (bpb, (_, conf, phase)) = pick;
    if conf < MIN_CONFIDENCE {
        return (4, fallback_phase(4), conf.max(0.0));
    }
    (bpb, phase, conf)
}

/// Meter over the grid `bpm` / `beat_offset_s`; `start_s` is where the music starts
/// (the stored start offset). `None` without a plausible grid.
pub fn estimate_meter(
    buf: &AudioBuffer,
    bpm: f32,
    beat_offset_s: f64,
    start_s: f64,
) -> Option<Meter> {
    if !(bpm.is_finite() && (40.0..=300.0).contains(&bpm) && beat_offset_s.is_finite()) {
        return None;
    }
    meter_from_hops(&Hops::new(buf), bpm as f64, beat_offset_s, start_s)
}

fn meter_from_hops(h: &Hops, bpm: f64, offset_s: f64, start_s: f64) -> Option<Meter> {
    let beat = 60.0 / bpm;
    let (first_k, s) = beat_strengths(h, bpm, offset_s);
    let start_k = start_s
        .is_finite()
        .then(|| ((start_s - offset_s) / beat).round() as i64);
    let (bpb, phase, confidence) = meter_from_strengths(&s, first_k, start_k);
    // The first bar line at or after the grid's first non-negative line.
    let k = first_k + (phase as i64 - first_k).rem_euclid(bpb as i64);
    Some(Meter {
        beats_per_bar: bpb,
        downbeat_offset_s: offset_s + k as f64 * beat,
        confidence,
    })
}

/// Section length when there is no grid, seconds.
const SECTION_S: f64 = 15.0;

fn energy_from_hops(h: &Hops, bpm: Option<f64>, bar_beats: u8) -> Option<EnergyProfile> {
    if h.len() == 0 {
        return None;
    }
    let section_s = bpm.map_or(SECTION_S, |b| 8.0 * bar_beats as f64 * 60.0 / b);
    let per = ((section_s / h.hop_s).round() as usize).max(1);
    // Onset peaks (full band) for density.
    let on = onset((0..h.len()).map(|i| h.all(i)));
    let m = mean(&on);
    let sd = (on.iter().map(|x| (x - m).powi(2)).sum::<f32>() / on.len() as f32).sqrt();
    let thr = m + sd;
    let min_gap = ((0.05 / h.hop_s).round() as usize).max(1);
    let mut peaks = vec![false; on.len()];
    let mut last: Option<usize> = None;
    for i in 1..on.len().saturating_sub(1) {
        if on[i] > thr
            && on[i] >= on[i - 1]
            && on[i] >= on[i + 1]
            && last.is_none_or(|l| i - l >= min_gap)
        {
            peaks[i] = true;
            last = Some(i);
        }
    }
    struct Sec {
        db: f32,
        bands: [f64; 3],
        rate: f32,
        energy: f32,
    }
    let log_f = [100f64.log10(), 1000f64.log10(), 8000f64.log10()];
    let mut secs = vec![];
    let mut start = 0;
    while start < h.len() {
        let end = (start + per).min(h.len());
        if end - start < per / 2 && !secs.is_empty() {
            break; // a short tail: not a section
        }
        let n = (end - start) as f64;
        let sum = |v: &[f32]| v[start..end].iter().map(|x| *x as f64).sum::<f64>() / n;
        let bands = [sum(&h.low), sum(&h.mid), sum(&h.high)];
        let total = bands.iter().sum::<f64>();
        let db = (10.0 * total.max(1e-12).log10()) as f32;
        let centroid = if total > 0.0 {
            let c = (bands[0] * log_f[0] + bands[1] * log_f[1] + bands[2] * log_f[2]) / total;
            ((c - log_f[0]) / (log_f[2] - log_f[0])).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let rate = peaks[start..end].iter().filter(|p| **p).count() as f32 / (n * h.hop_s) as f32;
        let loud = ((db + 30.0) / 24.0).clamp(0.0, 1.0);
        let dens = (rate / 8.0).clamp(0.0, 1.0);
        secs.push(Sec {
            db,
            bands,
            rate,
            energy: 0.55 * loud + 0.25 * centroid + 0.20 * dens,
        });
        start = end;
    }
    let loudest = secs.iter().map(|s| s.db).fold(f32::MIN, f32::max);
    if loudest < -70.0 {
        return None; // silence
    }
    let body: Vec<&Sec> = secs.iter().filter(|s| s.db >= loudest - 10.0).collect();
    let nb = body.len() as f32;
    let mut energies: Vec<f32> = secs.iter().map(|s| s.energy).collect();
    energies.sort_by(f32::total_cmp);
    let energy = energies[((energies.len() - 1) as f32 * 0.75).round() as usize];
    let lin = body
        .iter()
        .map(|s| 10f64.powf(s.db as f64 / 10.0))
        .sum::<f64>()
        / nb as f64;
    let mut bands = [0.0f64; 3];
    for s in &body {
        let t = s.bands.iter().sum::<f64>().max(1e-12);
        for (b, v) in bands.iter_mut().zip(s.bands) {
            *b += v / t;
        }
    }
    let bt = bands.iter().sum::<f64>().max(1e-12);
    let centroid = {
        let c = (bands[0] * log_f[0] + bands[1] * log_f[1] + bands[2] * log_f[2]) / bt;
        ((c - log_f[0]) / (log_f[2] - log_f[0])).clamp(0.0, 1.0) as f32
    };
    Some(EnergyProfile {
        energy: energy.clamp(0.0, 1.0),
        loudness_db: (10.0 * lin.max(1e-12).log10()) as f32,
        centroid,
        onset_rate: body.iter().map(|s| s.rate).sum::<f32>() / nb,
        bands: bands.map(|b| (b / bt) as f32),
    })
}

/// Meter (needs a grid) and energy of `buf`, analysed with `a`'s grid and start offset.
pub fn compute(buf: &AudioBuffer, a: &TrackAnalysis) -> TrackFeatures {
    let h = Hops::new(buf);
    let grid = a
        .bpm
        .filter(|b| b.is_finite() && (40.0..=300.0).contains(b))
        .filter(|_| a.beat_offset_s.is_finite());
    let meter = grid.and_then(|bpm| {
        meter_from_hops(
            &h,
            bpm as f64,
            a.beat_offset_s,
            a.start_offset_s.unwrap_or(f64::NAN),
        )
    });
    TrackFeatures {
        grid_bpm: a.bpm,
        grid_offset_s: a.beat_offset_s,
        meter,
        energy: energy_from_hops(
            &h,
            grid.map(|b| b as f64),
            meter.map_or(4, |m| m.beats_per_bar),
        ),
    }
}

/// Decode a file once and produce both the grid/key analysis (as
/// [`crate::engine::analyse_file`] does) and the features (blocking).
pub fn analyse_file_with_features(
    path: &Path,
    bpm: Option<f32>,
    key: Option<MusicalKey>,
) -> Result<(TrackAnalysis, TrackFeatures), DecodeError> {
    let audio = decode_file(path)?;
    let a = AnalysisSource::Detect { bpm, key }.resolve(&audio);
    let f = compute(&audio, &a);
    Ok((a, f))
}

/// Features of a file whose grid is already known (blocking).
pub fn features_of_file(path: &Path, a: &TrackAnalysis) -> Result<TrackFeatures, DecodeError> {
    let audio = decode_file(path)?;
    let a = AnalysisSource::Stored(*a).resolve(&audio);
    Ok(compute(&audio, &a))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 22_050;

    /// Deterministic noise in −0.5..0.5.
    struct Noise(u32);
    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 9) as f32 / (1u32 << 23) as f32 - 0.5
        }
    }

    /// A drum pattern on a grid: `accent(k)` gives (kick gain, hat gain) for grid beat k.
    fn pattern(
        bpm: f64,
        offset_s: f64,
        seconds: f64,
        accent: impl Fn(i64) -> (f32, f32),
    ) -> AudioBuffer {
        let frames = (seconds * SR as f64) as usize;
        let mut samples = vec![0.0f32; frames * 2];
        let beat = 60.0 / bpm;
        let mut noise = Noise(0x2468_ace1);
        let mut k = 0i64;
        loop {
            let t = offset_s + k as f64 * beat;
            if t >= seconds {
                break;
            }
            let (kick, hat) = accent(k);
            let start = (t * SR as f64) as usize;
            for i in 0..(SR as usize / 8) {
                let idx = start + i;
                if idx >= frames {
                    break;
                }
                let ts = i as f32 / SR as f32;
                let kick_v =
                    kick * (-ts / 0.06).exp() * (2.0 * std::f32::consts::PI * 55.0 * ts).sin();
                let n = noise.next();
                let hat_v = hat * (-ts / 0.008).exp() * n;
                let v = 0.7 * kick_v + 0.3 * hat_v;
                samples[idx * 2] += v;
                samples[idx * 2 + 1] += v;
            }
            k += 1;
        }
        AudioBuffer {
            sample_rate: SR,
            samples,
        }
    }

    fn bar_one_of(m: &Meter, bpm: f64, offset_s: f64) -> i64 {
        let beat = 60.0 / bpm;
        ((m.downbeat_offset_s - offset_s) / beat).round() as i64
    }

    #[test]
    fn four_four_kick_on_beat_one() {
        let (bpm, off) = (124.0, 0.1);
        // Kick on beat 1, hats on every beat.
        let buf = pattern(bpm, off, 40.0, |k| {
            (if k % 4 == 0 { 1.0 } else { 0.0 }, 0.5)
        });
        let m = estimate_meter(&buf, bpm as f32, off, off).unwrap();
        assert_eq!(m.beats_per_bar, 4, "{m:?}");
        assert_eq!(bar_one_of(&m, bpm, off).rem_euclid(4), 0, "{m:?}");
        assert!(m.confidence > 1.0, "{m:?}");
    }

    #[test]
    fn three_four_kick_on_beat_one() {
        let (bpm, off) = (120.0, 0.0);
        let buf = pattern(bpm, off, 40.0, |k| {
            (if k % 3 == 0 { 1.0 } else { 0.0 }, 0.5)
        });
        let m = estimate_meter(&buf, bpm as f32, off, off).unwrap();
        assert_eq!(m.beats_per_bar, 3, "{m:?}");
        assert_eq!(bar_one_of(&m, bpm, off).rem_euclid(3), 0, "{m:?}");
    }

    #[test]
    fn phase_flipped_inputs_find_the_real_bar_one() {
        // The grid's first line is beat 3 of the bar: the kick lands on grid beats 2, 6, …
        // Bar 1 must follow the kick, not grid line 0 or the music start.
        for phase in 1..4i64 {
            let (bpm, off) = (128.0, 0.25);
            let buf = pattern(bpm, off, 40.0, |k| {
                (
                    if (k - phase).rem_euclid(4) == 0 {
                        1.0
                    } else {
                        0.0
                    },
                    0.5,
                )
            });
            let m = estimate_meter(&buf, bpm as f32, off, off).unwrap();
            assert_eq!(m.beats_per_bar, 4, "phase {phase}: {m:?}");
            assert_eq!(bar_one_of(&m, bpm, off).rem_euclid(4), phase, "{m:?}");
        }
        // 3/4 flipped by one beat.
        let buf = pattern(100.0, 0.0, 45.0, |k| {
            (if (k - 1).rem_euclid(3) == 0 { 1.0 } else { 0.0 }, 0.5)
        });
        let m = estimate_meter(&buf, 100.0, 0.0, 0.0).unwrap();
        assert_eq!(
            (m.beats_per_bar, bar_one_of(&m, 100.0, 0.0).rem_euclid(3)),
            (3, 1)
        );
    }

    #[test]
    fn accented_four_on_the_floor_still_finds_bar_one() {
        // A kick on every beat, beat 1 louder (an accent rather than a lone kick).
        let buf = pattern(126.0, 0.05, 40.0, |k| {
            (if k % 4 == 2 { 1.0 } else { 0.45 }, 0.4)
        });
        let m = estimate_meter(&buf, 126.0, 0.05, 0.05).unwrap();
        assert_eq!(
            (m.beats_per_bar, bar_one_of(&m, 126.0, 0.05).rem_euclid(4)),
            (4, 2)
        );
    }

    #[test]
    fn flat_four_on_the_floor_falls_back_to_the_music_start() {
        // Identical kicks: nothing marks bar 1, so the start of the music does.
        let buf = pattern(124.0, 0.0, 40.0, |_| (1.0, 0.5));
        let beat = 60.0 / 124.0;
        let m = estimate_meter(&buf, 124.0, 0.0, 5.0 * beat).unwrap();
        assert_eq!(m.beats_per_bar, 4);
        assert!(m.confidence < MIN_CONFIDENCE, "{m:?}");
        assert_eq!(bar_one_of(&m, 124.0, 0.0).rem_euclid(4), 1);
    }

    #[test]
    fn strengths_level_maths() {
        // Accent every 4 at phase 1 (absolute indices start at 3).
        let s: Vec<f32> = (3..67)
            .map(|k| if k % 4 == 1 { 3.0 } else { 1.0 })
            .collect();
        assert_eq!(
            meter_from_strengths(&s, 3, None),
            (4, 1, accent_contrast(&s, 3, 4, 1))
        );
        // Too short: 4/4 from the start beat.
        assert_eq!(meter_from_strengths(&s[..8], 3, Some(6)).0, 4);
        assert_eq!(meter_from_strengths(&s[..8], 3, Some(6)).1, 2);
        // 6/8 on an eighth grid: strong 1, medium 4.
        let s: Vec<f32> = (0..96)
            .map(|k| match k % 6 {
                0 => 4.0,
                3 => 2.0,
                _ => 1.0,
            })
            .collect();
        assert_eq!(meter_from_strengths(&s, 0, Some(0)).0, 6);
        assert_eq!(accent_contrast(&[1.0; 20], 0, 4, 0), 0.0);
    }

    #[test]
    fn no_grid_or_silence() {
        let buf = pattern(120.0, 0.0, 20.0, |_| (1.0, 0.5));
        assert!(estimate_meter(&buf, f32::NAN, 0.0, 0.0).is_none());
        assert!(estimate_meter(&buf, 0.0, 0.0, 0.0).is_none());
        let silence = AudioBuffer {
            sample_rate: SR,
            samples: vec![0.0; SR as usize * 20],
        };
        let f = compute(
            &silence,
            &TrackAnalysis {
                bpm: None,
                beat_offset_s: 0.0,
                key: None,
                start_offset_s: Some(0.0),
            },
        );
        assert_eq!((f.meter, f.energy), (None, None));
    }

    #[test]
    fn energy_orders_sparse_quiet_below_busy_loud() {
        let a = |bpm| TrackAnalysis {
            bpm: Some(bpm),
            beat_offset_s: 0.0,
            key: None,
            start_offset_s: Some(0.0),
        };
        // Sparse: a soft kick every bar. Busy: loud kicks every beat and offbeat hats.
        let sparse = pattern(120.0, 0.0, 40.0, |k| {
            (if k % 4 == 0 { 0.2 } else { 0.0 }, 0.0)
        });
        let busy = pattern(240.0, 0.0, 40.0, |k| {
            (1.0, if k % 2 == 1 { 1.0 } else { 0.2 })
        });
        let fs = compute(&sparse, &a(120.0)).energy.unwrap();
        let fb = compute(&busy, &a(120.0)).energy.unwrap();
        assert!(fs.energy < fb.energy, "{fs:?} {fb:?}");
        assert!(fs.loudness_db < fb.loudness_db && fs.onset_rate < fb.onset_rate);
        assert!(fb.centroid > fs.centroid, "hats brighten: {fs:?} {fb:?}");
        for f in [fs, fb] {
            assert!((f.bands.iter().sum::<f32>() - 1.0).abs() < 1e-3);
            assert!((0.0..=1.0).contains(&f.energy));
        }
        assert!(fs.bands[0] > 0.8, "a kick alone is bass: {fs:?}");
    }

    #[test]
    fn features_record_their_grid() {
        let buf = pattern(124.0, 0.1, 30.0, |k| {
            (if k % 4 == 0 { 1.0 } else { 0.0 }, 0.5)
        });
        let a = TrackAnalysis {
            bpm: Some(124.0),
            beat_offset_s: 0.1,
            key: None,
            start_offset_s: Some(0.1),
        };
        let f = compute(&buf, &a);
        assert!(f.matches_grid(Some(124.0), 0.1));
        assert!(!f.matches_grid(Some(125.0), 0.1));
        assert!(!f.matches_grid(Some(124.0), 0.2));
        assert!(!f.matches_grid(None, 0.1));
        assert!(f.meter.is_some() && f.energy.is_some());
    }
}
