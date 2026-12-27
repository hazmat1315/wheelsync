//! Tier 2: find a source track inside an imported recording, so the transitions it
//! takes part in can be scored per track (the in-app engine knows this for free; a mix
//! from another app has to recover it). A simplified version of the source-aligned
//! approach of Kim, Yang & Nam (NIME 2021, mir-aidj/transition-analysis): with the
//! original files, where each track plays, at what speed, and how loud, can be fitted.
//!
//! **Coarse** ([`align`]): both the mix and the source are reduced to the same frame
//! features ([`super::frames`], 0.1 s). For each candidate playback speed `r` — every
//! mix-region tempo ÷ the source's tempo within ±[`MAX_PITCH`] (0.1 % either side), or a
//! 1 % grid when either tempo is unknown; coarse features can't tell 1 % apart, the
//! tempos can — the
//! source's features are time-stretched by `r` and cross-correlated with the mix's over
//! every lag at once (FFT, summed over feature dimensions). The best (speed, lag) by
//! robust z-score of the correlation peak wins.
//!
//! **Presence**: along the aligned stretch, a sliding ±4 s Pearson correlation between
//! mix and stretched-source features says where the track is actually heard; the span
//! is the longest run above [`PRESENT`] (gaps < 6 s bridged).
//!
//! **Fine** (onset level): every [`ANCHOR_STEP_S`] in the span, the source's spectral
//! flux is slid ±250 ms against the mix's at 2 ms steps; the sharpest-peaked anchors
//! become a piecewise-linear playhead (source position vs recording time), after a
//! robust line fit throws out anchors more than 60 ms off. This is what makes beat drift
//! per track measurable: two tracks' playheads in recording time, each on its own grid.
//!
//! **Confidence policy** ([`Alignment::confidence`], 0..=1): a weighted mix of how far the
//! correlation peak stands out (z 5 → 15), how long the track was found (up to 90 s),
//! how well it matched there (median presence 0.25 → 0.7) and the share of fine anchors
//! that locked; halved when a second, different lag scores nearly as well (a repetitive
//! track that fits at two places). A track is **used** for attribution only at
//! confidence ≥ [`USE_CONFIDENCE`], with ≥ [`MIN_SPAN_S`] found and ≥ 3 fine anchors.
//! Anything less degrades its transitions to Tier 1 — never a guessed attribution.

use super::frames::{DIM, Frames};
use crate::wav::{WavError, WavReader};
use rustfft::{FftPlanner, num_complex::Complex};
use wheelsync_audio::AudioBuffer;
use wheelsync_audio::analysis::spectral_flux;

/// Largest pitch change searched, as a speed ratio (±10 %: beyond any pitch fader).
pub const MAX_PITCH: f64 = 0.10;
/// Attribution threshold (see the module docs).
pub const USE_CONFIDENCE: f32 = 0.55;
/// Shortest stretch of the recording a used track must have been found in, seconds.
pub const MIN_SPAN_S: f64 = 30.0;
/// Local match (Pearson, features) above which the track counts as heard.
pub const PRESENT: f32 = 0.3;
/// Fine-alignment anchor spacing and window, seconds.
pub const ANCHOR_STEP_S: f64 = 2.0;
const ANCHOR_WINDOW_S: f64 = 4.0;
/// Fine search range, ms.
const FINE_RANGE_MS: i32 = 250;
const FINE_STEP_MS: i32 = 2;
/// Local match window half-width, frames (±4 s).
const LOCAL_HALF: usize = 40;
/// A second correlation peak this far (s) from the best counts as a different place.
const EXCLUDE_S: f64 = 8.0;
/// Fine anchors further than this from the fitted line are dropped, s.
const ANCHOR_OUTLIER_S: f64 = 0.06;

/// The imported recording's features, z-normalised, with their spectra cached per FFT
/// length (one mix is aligned against several sources).
pub struct MixIndex {
    pub frames: Frames,
    z: Vec<[f32; DIM]>,
    /// Mix tempo estimates (one per analysed region), BPM.
    pub region_bpms: Vec<f64>,
    spectra: Option<(usize, Vec<Vec<Complex<f32>>>)>,
}

impl MixIndex {
    pub fn new(frames: Frames, region_bpms: Vec<f64>) -> MixIndex {
        MixIndex {
            z: frames.normalized(),
            frames,
            region_bpms,
            spectra: None,
        }
    }

    fn spectra(&mut self, l: usize) -> &[Vec<Complex<f32>>] {
        if self.spectra.as_ref().is_none_or(|(n, _)| *n != l) {
            let fft = FftPlanner::<f32>::new().plan_fft_forward(l);
            let s = (0..DIM)
                .map(|d| {
                    let mut x: Vec<Complex<f32>> = (0..l)
                        .map(|k| Complex::new(self.z.get(k).map_or(0.0, |v| v[d]), 0.0))
                        .collect();
                    fft.process(&mut x);
                    x
                })
                .collect();
            self.spectra = Some((l, s));
        }
        &self.spectra.as_ref().unwrap().1
    }
}

/// A source track prepared for alignment.
pub struct SourceAudio {
    pub audio: AudioBuffer,
    pub frames: Frames,
    pub bpm: Option<f64>,
}

impl SourceAudio {
    pub fn new(audio: AudioBuffer, bpm: Option<f64>) -> SourceAudio {
        SourceAudio {
            frames: super::frames::frames_of(&audio),
            audio,
            bpm,
        }
    }
}

/// Where one source track was found in the recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Alignment {
    /// Source seconds per recording second (1.02 = played 2 % fast).
    pub ratio: f64,
    /// Coarse map: source position = `ratio · (t − lag_s)`.
    pub lag_s: f64,
    /// Fine playhead: (recording time, source position), sorted by time.
    pub anchors: Vec<(f64, f64)>,
    /// Robust line through the anchors: position = `line.0 + line.1 · t`.
    pub line: (f64, f64),
    /// Recording seconds where the track was heard.
    pub span: Option<(f64, f64)>,
    /// Local match per recording frame (0.1 s; 0 outside the aligned stretch).
    pub presence: Vec<f32>,
    pub hop_s: f64,
    pub peak_z: f32,
    /// Best peak over the best peak elsewhere (both above the median).
    pub uniqueness: f32,
    pub match_median: f32,
    /// Share of the span's fine anchors that locked.
    pub fine_share: f32,
    pub confidence: f32,
    /// Why it isn't usable, in words (empty when it is).
    pub reason: Option<String>,
}

impl Alignment {
    /// Confident enough to attribute transitions to (see the module docs).
    pub fn used(&self) -> bool {
        self.confidence >= USE_CONFIDENCE
            && self.span.is_some_and(|(a, b)| b - a >= MIN_SPAN_S)
            && self.anchors.len() >= 3
    }

    /// Source position heard at recording time `t`.
    pub fn position(&self, t: f64) -> f64 {
        let a = &self.anchors;
        if a.len() >= 2 && t >= a[0].0 && t <= a[a.len() - 1].0 {
            let i = a.partition_point(|p| p.0 <= t).clamp(1, a.len() - 1);
            let (p, q) = (a[i - 1], a[i]);
            let f = if q.0 > p.0 {
                (t - p.0) / (q.0 - p.0)
            } else {
                0.0
            };
            return p.1 + f * (q.1 - p.1);
        }
        self.line.0 + self.line.1 * t
    }

    /// Local playback speed at `t`.
    pub fn speed(&self, t: f64) -> f64 {
        let a = &self.anchors;
        if a.len() >= 2 && t >= a[0].0 && t <= a[a.len() - 1].0 {
            let i = a.partition_point(|p| p.0 <= t).clamp(1, a.len() - 1);
            let (p, q) = (a[i - 1], a[i]);
            if q.0 > p.0 {
                return (q.1 - p.1) / (q.0 - p.0);
            }
        }
        self.line.1
    }

    pub fn presence_at(&self, t: f64) -> f32 {
        let i = (t / self.hop_s).round();
        if i < 0.0 {
            return 0.0;
        }
        self.presence.get(i as usize).copied().unwrap_or(0.0)
    }

    /// Heard at `t` (inside the span and matching there).
    pub fn heard(&self, t: f64) -> bool {
        self.span.is_some_and(|(a, b)| t >= a && t <= b)
    }

    fn unusable(ratio: f64, hop_s: f64, reason: &str) -> Alignment {
        Alignment {
            ratio,
            lag_s: 0.0,
            anchors: vec![],
            line: (0.0, ratio),
            span: None,
            presence: vec![],
            hop_s,
            peak_z: 0.0,
            uniqueness: 0.0,
            match_median: 0.0,
            fine_share: 0.0,
            confidence: 0.0,
            reason: Some(reason.to_owned()),
        }
    }
}

/// The confidence formula (module docs), exposed for tests of the policy.
pub fn confidence(
    peak_z: f32,
    span_s: f64,
    match_median: f32,
    fine_share: f32,
    uniqueness: f32,
) -> f32 {
    let c = |x: f32| x.clamp(0.0, 1.0);
    let base = 0.35 * c((peak_z - 5.0) / 10.0)
        + 0.25 * c((span_s / 90.0) as f32)
        + 0.2 * c((match_median - 0.25) / 0.45)
        + 0.2 * c(fine_share);
    if uniqueness < 1.25 { base * 0.5 } else { base }
}

/// Candidate speeds: each mix-region tempo over the source tempo (also at ½×/2×) within
/// ±[`MAX_PITCH`], each ±0.1 %; a 1 % grid only when there is no tempo to go on.
/// Deduplicated to 0.05 %.
pub fn candidate_ratios(region_bpms: &[f64], src_bpm: Option<f64>) -> Vec<f64> {
    let mut v: Vec<f64> = Vec::new();
    if let Some(sb) = src_bpm.filter(|b| *b > 0.0) {
        for b in region_bpms {
            for m in [0.5, 1.0, 2.0] {
                let r = b * m / sb;
                if (r - 1.0).abs() <= MAX_PITCH {
                    v.extend([r * 0.999, r, r * 1.001]);
                }
            }
        }
    }
    if v.is_empty() {
        v = (-10..=10).map(|i| 1.0 + i as f64 * 0.01).collect();
    }
    v.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::new();
    for r in v {
        if out.last().is_none_or(|l| (r / l - 1.0).abs() > 0.0005) {
            out.push(r);
        }
    }
    out
}

fn lerp_frames(z: &[[f32; DIM]], pos: f64) -> [f32; DIM] {
    let i = pos.floor().max(0.0) as usize;
    let f = (pos - i as f64) as f32;
    match (z.get(i), z.get(i + 1)) {
        (Some(a), Some(b)) => std::array::from_fn(|d| a[d] + (b[d] - a[d]) * f),
        (Some(a), None) => *a,
        _ => [0.0; DIM],
    }
}

/// The source's features played at speed `r`, on the mix's frame clock.
fn stretched(src_z: &[[f32; DIM]], r: f64, src_hop: f64, mix_hop: f64) -> Vec<[f32; DIM]> {
    let step = r * mix_hop / src_hop;
    let n = ((src_z.len() as f64 - 1.0) / step).floor().max(0.0) as usize;
    (0..n)
        .map(|k| lerp_frames(src_z, k as f64 * step))
        .collect()
}

/// Cross-correlation of the mix with a stretched source, every lag: entry `τ mod l` is
/// Σ_k Σ_d mix[τ+k]·src[k] / |src|.
fn correlate(mix: &mut MixIndex, src: &[[f32; DIM]], l: usize) -> Vec<f32> {
    let mut planner = FftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(l);
    let inv = planner.plan_fft_inverse(l);
    let ms = mix.spectra(l);
    let mut acc = vec![Complex::new(0.0f32, 0.0); l];
    let mut x = vec![Complex::new(0.0f32, 0.0); l];
    for d in 0..DIM {
        for (k, c) in x.iter_mut().enumerate() {
            *c = Complex::new(src.get(k).map_or(0.0, |v| v[d]), 0.0);
        }
        fwd.process(&mut x);
        for ((a, m), s) in acc.iter_mut().zip(&ms[d]).zip(&x) {
            *a += m * s.conj();
        }
    }
    inv.process(&mut acc);
    let norm = (l * src.len().max(1) * DIM) as f32;
    acc.iter().map(|c| c.re / norm).collect()
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// Robust z-score of each lag; returns (best lag, z, second-best lag elsewhere's
/// height ratio, median).
struct Peak {
    lag: i64,
    z: f32,
    uniqueness: f32,
}

fn peak_of(c: &[f32], n_mix: usize, m: usize, hop_s: f64) -> Option<Peak> {
    let l = c.len() as i64;
    // Valid lags: the stretched source overlaps the mix by at least a quarter of itself
    // or 30 s, whichever is less.
    let min_ov = ((m / 4).min((30.0 / hop_s) as usize)).max(1) as i64;
    let lags: Vec<i64> = (-(m as i64) + min_ov..=(n_mix as i64 - min_ov)).collect();
    if lags.is_empty() {
        return None;
    }
    let at = |lag: i64| c[lag.rem_euclid(l) as usize];
    let mut vals: Vec<f32> = lags.iter().map(|&g| at(g)).collect();
    let med = median(&mut vals);
    let mut dev: Vec<f32> = lags.iter().map(|&g| (at(g) - med).abs()).collect();
    let mad = (1.4826 * median(&mut dev)).max(1e-9);
    let (&best, _) = lags
        .iter()
        .map(|g| (g, at(*g)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let excl = (EXCLUDE_S / hop_s) as i64;
    let second = lags
        .iter()
        .filter(|g| (**g - best).abs() > excl)
        .map(|g| at(*g))
        .fold(f32::MIN, f32::max);
    let top = at(best) - med;
    Some(Peak {
        lag: best,
        z: top / mad,
        uniqueness: if second > med {
            top / (second - med)
        } else {
            99.0
        },
    })
}

/// Local match per mix frame over the aligned stretch.
#[allow(clippy::needless_range_loop)] // `t` and `j` index two arrays at an offset.
fn presence(mix_z: &[[f32; DIM]], src: &[[f32; DIM]], lag: i64) -> Vec<f32> {
    let n = mix_z.len();
    let mut out = vec![0.0f32; n];
    let lo = lag.max(0) as usize;
    let hi = ((lag + src.len() as i64).max(0) as usize).min(n);
    for t in lo..hi {
        let (a, b) = (
            t.saturating_sub(LOCAL_HALF).max(lo),
            (t + LOCAL_HALF + 1).min(hi),
        );
        if b - a < LOCAL_HALF {
            continue;
        }
        let cnt = ((b - a) * DIM) as f64;
        let (mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0f64, 0.0, 0.0, 0.0, 0.0);
        for j in a..b {
            let k = (j as i64 - lag) as usize;
            for d in 0..DIM {
                let (x, y) = (mix_z[j][d] as f64, src[k][d] as f64);
                sx += x;
                sy += y;
                sxx += x * x;
                syy += y * y;
                sxy += x * y;
            }
        }
        let cov = sxy - sx * sy / cnt;
        let vx = sxx - sx * sx / cnt;
        let vy = syy - sy * sy / cnt;
        out[t] = if vx > 1e-9 && vy > 1e-9 {
            (cov / (vx * vy).sqrt()) as f32
        } else {
            0.0
        };
    }
    // Smooth ±1 s.
    let r = 10;
    (0..n)
        .map(|i| {
            let s = &out[i.saturating_sub(r)..(i + r + 1).min(n)];
            s.iter().sum::<f32>() / s.len() as f32
        })
        .collect()
}

/// Longest run above [`PRESENT`] (gaps under 6 s bridged), in frames.
fn longest_run(p: &[f32], hop_s: f64) -> Option<(usize, usize)> {
    let gap = (6.0 / hop_s) as usize;
    let mut best: Option<(usize, usize)> = None;
    let mut cur: Option<(usize, usize)> = None;
    for (i, v) in p.iter().enumerate() {
        if *v < PRESENT {
            continue;
        }
        cur = match cur {
            Some((s, e)) if i - e <= gap => Some((s, i)),
            _ => {
                if let Some(c) = cur
                    && best.is_none_or(|b| c.1 - c.0 > b.1 - b.0)
                {
                    best = Some(c);
                }
                Some((i, i))
            }
        };
    }
    if let Some(c) = cur
        && best.is_none_or(|b| c.1 - c.0 > b.1 - b.0)
    {
        best = Some(c);
    }
    best
}

/// One fine anchor: the source offset (s) at recording time `t` that best lines up
/// onsets, and how sharply it stood out (robust z), or `None`.
fn fine_anchor(
    mix_wav: &mut WavReader,
    src: &AudioBuffer,
    t: f64,
    pos: f64,
    speed: f64,
) -> Result<Option<(f64, f32)>, WavError> {
    let m = mix_wav.read_region(t, t + ANCHOR_WINDOW_S)?;
    let menv = spectral_flux(&m, 0.0, ANCHOR_WINDOW_S);
    if menv.values.len() < 16 {
        return Ok(None);
    }
    let pad = FINE_RANGE_MS as f64 / 1000.0 + 0.05;
    let senv = spectral_flux(src, pos - pad, pos + ANCHOR_WINDOW_S * speed + pad);
    if senv.values.len() < 16 {
        return Ok(None);
    }
    let mean = menv.mean();
    let mvals: Vec<(f64, f32)> = menv
        .values
        .iter()
        .enumerate()
        .map(|(i, v)| (menv.start_s + i as f64 * menv.hop_s, v - mean))
        .collect();
    let scores: Vec<(f64, f32)> = (-FINE_RANGE_MS / FINE_STEP_MS..=FINE_RANGE_MS / FINE_STEP_MS)
        .map(|k| {
            let d = (k * FINE_STEP_MS) as f64 / 1000.0;
            let s: f32 = mvals
                .iter()
                .map(|(rt, mv)| mv * senv.at(pos + speed * rt + d))
                .sum();
            (d, s)
        })
        .collect();
    let (best_d, best) = scores
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    let mut v: Vec<f32> = scores.iter().map(|s| s.1).collect();
    let med = median(&mut v);
    let mut dev: Vec<f32> = scores.iter().map(|s| (s.1 - med).abs()).collect();
    let mad = (1.4826 * median(&mut dev)).max(1e-9);
    let z = (best - med) / mad;
    // The edge of the search range means the true offset is outside it.
    let edge = (best_d.abs() * 1000.0) as i32 >= FINE_RANGE_MS - FINE_STEP_MS;
    Ok((z >= 3.0 && !edge).then_some((pos + best_d, z)))
}

/// A fitted line (slope, intercept) and the points it kept.
type LineFit = ((f64, f64), Vec<(f64, f64)>);

/// Least-squares line through points, with one round of outlier rejection.
fn robust_line(pts: &[(f64, f64)]) -> Option<LineFit> {
    let fit = |p: &[(f64, f64)]| -> Option<(f64, f64)> {
        if p.len() < 2 {
            return None;
        }
        let n = p.len() as f64;
        let (mx, my) = (
            p.iter().map(|q| q.0).sum::<f64>() / n,
            p.iter().map(|q| q.1).sum::<f64>() / n,
        );
        let sxx: f64 = p.iter().map(|q| (q.0 - mx).powi(2)).sum();
        if sxx <= 0.0 {
            return None;
        }
        let b = p.iter().map(|q| (q.0 - mx) * (q.1 - my)).sum::<f64>() / sxx;
        Some((my - b * mx, b))
    };
    let (a, b) = fit(pts)?;
    let mut res: Vec<f64> = pts.iter().map(|q| (q.1 - a - b * q.0).abs()).collect();
    res.sort_by(f64::total_cmp);
    let tol = ANCHOR_OUTLIER_S.max(3.0 * res[res.len() / 2]);
    let kept: Vec<(f64, f64)> = pts
        .iter()
        .copied()
        .filter(|q| (q.1 - a - b * q.0).abs() <= tol.min(ANCHOR_OUTLIER_S * 2.0))
        .collect();
    let line = fit(&kept).unwrap_or((a, b));
    let kept = kept
        .into_iter()
        .filter(|q| (q.1 - line.0 - line.1 * q.0).abs() <= ANCHOR_OUTLIER_S)
        .collect();
    Some((line, kept))
}

/// Find `src` in the recording (see the module docs). `mix_wav` is read for the fine
/// stage only.
pub fn align(
    mix: &mut MixIndex,
    mix_wav: &mut WavReader,
    src: &SourceAudio,
) -> Result<Alignment, WavError> {
    let hop = mix.frames.hop_s;
    let n = mix.frames.len();
    let src_z = src.frames.normalized();
    if src_z.len() < (20.0 / hop) as usize || n < (20.0 / hop) as usize {
        return Ok(Alignment::unusable(1.0, hop, "too short to align"));
    }
    let ratios = candidate_ratios(&mix.region_bpms, src.bpm);
    let tempo_known = src.bpm.is_some() && !mix.region_bpms.is_empty();
    let max_m = (src_z.len() as f64 / (1.0 - MAX_PITCH)).ceil() as usize + 2;
    let l = (n + max_m + 1).next_power_of_two();
    // Coarse: best (speed, lag) by peak z.
    let mut best: Option<(f64, Peak, Vec<[f32; DIM]>)> = None;
    let mut try_ratio = |r: f64, best: &mut Option<(f64, Peak, Vec<[f32; DIM]>)>| {
        let s = stretched(&src_z, r, src.frames.hop_s, hop);
        let c = correlate(mix, &s, l);
        if let Some(p) = peak_of(&c, n, s.len(), hop)
            && best.as_ref().is_none_or(|b| p.z > b.1.z)
        {
            *best = Some((r, p, s));
        }
    };
    for &r in &ratios {
        try_ratio(r, &mut best);
    }
    // Without a tempo, refine the 1 % grid's winner in 0.1 % steps.
    if !tempo_known && let Some(r0) = best.as_ref().map(|b| b.0) {
        for k in -6..=6 {
            let r = r0 * (1.0 + k as f64 * 0.001);
            if k != 0 && (r - 1.0).abs() <= MAX_PITCH {
                try_ratio(r, &mut best);
            }
        }
    }
    let Some((ratio, peak, stretched_src)) = best else {
        return Ok(Alignment::unusable(1.0, hop, "no match in the recording"));
    };
    let pres = presence(&mix.z, &stretched_src, peak.lag);
    let lag_s = peak.lag as f64 * hop;
    let coarse_pos = |t: f64| ratio * (t - lag_s);
    let run = longest_run(&pres, hop);
    let mut out = Alignment {
        ratio,
        lag_s,
        anchors: vec![],
        line: (-ratio * lag_s, ratio),
        span: run.map(|(a, b)| (a as f64 * hop, b as f64 * hop)),
        presence: pres,
        hop_s: hop,
        peak_z: peak.z,
        uniqueness: peak.uniqueness,
        match_median: 0.0,
        fine_share: 0.0,
        confidence: 0.0,
        reason: None,
    };
    let Some((s0, s1)) = out.span else {
        out.reason = Some("not heard anywhere in the recording".into());
        return Ok(out);
    };
    let mut inside: Vec<f32> =
        out.presence[(s0 / hop) as usize..=((s1 / hop) as usize).min(n - 1)].to_vec();
    out.match_median = median(&mut inside);
    // Fine anchors: a first pass from the coarse map, a second from its fitted line (a
    // coarse speed error grows along the span and would push late anchors a beat off).
    let mut fine =
        |predict: &dyn Fn(f64) -> f64, speed: f64| -> Result<(usize, Vec<(f64, f64)>), WavError> {
            let mut tried = 0usize;
            let mut pts: Vec<(f64, f64)> = Vec::new();
            let mut t = s0;
            while t + ANCHOR_WINDOW_S <= s1 + 1e-9 {
                tried += 1;
                let p = predict(t);
                if p >= 0.0
                    && p + ANCHOR_WINDOW_S * speed <= src.audio.duration_s()
                    && let Some((pos, _z)) = fine_anchor(mix_wav, &src.audio, t, p, speed)?
                {
                    pts.push((t, pos));
                }
                t += ANCHOR_STEP_S;
            }
            Ok((tried, pts))
        };
    let (mut tried, mut pts) = fine(&coarse_pos, ratio)?;
    if let Some((line, kept)) = robust_line(&pts)
        && kept.len() >= 3
    {
        (tried, pts) = fine(&|t| line.0 + line.1 * t, line.1)?;
    }
    if let Some((line, kept)) = robust_line(&pts) {
        out.line = line;
        out.fine_share = kept.len() as f32 / tried.max(1) as f32;
        // Median-of-3 on the residuals: one noisy anchor shouldn't bend the playhead.
        let res: Vec<f64> = kept.iter().map(|q| q.1 - line.0 - line.1 * q.0).collect();
        out.anchors = kept
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let mut w = [
                    res[i.saturating_sub(1)],
                    res[i],
                    res[(i + 1).min(res.len() - 1)],
                ];
                w.sort_by(f64::total_cmp);
                (q.0, line.0 + line.1 * q.0 + w[1])
            })
            .collect();
        out.ratio = line.1;
        // The span ends where the onsets stop matching.
        if let (Some(f), Some(l)) = (out.anchors.first(), out.anchors.last()) {
            out.span = Some((s0.max(f.0 - ANCHOR_STEP_S), s1.min(l.0 + ANCHOR_WINDOW_S)));
        }
    }
    let span_s = out.span.map_or(0.0, |(a, b)| b - a);
    out.confidence = confidence(
        out.peak_z,
        span_s,
        out.match_median,
        out.fine_share,
        out.uniqueness,
    );
    if !out.used() {
        out.reason = Some(if out.uniqueness < 1.25 {
            "it fits the recording at more than one place".into()
        } else if out.anchors.len() < 3 {
            "its beats couldn't be locked to the recording".into()
        } else if span_s < MIN_SPAN_S {
            format!("only {span_s:.0} s of it was found")
        } else {
            "the match was too weak".into()
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_policy_rewards_clear_long_unique_matches() {
        // A clear, long, well-matched, beat-locked, unique find is used.
        let strong = confidence(18.0, 120.0, 0.75, 0.9, 4.0);
        assert!(strong >= 0.9, "{strong}");
        // The same match found at two places is halved below the line.
        let ambiguous = confidence(18.0, 120.0, 0.75, 0.9, 1.1);
        assert!(ambiguous < USE_CONFIDENCE, "{ambiguous}");
        // A weak peak, short span and loose match never reach it.
        assert!(confidence(6.0, 25.0, 0.3, 0.2, 3.0) < USE_CONFIDENCE);
        // Monotone in every input.
        let base = confidence(10.0, 60.0, 0.5, 0.5, 2.0);
        assert!(confidence(12.0, 60.0, 0.5, 0.5, 2.0) > base);
        assert!(confidence(10.0, 80.0, 0.5, 0.5, 2.0) > base);
        assert!(confidence(10.0, 60.0, 0.6, 0.5, 2.0) > base);
        assert!(confidence(10.0, 60.0, 0.5, 0.7, 2.0) > base);
    }

    #[test]
    fn used_needs_confidence_span_and_locked_beats() {
        let mut a = Alignment::unusable(1.0, 0.1, "");
        a.confidence = 0.8;
        a.span = Some((10.0, 100.0));
        a.anchors = vec![(10.0, 0.0), (12.0, 2.0), (14.0, 4.0)];
        assert!(a.used());
        a.span = Some((10.0, 30.0));
        assert!(!a.used(), "20 s found is too little");
        a.span = Some((10.0, 100.0));
        a.anchors.pop();
        assert!(!a.used(), "two anchors don't lock a playhead");
        a.anchors.push((14.0, 4.0));
        a.confidence = USE_CONFIDENCE - 0.01;
        assert!(!a.used());
    }

    #[test]
    fn playhead_interpolates_anchors_and_extrapolates_the_line() {
        let mut a = Alignment::unusable(1.0, 0.1, "");
        a.anchors = vec![(10.0, 20.0), (12.0, 22.04), (14.0, 24.04)];
        a.line = (10.0, 1.0);
        assert!((a.position(11.0) - 21.02).abs() < 1e-9);
        assert!((a.speed(11.0) - 1.02).abs() < 1e-9);
        assert!((a.speed(13.0) - 1.0).abs() < 1e-9);
        assert!(
            (a.position(30.0) - 40.0).abs() < 1e-9,
            "line outside the anchors"
        );
    }

    #[test]
    fn candidate_speeds_follow_the_mix_tempo() {
        let r = candidate_ratios(&[128.0, 128.02, 64.0], Some(126.0));
        assert!(r.iter().any(|x| (x - 128.0 / 126.0).abs() < 1e-3), "{r:?}");
        assert!(r.iter().all(|x| (x - 1.0).abs() <= MAX_PITCH + 1e-9));
        // Deduplicated: 128 and 128.02 (and 64 × 2) collapse together, ±0.1 % around.
        let near = r
            .iter()
            .filter(|x| (*x - 128.0 / 126.0).abs() < 0.002)
            .count();
        assert_eq!(near, 3, "{r:?}");
        // No tempo to go on: a 1 % grid over the pitch range.
        assert_eq!(candidate_ratios(&[], Some(126.0)).len(), 21);
        assert_eq!(candidate_ratios(&[128.0], None).len(), 21);
    }
}
