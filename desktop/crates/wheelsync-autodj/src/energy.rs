//! A simple per-track "energy" proxy, for keeping the set's intensity on its arc.
//!
//! Computed from the same detail waveform the decks draw (per ~5 ms bin: peak plus RMS of
//! the low < 200 Hz, mid and high > 4 kHz bands):
//!
//! * **loudness** — mean band RMS of the audible part, in dB, mapped −30…−6 dBFS → 0…1;
//! * **brightness** — a three-band spectral centroid: band energies weighting the log
//!   frequencies 100 Hz / 1 kHz / 8 kHz, mapped 100 Hz…8 kHz → 0…1.
//!
//! `energy = 0.65 × loudness + 0.35 × brightness`. Raw values are only compared against
//! each other: the planner ranks them as percentiles over the candidate pool.
//!
//! Limits: this is not perceived energy. Mastering loudness dominates it; a sparse but loud
//! track can outrank a busy quiet one; vocals and rhythm density are invisible to it. When a
//! track has not been measured yet, its tempo percentile stands in (the library stores no
//! loudness to combine it with).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use wheelsync_audio::analysis::{Waveform, detail_waveform};
use wheelsync_audio::decode_file;

/// Raw energy (0..1) of a waveform, `None` if it is silent or empty.
pub fn energy_from_waveform(w: &Waveform) -> Option<f32> {
    let max = w.bins.iter().map(|b| b.peak).max()?;
    if max == 0 {
        return None;
    }
    let threshold = (max / 16).max(1);
    let (mut e_low, mut e_mid, mut e_high, mut n) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    for b in w.bins.iter().filter(|b| b.peak >= threshold) {
        let f = |v: u8| (v as f64 / 255.0).powi(2);
        e_low += f(b.low);
        e_mid += f(b.mid);
        e_high += f(b.high);
        n += 1;
    }
    if n == 0 {
        return None;
    }
    let total = e_low + e_mid + e_high;
    let rms = (total / n as f64).sqrt();
    let loud_db = 20.0 * rms.max(1e-6).log10();
    let loudness = ((loud_db + 30.0) / 24.0).clamp(0.0, 1.0);
    let brightness = if total > 0.0 {
        let centroid = (e_low * 2.0 + e_mid * 3.0 + e_high * 8000f64.log10()) / total;
        ((centroid - 2.0) / (8000f64.log10() - 2.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((0.65 * loudness + 0.35 * brightness) as f32)
}

/// Decode a file and measure its energy (blocking, a second or so per track).
pub fn measure_file(path: &Path) -> Option<f32> {
    let audio = decode_file(path).ok()?;
    energy_from_waveform(&detail_waveform(&audio))
}

/// Measured energies by track id, persisted as `id<TAB>energy` lines (a cache: losing the
/// file only means measuring again).
#[derive(Debug, Default)]
pub struct EnergyCache {
    path: Option<PathBuf>,
    values: HashMap<i64, f32>,
    dirty: bool,
}

/// File name, in the data directory.
pub const CACHE_FILE: &str = "autodj-energy.tsv";

impl EnergyCache {
    pub fn load(path: Option<PathBuf>) -> EnergyCache {
        let mut values = HashMap::new();
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let mut parts = line.split('\t');
                if let (Some(id), Some(e)) = (parts.next(), parts.next())
                    && let (Ok(id), Ok(e)) = (id.trim().parse::<i64>(), e.trim().parse::<f32>())
                    && e.is_finite()
                {
                    values.insert(id, e.clamp(0.0, 1.0));
                }
            }
        }
        EnergyCache {
            path,
            values,
            dirty: false,
        }
    }

    pub fn get(&self, id: i64) -> Option<f32> {
        self.values.get(&id).copied()
    }

    pub fn contains(&self, id: i64) -> bool {
        self.values.contains_key(&id)
    }

    pub fn insert(&mut self, id: i64, energy: f32) {
        if energy.is_finite() && self.values.insert(id, energy.clamp(0.0, 1.0)) != Some(energy) {
            self.dirty = true;
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Write the file if anything changed.
    pub fn save(&mut self) {
        let Some(path) = &self.path else { return };
        if !self.dirty {
            return;
        }
        let mut ids: Vec<_> = self.values.iter().collect();
        ids.sort_by_key(|(id, _)| **id);
        let text: String = ids.iter().map(|(id, e)| format!("{id}\t{e}\n")).collect();
        let tmp = path.with_extension("tsv.tmp");
        match std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)) {
            Ok(()) => self.dirty = false,
            Err(e) => tracing::warn!("could not save Auto-DJ energy cache: {e}"),
        }
    }
}

/// Percentile rank (0..1) of each value within `values` (ties share the lower rank).
pub fn percentiles(values: &[f32]) -> Vec<f32> {
    if values.len() <= 1 {
        return vec![0.5; values.len()];
    }
    let mut sorted: Vec<f32> = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let n = (values.len() - 1) as f32;
    values
        .iter()
        .map(|v| sorted.partition_point(|x| x < v) as f32 / n)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wheelsync_core::WaveBin;

    fn wave(low: u8, mid: u8, high: u8) -> Waveform {
        Waveform {
            samples_per_bin: 256,
            bins: vec![
                WaveBin {
                    peak: 220,
                    low,
                    mid,
                    high,
                };
                100
            ],
        }
    }

    #[test]
    fn louder_and_brighter_is_more_energetic() {
        let quiet_dark = energy_from_waveform(&wave(20, 5, 1)).unwrap();
        let loud_dark = energy_from_waveform(&wave(120, 30, 5)).unwrap();
        let loud_bright = energy_from_waveform(&wave(120, 80, 60)).unwrap();
        assert!(quiet_dark < loud_dark && loud_dark < loud_bright);
        assert!((0.0..=1.0).contains(&loud_bright));
        assert_eq!(
            energy_from_waveform(&wave(0, 0, 0).clone()).map(|_| ()),
            Some(())
        );
        let silent = Waveform {
            samples_per_bin: 256,
            bins: vec![WaveBin::default(); 10],
        };
        assert_eq!(energy_from_waveform(&silent), None);
    }

    #[test]
    fn measures_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("noise.wav");
        let sr = 22_050;
        let mut x = 1u32;
        let samples = (0..sr * 2 * 2)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let audio = wheelsync_audio::AudioBuffer {
            sample_rate: sr as u32,
            samples,
        };
        wheelsync_audio::decode::write_wav_pcm16(&path, &audio).unwrap();
        let e = measure_file(&path).unwrap();
        assert!(e > 0.5, "white noise is loud and bright: {e}");
        assert_eq!(measure_file(&dir.path().join("missing.wav")), None);
    }

    #[test]
    fn cache_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        let mut c = EnergyCache::load(Some(path.clone()));
        assert!(c.is_empty());
        c.insert(3, 0.25);
        c.insert(1, 2.0);
        c.save();
        let c = EnergyCache::load(Some(path));
        assert_eq!(
            (c.get(3), c.get(1), c.get(2)),
            (Some(0.25), Some(1.0), None)
        );
    }

    #[test]
    fn percentile_ranks() {
        assert_eq!(percentiles(&[0.9, 0.1, 0.5]), vec![1.0, 0.0, 0.5]);
        assert_eq!(percentiles(&[0.3]), vec![0.5]);
        assert_eq!(percentiles(&[0.2, 0.2, 0.8]), vec![0.0, 0.0, 1.0]);
    }
}
