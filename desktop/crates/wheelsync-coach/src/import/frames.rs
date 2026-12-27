//! Coarse per-frame features of a whole recording or track, computed in one streaming
//! pass: every [`HOP_S`] a 4096-point spectrum gives a 12-bin chroma (harmony), a
//! 16-band spectral shape (timbre, independent of level), the overall level and a
//! spectral-flux value (rhythmic activity), plus six band powers kept apart for fitting
//! track levels.
//!
//! The same extractor runs on the imported mix and on each source track, so their
//! frames are directly comparable: segmentation looks for where the mix's features
//! change (a new track), alignment slides a source's features along the mix's.

use rustfft::{Fft, FftPlanner, num_complex::Complex};
use std::sync::Arc;
use wheelsync_audio::AudioBuffer;

/// Frame spacing, seconds.
pub const HOP_S: f64 = 0.1;
/// FFT length, samples (≈ 85 ms at 48 kHz).
const FFT: usize = 4096;
/// Bands for level fitting and timbre, Hz. The first is the sub band of the
/// sub-bass check.
pub const BANDS: [(f64, f64); 6] = [
    (20.0, 120.0),
    (120.0, 300.0),
    (300.0, 1000.0),
    (1000.0, 3000.0),
    (3000.0, 8000.0),
    (8000.0, 16000.0),
];
pub const NB: usize = BANDS.len();
/// Log-spaced shape bands, 40 Hz – 16 kHz.
const SHAPE: usize = 16;
const SHAPE_HZ: (f64, f64) = (40.0, 16000.0);
/// Feature vector: 12 chroma + 16 shape + level + flux.
pub const DIM: usize = 12 + SHAPE + 2;
/// Chroma range, Hz (bass to upper melody; above this, harmonics blur the pitch class).
const CHROMA_HZ: (f64, f64) = (55.0, 4000.0);

/// Features of a whole file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frames {
    pub hop_s: f64,
    /// Per frame: chroma (max-normalised, 0..=1), band levels (dB), flux.
    pub vecs: Vec<[f32; DIM]>,
    /// Per frame: linear band power (for level fitting).
    pub power: Vec<[f32; NB]>,
}

impl Frames {
    pub fn len(&self) -> usize {
        self.vecs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vecs.is_empty()
    }

    pub fn duration_s(&self) -> f64 {
        self.len() as f64 * self.hop_s
    }

    /// Frame index nearest time `t` (clamped).
    pub fn index(&self, t: f64) -> usize {
        ((t / self.hop_s).round().max(0.0) as usize).min(self.len().saturating_sub(1))
    }

    /// Per-dimension z-normalised copy (mean 0, std 1 over the file), with dimension
    /// weights applied: what alignment and novelty compare. Constant dimensions become 0.
    pub fn normalized(&self) -> Vec<[f32; DIM]> {
        let n = self.len().max(1) as f64;
        let mut mean = [0.0f64; DIM];
        let mut var = [0.0f64; DIM];
        for v in &self.vecs {
            for d in 0..DIM {
                mean[d] += v[d] as f64 / n;
            }
        }
        for v in &self.vecs {
            for d in 0..DIM {
                var[d] += (v[d] as f64 - mean[d]).powi(2) / n;
            }
        }
        let w = weights();
        self.vecs
            .iter()
            .map(|v| {
                std::array::from_fn(|d| {
                    let sd = var[d].sqrt();
                    if sd < 1e-6 {
                        0.0
                    } else {
                        ((v[d] as f64 - mean[d]) / sd) as f32 * w[d]
                    }
                })
            })
            .collect()
    }
}

/// Dimension weights: harmony and timbre carry the identity of a track; level and flux
/// mostly say "loud" and "there are drums", which every dance track is, so they count
/// less (a fader move or a kick break shouldn't look like a new track).
fn weights() -> [f32; DIM] {
    std::array::from_fn(|d| match d {
        0..12 => 1.0,
        12..28 => 0.9,
        _ => 0.4,
    })
}

/// Streaming extractor: push blocks of any size, then [`FrameExtractor::finish`].
pub struct FrameExtractor {
    sample_rate: u32,
    hop: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Mono samples not yet consumed; `base` is the absolute index of `buf[0]`.
    buf: Vec<f32>,
    base: usize,
    next: usize,
    total: usize,
    prev_log: Vec<f32>,
    bins: Bins,
    out: Frames,
    x: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
}

/// Bin → band / pitch class lookups for one sample rate.
struct Bins {
    band: Vec<Option<usize>>,
    shape: Vec<Option<usize>>,
    pitch: Vec<Option<usize>>,
}

impl Bins {
    fn new(sr: u32) -> Bins {
        let hz = |i: usize| i as f64 * sr as f64 / FFT as f64;
        let n = FFT / 2 + 1;
        Bins {
            band: (0..n)
                .map(|i| BANDS.iter().position(|(a, b)| hz(i) >= *a && hz(i) < *b))
                .collect(),
            shape: (0..n)
                .map(|i| {
                    let f = hz(i);
                    (f >= SHAPE_HZ.0 && f < SHAPE_HZ.1).then(|| {
                        let x = (f / SHAPE_HZ.0).ln() / (SHAPE_HZ.1 / SHAPE_HZ.0).ln();
                        ((x * SHAPE as f64) as usize).min(SHAPE - 1)
                    })
                })
                .collect(),
            pitch: (0..n)
                .map(|i| {
                    let f = hz(i);
                    (f >= CHROMA_HZ.0 && f < CHROMA_HZ.1).then(|| {
                        let midi = 69.0 + 12.0 * (f / 440.0).log2();
                        (midi.round() as i64).rem_euclid(12) as usize
                    })
                })
                .collect(),
        }
    }
}

impl FrameExtractor {
    pub fn new(sample_rate: u32) -> FrameExtractor {
        let sample_rate = sample_rate.max(1);
        let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT);
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let hop = ((HOP_S * sample_rate as f64).round() as usize).max(1);
        FrameExtractor {
            sample_rate,
            hop,
            fft,
            window: (0..FFT)
                .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT as f32).cos())
                .collect(),
            buf: Vec::with_capacity(FFT * 4),
            base: 0,
            next: 0,
            total: 0,
            prev_log: vec![],
            bins: Bins::new(sample_rate),
            out: Frames {
                hop_s: hop as f64 / sample_rate as f64,
                ..Frames::default()
            },
            x: vec![Complex::new(0.0, 0.0); FFT],
            scratch,
        }
    }

    pub fn push(&mut self, b: &AudioBuffer) {
        debug_assert_eq!(b.sample_rate, self.sample_rate);
        self.buf.extend(
            b.samples
                .as_chunks::<2>()
                .0
                .iter()
                .map(|f| 0.5 * (f[0] + f[1])),
        );
        self.total += b.frames();
        self.drain(false);
    }

    fn drain(&mut self, flush: bool) {
        loop {
            let start = self.next * self.hop;
            if start >= self.total {
                break;
            }
            let have = self.base + self.buf.len();
            if have < start + FFT && !flush {
                break;
            }
            self.frame(start - self.base);
            self.next += 1;
        }
        let keep_from = (self.next * self.hop)
            .saturating_sub(self.base)
            .min(self.buf.len());
        self.buf.drain(..keep_from);
        self.base += keep_from;
    }

    fn frame(&mut self, at: usize) {
        for (i, c) in self.x.iter_mut().enumerate() {
            let v = self.buf.get(at + i).copied().unwrap_or(0.0);
            *c = Complex::new(v * self.window[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.x, &mut self.scratch);
        let n = FFT / 2 + 1;
        let mut chroma = [0.0f32; 12];
        let mut power = [0.0f32; NB];
        let mut shape = [0.0f32; SHAPE];
        let mut flux = 0.0f32;
        let mut log = Vec::with_capacity(n);
        // Power normalised so a full-scale sine reads ≈ 1 (Hann: Σw = N/2).
        let norm = 2.0 / (FFT as f32 * 0.5);
        for i in 0..n {
            let m = self.x[i].norm() * norm;
            if let Some(b) = self.bins.band[i] {
                power[b] += m * m;
            }
            if let Some(b) = self.bins.shape[i] {
                shape[b] += m * m;
            }
            if let Some(p) = self.bins.pitch[i] {
                chroma[p] += m;
            }
            let l = (1.0 + 100.0 * m).ln();
            if let Some(p) = self.prev_log.get(i) {
                flux += (l - p).max(0.0);
            }
            log.push(l);
        }
        self.prev_log = log;
        let cmax = chroma.iter().copied().fold(0.0f32, f32::max);
        let mut v = [0.0f32; DIM];
        for p in 0..12 {
            v[p] = if cmax > 1e-6 { chroma[p] / cmax } else { 0.0 };
        }
        let total: f32 = shape.iter().sum();
        let level_db = 10.0 * (total + 1e-10).log10();
        for b in 0..SHAPE {
            // Shape: each band relative to the frame's total (level-independent).
            v[12 + b] = 10.0 * (shape[b] + 1e-10).log10() - level_db;
        }
        v[DIM - 2] = level_db;
        v[DIM - 1] = flux / n as f32;
        self.out.vecs.push(v);
        self.out.power.push(power);
    }

    pub fn finish(mut self) -> Frames {
        self.drain(true);
        self.out
    }
}

/// Features of a whole in-memory buffer.
pub fn frames_of(buf: &AudioBuffer) -> Frames {
    let mut x = FrameExtractor::new(buf.sample_rate);
    x.push(buf);
    x.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, secs: f64, sr: u32, amp: f32) -> AudioBuffer {
        let n = (secs * sr as f64) as usize;
        let s: Vec<f32> = (0..n)
            .flat_map(|i| {
                let v = amp * (2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32).sin();
                [v, v]
            })
            .collect();
        AudioBuffer {
            sample_rate: sr,
            samples: s,
        }
    }

    #[test]
    fn frames_land_every_hop_regardless_of_block_size() {
        let b = sine(440.0, 3.0, 48_000, 0.5);
        let whole = frames_of(&b);
        let mut x = FrameExtractor::new(48_000);
        for c in b.samples.chunks(2 * 777) {
            x.push(&AudioBuffer {
                sample_rate: 48_000,
                samples: c.to_vec(),
            });
        }
        let pieces = x.finish();
        assert_eq!(whole.len(), 30);
        assert_eq!(pieces, whole);
        assert!((whole.hop_s - 0.1).abs() < 1e-12);
    }

    #[test]
    fn chroma_names_the_pitch_class_and_bands_the_level() {
        // A4 = pitch class 9 (C = 0); a full-scale sine reads ≈ +1.8 dB in its band (Hann ENBW 1.5 bins).
        let f = frames_of(&sine(440.0, 2.0, 44_100, 1.0));
        let v = f.vecs[10];
        let top = (0..12).max_by(|a, b| v[*a].total_cmp(&v[*b])).unwrap();
        assert_eq!(top, 9);
        let level = v[DIM - 2];
        assert!((-3.0..=3.0).contains(&level), "{level}");
        let p = f.power[10];
        assert!(p[2] > 0.5 && p[0] < 1e-3, "{p:?}");
        // All the energy is in one shape band (≈ 0 dB re the total).
        let top = v[12..28].iter().copied().fold(f32::MIN, f32::max);
        assert!(top > -1.0, "{top}");
        let z = f.normalized();
        assert_eq!(z.len(), f.len());
    }
}
