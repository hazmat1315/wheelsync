//! Per-track musical features beyond the beat grid: meter / downbeat and an energy
//! descriptor. Computed offline from the decoded audio (`wheelsync_audio::features`),
//! stored by the library (schema v6, `track_features`), used by the Auto-DJ.
//!
//! Desktop-only: nothing here is on the wire.

/// Meter and downbeat phase over a constant-tempo grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meter {
    /// Grid beats per bar: 4 (4/4), 3 (3/4) or 6 (6/8 counted in eighth notes).
    pub beats_per_bar: u8,
    /// Time of a grid line that is beat 1 of a bar, seconds. Bars start at
    /// `downbeat_offset_s + k · beats_per_bar · 60/bpm`.
    pub downbeat_offset_s: f64,
    /// How clearly beat 1 stood out (accent contrast in standard deviations; < ~0.3 means
    /// the estimate fell back to "the music starts on beat 1").
    pub confidence: f32,
}

impl Meter {
    /// Plain 4/4 with bar 1 on the given grid line (what the grid alone implies).
    pub fn four_four(downbeat_offset_s: f64) -> Meter {
        Meter {
            beats_per_bar: 4,
            downbeat_offset_s,
            confidence: 0.0,
        }
    }
}

/// Energy descriptor of a track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnergyProfile {
    /// Combined energy, 0..1 (absolute scale; the Auto-DJ ranks it within the pool).
    pub energy: f32,
    /// Mean loudness of the main body of the track, dBFS (RMS).
    pub loudness_db: f32,
    /// Brightness: three-band spectral centroid on a log-frequency scale, 0..1.
    pub centroid: f32,
    /// Onsets per second in the main body.
    pub onset_rate: f32,
    /// Share of energy in low (< 200 Hz), mid and high (> 4 kHz) bands; sums to 1.
    pub bands: [f32; 3],
}

/// Everything [`TrackFeatures`] holds, plus the grid it was computed on: when the stored
/// grid changes (re-analysis, grid edit) the features are stale and recomputed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackFeatures {
    pub grid_bpm: Option<f32>,
    pub grid_offset_s: f64,
    /// `None` without a usable beat grid.
    pub meter: Option<Meter>,
    /// `None` for silence.
    pub energy: Option<EnergyProfile>,
}

impl TrackFeatures {
    /// Were these computed on this grid?
    pub fn matches_grid(&self, bpm: Option<f32>, beat_offset_s: f64) -> bool {
        let same_bpm = match (self.grid_bpm, bpm) {
            (None, None) => true,
            (Some(a), Some(b)) => (a - b).abs() < 0.005,
            _ => false,
        };
        same_bpm && (self.grid_offset_s - beat_offset_s).abs() < 1e-4
    }
}
