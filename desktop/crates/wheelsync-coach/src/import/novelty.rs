//! Tier 1 transition detection: where does one track give way to the next, from the
//! mixed audio alone?
//!
//! Method (Foote 2000, "Automatic audio segmentation using a measure of audio
//! novelty"): the recording's frame features ([`super::frames`]) are averaged to one
//! vector per second; a Gaussian-tapered checkerboard kernel slid along the diagonal of
//! their cosine self-similarity scores how different the [`KERNEL_S`] before each second
//! are from the [`KERNEL_S`] after it. Peaks well above the recording's own typical
//! novelty, at least [`MIN_SECTION_S`] apart, are track changes. Around each, the frames
//! are placed between the "before" and "after" sound (`α` 0 → 1): the blend runs from
//! where the after-sound starts to show (`α` > [`ALPHA_EDGE`]) to where the before-sound
//! is gone (`α` > 1 − [`ALPHA_EDGE`]). A near-silent gap at the change makes it a cut
//! spanning the gap.
//!
//! What this cannot know (and the report says so): which track made which sound, so a
//! long breakdown inside one track can look like a change, and a very smooth blend
//! between two similar tracks can be missed. Aligning the source tracks fixes both.

use super::frames::{DIM, Frames};
use crate::measure::{DEAD_AIR_FLOOR_LUFS, LoudnessMap};
use crate::segment::{CONTEXT_S, Segment};
use wheelsync_core::DeckId;

/// Half-width of the novelty kernel, seconds.
pub const KERNEL_S: usize = 24;
/// Per-second features are median-filtered over ± this many seconds first, so a short
/// event inside a track (a two-bar kick break, a riser) doesn't look like a new track.
const MEDIAN_S: usize = 3;
/// Shortest stretch of one track between two detected changes, seconds.
pub const MIN_SECTION_S: f64 = 45.0;
/// A peak counts when it is this many robust deviations above the median novelty…
const PEAK_MADS: f32 = 4.0;
/// …and at least this high in absolute terms (cosine units; same-track ≈ 0, a change
/// between unrelated tracks ≈ 0.5–1).
const PEAK_FLOOR: f32 = 0.25;
/// Edge of the blend in the before→after mixture estimate.
pub const ALPHA_EDGE: f64 = 0.2;
/// Longest blend reported either side of the crossover, seconds.
const MAX_HALF_WINDOW_S: f64 = 40.0;
/// The "before" and "after" references for placing a blend are the seconds between
/// these distances either side of the change.
const REF_NEAR_S: f64 = 20.0;
const REF_FAR_S: f64 = 45.0;
/// A peak is only a track change when the music well before and well after it differs:
/// cosine of the two references at most this. Inside one track (a break, a fill) the
/// music returns to what it was.
const MAX_CONTRAST_COS: f32 = 0.25;
/// Shorter than this is a cut, seconds.
pub const BLEND_MIN_S: f64 = 3.0;

/// Per-dimension running median over ±[`MEDIAN_S`], then unit length again.
pub(crate) fn median_filter(x: &[[f32; DIM]]) -> Vec<[f32; DIM]> {
    let n = x.len();
    (0..n)
        .map(|i| {
            let w = &x[i.saturating_sub(MEDIAN_S)..(i + MEDIAN_S + 1).min(n)];
            let mut v: [f32; DIM] = std::array::from_fn(|d| {
                let mut c: Vec<f32> = w.iter().map(|f| f[d]).collect();
                c.sort_by(f32::total_cmp);
                c[c.len() / 2]
            });
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-6 {
                for x in &mut v {
                    *x /= norm;
                }
            }
            v
        })
        .collect()
}

/// One second of features, unit length (zero for near-silence).
pub(crate) fn per_second(z: &[[f32; DIM]], hop_s: f64, loud: &LoudnessMap) -> Vec<[f32; DIM]> {
    let per = (1.0 / hop_s).round().max(1.0) as usize;
    z.chunks(per)
        .enumerate()
        .map(|(n, c)| {
            let silent = loud
                .gated_lufs(n as f64, n as f64 + 1.0)
                .is_none_or(|l| l < DEAD_AIR_FLOOR_LUFS);
            let mut v = [0.0f32; DIM];
            if silent {
                return v;
            }
            for f in c {
                for d in 0..DIM {
                    v[d] += f[d];
                }
            }
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-6 {
                for x in &mut v {
                    *x /= norm;
                }
            }
            v
        })
        .collect()
}

fn dot(a: &[f32; DIM], b: &[f32; DIM]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Checkerboard novelty per second (see the module docs): Gaussian-weighted mean
/// similarity within the before block and within the after block, minus the mean
/// similarity across them. 0 for a steady sound (also where the kernel is cut short at
/// the ends of the recording), ≈ 1 between two unrelated steady sounds.
pub fn novelty(x: &[[f32; DIM]]) -> Vec<f32> {
    let l = KERNEL_S as i64;
    let sigma = l as f32 / 2.0;
    let g: Vec<f32> = (-l..l)
        .map(|i| (-0.5 * ((i as f32 + 0.5) / sigma).powi(2)).exp())
        .collect();
    let n = x.len() as i64;
    (0..n)
        .map(|c| {
            // (sum, weight) for before×before, after×after, before×after.
            let mut acc = [(0.0f32, 0.0f32); 3];
            for i in -l..l {
                let a = c + i;
                if a < 0 || a >= n {
                    continue;
                }
                for j in i + 1..l {
                    let b = c + j;
                    if b < 0 || b >= n {
                        continue;
                    }
                    let w = g[(i + l) as usize] * g[(j + l) as usize];
                    let k = match (i < 0, j < 0) {
                        (true, true) => 0,
                        (false, false) => 1,
                        _ => 2,
                    };
                    acc[k].0 += w * dot(&x[a as usize], &x[b as usize]);
                    acc[k].1 += w;
                }
            }
            let mean = |k: usize| (acc[k].1 > 0.0).then(|| acc[k].0 / acc[k].1);
            match (mean(0), mean(1), mean(2)) {
                (Some(bb), Some(aa), Some(ba)) => 0.5 * (bb + aa) - ba,
                _ => 0.0,
            }
        })
        .collect()
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// Seconds of the accepted change points, in time order.
pub fn peaks(nov: &[f32], x: &[[f32; DIM]]) -> Vec<usize> {
    let mut sorted = nov.to_vec();
    let med = median(&mut sorted);
    let mut dev: Vec<f32> = nov.iter().map(|v| (v - med).abs()).collect();
    let mad = 1.4826 * median(&mut dev);
    let thresh = (med + PEAK_MADS * mad).max(PEAK_FLOOR);
    let edge = KERNEL_S / 2;
    let mut cands: Vec<usize> = (edge..nov.len().saturating_sub(edge))
        .filter(|&i| nov[i] >= thresh)
        .filter(|&i| {
            let a = i.saturating_sub(3);
            let b = (i + 4).min(nov.len());
            nov[a..b].iter().all(|v| *v <= nov[i])
        })
        .filter(|&i| contrast_cos(x, i) <= MAX_CONTRAST_COS)
        .collect();
    cands.sort_by(|a, b| nov[*b].total_cmp(&nov[*a]).then(a.cmp(b)));
    let mut out: Vec<usize> = Vec::new();
    for c in cands {
        if out
            .iter()
            .all(|o| (*o as f64 - c as f64).abs() >= MIN_SECTION_S)
        {
            out.push(c);
        }
    }
    out.sort_unstable();
    out
}

/// Cosine between the mean sound [`REF_NEAR_S`]–[`REF_FAR_S`] before second `p` and
/// the same span after it (1 when either side is empty, so nothing is claimed).
pub(crate) fn contrast_cos(x: &[[f32; DIM]], p: usize) -> f32 {
    let n = x.len();
    let sec = |t: f64| (t.max(0.0) as usize).min(n);
    let pf = p as f64;
    let (Some(b), Some(a)) = (
        mean_vec(&x[sec(pf - REF_FAR_S)..sec(pf - REF_NEAR_S)]),
        mean_vec(&x[sec(pf + REF_NEAR_S)..sec(pf + REF_FAR_S)]),
    ) else {
        return 1.0;
    };
    let dot: f32 = a.iter().zip(&b).map(|(u, v)| u * v).sum();
    let na = a.iter().map(|v| v * v).sum::<f32>().sqrt();
    let nb = b.iter().map(|v| v * v).sum::<f32>().sqrt();
    if na < 1e-6 || nb < 1e-6 {
        // One side is silence: the music did change.
        return if na < 1e-6 && nb < 1e-6 { 1.0 } else { 0.0 };
    }
    dot / (na * nb)
}

fn mean_vec(z: &[[f32; DIM]]) -> Option<[f32; DIM]> {
    if z.is_empty() {
        return None;
    }
    let mut m = [0.0f32; DIM];
    for f in z {
        for d in 0..DIM {
            m[d] += f[d] / z.len() as f32;
        }
    }
    Some(m)
}

/// A gap of near-silence (≥ 1 s) within `[t0, t1]`: (start, end) of the longest.
fn silent_gap(loud: &LoudnessMap, t0: f64, t1: f64) -> Option<(f64, f64)> {
    let w = crate::measure::WINDOW_S;
    let (a, b) = ((t0 / w).max(0.0) as usize, (t1 / w) as usize);
    let mut best: Option<(usize, usize)> = None;
    let mut run: Option<usize> = None;
    for i in a..=b {
        let quiet = i < loud.windows.len() && loud.window_lufs(i) < DEAD_AIR_FLOOR_LUFS;
        match (quiet, run) {
            (true, None) => run = Some(i),
            (false, Some(s)) => {
                if best.is_none_or(|(x, y)| i - s > y - x) {
                    best = Some((s, i));
                }
                run = None;
            }
            _ => {}
        }
    }
    if let Some(s) = run {
        let e = b + 1;
        if best.is_none_or(|(x, y)| e - s > y - x) {
            best = Some((s, e));
        }
    }
    best.map(|(s, e)| (s as f64 * w, e as f64 * w))
        .filter(|(s, e)| e - s >= crate::measure::DEAD_AIR_MIN_S)
}

/// Detected change of one track to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    pub crossover_s: f64,
    pub start_s: f64,
    pub end_s: f64,
    pub blend: bool,
    /// Novelty at the peak (cosine units).
    pub strength: f32,
}

/// Place the blend around a change at second `p` (see the module docs), on the
/// smoothed per-second vectors `x`.
fn place(x: &[[f32; DIM]], loud: &LoudnessMap, p: usize, lo: f64, hi: f64) -> Change {
    let pf = p as f64;
    let at = |t: f64| Change {
        crossover_s: t,
        start_s: t,
        end_s: t,
        blend: false,
        strength: 0.0,
    };
    if let Some((g0, g1)) = silent_gap(loud, (pf - 8.0).max(lo), (pf + 8.0).min(hi)) {
        return Change {
            start_s: g0,
            end_s: g1,
            ..at(0.5 * (g0 + g1))
        };
    }
    let n = x.len();
    let sec = |t: f64| (t.max(0.0) as usize).min(n);
    let (i0, i1) = (
        sec((pf - MAX_HALF_WINDOW_S).max(lo)),
        sec((pf + MAX_HALF_WINDOW_S).min(hi)),
    );
    if i1 <= i0 + 1 {
        return at(pf);
    }
    let t = |k: usize| (i0 + k) as f64 + 0.5;
    // Two passes: references either side of the novelty peak, then either side of
    // the crossover they give (the peak can sit off-centre in a long blend).
    let mut centre = pf;
    let mut alpha: Vec<f64> = Vec::new();
    let mut kx = 0;
    for _ in 0..2 {
        let before = sec((centre - REF_FAR_S).max(lo))..sec((centre - REF_NEAR_S).max(lo));
        let after = sec((centre + REF_NEAR_S).min(hi))..sec((centre + REF_FAR_S).min(hi));
        let (Some(mb), Some(ma)) = (mean_vec(&x[before]), mean_vec(&x[after])) else {
            return at(pf);
        };
        let axis: Vec<f32> = mb.iter().zip(&ma).map(|(b, a)| a - b).collect();
        let len2 = axis.iter().map(|v| v * v).sum::<f32>().max(1e-9);
        // Projection of each second onto the before → after axis: 0 = before, 1 = after.
        let raw: Vec<f64> = (i0..i1)
            .map(|i| {
                let p: f32 = x[i]
                    .iter()
                    .zip(&mb)
                    .zip(&axis)
                    .map(|((v, b), d)| (v - b) * d)
                    .sum();
                (p / len2).clamp(-0.5, 1.5) as f64
            })
            .collect();
        // ±2 s smoothing.
        alpha = (0..raw.len())
            .map(|i| {
                let s = &raw[i.saturating_sub(2)..(i + 3).min(raw.len())];
                s.iter().sum::<f64>() / s.len() as f64
            })
            .collect();
        // Crossover: the α = 0.5 crossing nearest the current centre.
        let kc = (centre as usize).saturating_sub(i0).min(alpha.len() - 1);
        kx = kc;
        let mut best = usize::MAX;
        for k in 1..alpha.len() {
            if (alpha[k - 1] < 0.5) != (alpha[k] < 0.5) && k.abs_diff(kc) < best {
                best = k.abs_diff(kc);
                kx = k;
            }
        }
        centre = t(kx);
    }
    let mut ks = kx;
    while ks > 0 && alpha[ks - 1] > ALPHA_EDGE {
        ks -= 1;
    }
    let mut ke = kx;
    while ke + 1 < alpha.len() && alpha[ke + 1] < 1.0 - ALPHA_EDGE {
        ke += 1;
    }
    let (s, e) = (t(ks) - 0.5, t(ke) + 0.5);
    Change {
        crossover_s: t(kx),
        start_s: s,
        end_s: e,
        blend: e - s >= BLEND_MIN_S,
        strength: 0.0,
    }
}

/// Detect the track changes of a recording from its frames and loudness.
pub fn detect(frames: &Frames, loud: &LoudnessMap) -> Vec<Change> {
    let z = frames.normalized();
    let x = median_filter(&per_second(&z, frames.hop_s, loud));
    let nov = novelty(&x);
    let ps = peaks(&nov, &x);
    let dur = frames.duration_s();
    debug_assert_eq!(x.len(), dur.ceil() as usize);
    let mut out: Vec<Change> = Vec::with_capacity(ps.len());
    for (i, &p) in ps.iter().enumerate() {
        // Never reach past halfway to a neighbouring change.
        let lo = if i > 0 {
            0.5 * (ps[i - 1] + p) as f64
        } else {
            0.0
        };
        let hi = ps.get(i + 1).map_or(dur, |n| 0.5 * (p + n) as f64);
        let mut c = place(&x, loud, p, lo, hi);
        c.strength = nov[p];
        out.push(c);
    }
    out
}

/// Segments for the scorers: decks alternate A/B only as a placeholder (an audio-only
/// report never shows them), tracks unknown. Contexts as in [`crate::segment`].
pub fn segments(changes: &[Change], duration_s: f64) -> Vec<Segment> {
    let mut segs: Vec<Segment> = changes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let (from, to) = if i % 2 == 0 {
                (DeckId::A, DeckId::B)
            } else {
                (DeckId::B, DeckId::A)
            };
            Segment {
                index: i,
                from_deck: from,
                to_deck: to,
                from_track: None,
                to_track: None,
                start_s: c.start_s,
                end_s: c.end_s,
                crossover_s: c.crossover_s,
                blend: c.blend,
                in_audible_s: if c.blend { c.start_s } else { c.end_s },
                out_silent_s: if c.blend { c.end_s } else { c.start_s },
                pre: ((c.start_s - CONTEXT_S).max(0.0), c.start_s),
                post: (c.end_s, (c.end_s + CONTEXT_S).min(duration_s)),
            }
        })
        .collect();
    for i in 0..segs.len() {
        if i > 0 {
            let prev_end = segs[i - 1].end_s;
            segs[i].pre.0 = segs[i].pre.0.max(prev_end);
        }
        if i + 1 < segs.len() {
            let next_start = segs[i + 1].start_s;
            segs[i].post.1 = segs[i].post.1.min(next_start);
        }
        let s = &mut segs[i];
        s.pre.0 = s.pre.0.min(s.pre.1);
        s.post.1 = s.post.1.max(s.post.0);
    }
    segs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(d: usize) -> [f32; DIM] {
        let mut v = [0.0f32; DIM];
        v[d] = 1.0;
        v
    }

    #[test]
    fn novelty_peaks_at_the_change_between_two_steady_sounds() {
        let x: Vec<[f32; DIM]> = (0..200)
            .map(|i| unit(if i < 120 { 0 } else { 5 }))
            .collect();
        let n = novelty(&x);
        let ps = peaks(&n, &x);
        assert_eq!(ps, vec![120], "{:?}", &n[110..130]);
        assert!(n[120] > 0.9, "{}", n[120]);
        assert!(n[60].abs() < 0.05 && n[180].abs() < 0.05);
    }

    #[test]
    fn changes_closer_than_a_section_keep_the_strongest() {
        // Changes at 60, 80 (weak, partial) and 160.
        let x: Vec<[f32; DIM]> = (0..240)
            .map(|i| {
                if i < 60 {
                    unit(0)
                } else if i < 80 {
                    let mut v = unit(0);
                    v[1] = 0.6;
                    let n = (1.0f32 + 0.36).sqrt();
                    v.map(|x| x / n)
                } else if i < 160 {
                    unit(1)
                } else {
                    unit(2)
                }
            })
            .collect();
        let ps = peaks(&novelty(&x), &x);
        assert_eq!(ps.len(), 2, "{ps:?}");
        assert!((ps[1] as i64 - 160).abs() <= 1);
        assert!((ps[0] as i64 - 70).abs() <= 12, "{ps:?}");
    }

    #[test]
    fn steady_sound_has_no_changes() {
        let x: Vec<[f32; DIM]> = (0..300).map(|_| unit(3)).collect();
        assert!(peaks(&novelty(&x), &x).is_empty());
    }
}
