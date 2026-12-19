//! Auto-DJ settings: every tunable the panel exposes, kept in `autodj.conf` in the data
//! directory (`key = value`, `#` comments, same style as `tools.conf`). A separate file so the
//! Auto-DJ never rewrites the main settings file and needs no database migration.
//!
//! Unknown keys and unparsable values fall back to the defaults; saving rewrites the file.

use std::path::Path;

/// File name, in the data directory.
pub const SETTINGS_FILE: &str = "autodj.conf";

/// Shape of the set: what energy the picker aims for as the set goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetArc {
    /// Start low, build steadily to high.
    #[default]
    WarmUp,
    /// Climb quickly, hold high, ease off at the very end.
    Peak,
    /// Settle from medium down to low.
    Chill,
    /// Keep the energy of whatever is playing.
    Steady,
    /// The user's own curve ([`AutoDjSettings::custom_arc`]).
    Custom,
}

impl SetArc {
    pub const ALL: [SetArc; 5] = [
        SetArc::WarmUp,
        SetArc::Peak,
        SetArc::Chill,
        SetArc::Steady,
        SetArc::Custom,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SetArc::WarmUp => "warm-up",
            SetArc::Peak => "peak",
            SetArc::Chill => "chill",
            SetArc::Steady => "steady",
            SetArc::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SetArc::WarmUp => "Warm-up",
            SetArc::Peak => "Peak time",
            SetArc::Chill => "Chill",
            SetArc::Steady => "Steady",
            SetArc::Custom => "Custom",
        }
    }

    fn parse(s: &str) -> Option<SetArc> {
        SetArc::ALL.into_iter().find(|a| a.name() == s)
    }
}

/// How strictly keys must match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyStrictness {
    /// Same key or its relative major/minor only.
    Exact,
    /// Also one step around the Camelot wheel (a perfect fifth up or down).
    #[default]
    Normal,
    /// Also two steps and the "energy boost" diagonal (e.g. 8A → 9B).
    Loose,
}

impl KeyStrictness {
    pub const ALL: [KeyStrictness; 3] = [
        KeyStrictness::Exact,
        KeyStrictness::Normal,
        KeyStrictness::Loose,
    ];

    pub fn name(self) -> &'static str {
        match self {
            KeyStrictness::Exact => "exact",
            KeyStrictness::Normal => "normal",
            KeyStrictness::Loose => "loose",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            KeyStrictness::Exact => "Exact",
            KeyStrictness::Normal => "Normal",
            KeyStrictness::Loose => "Loose",
        }
    }

    fn parse(s: &str) -> Option<KeyStrictness> {
        KeyStrictness::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// Transition style setting: one style, or a different one each time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StyleChoice {
    Fixed(crate::script::Style),
    /// Pick per transition (deterministic per track pair, never the same twice running).
    #[default]
    Surprise,
}

impl StyleChoice {
    pub fn all() -> Vec<StyleChoice> {
        let mut v: Vec<StyleChoice> = crate::script::Style::ALL
            .into_iter()
            .map(StyleChoice::Fixed)
            .collect();
        v.push(StyleChoice::Surprise);
        v
    }

    pub fn name(self) -> &'static str {
        match self {
            StyleChoice::Fixed(s) => s.name(),
            StyleChoice::Surprise => "surprise",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StyleChoice::Fixed(s) => s.label(),
            StyleChoice::Surprise => "Surprise me",
        }
    }

    fn parse(s: &str) -> Option<StyleChoice> {
        StyleChoice::all().into_iter().find(|c| c.name() == s)
    }
}

/// Where candidate tracks come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueueSource {
    #[default]
    Library,
    /// A crate (playlist), by id.
    Crate(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoDjSettings {
    pub arc: SetArc,
    /// Energy targets (0..1) spread evenly over the set, for [`SetArc::Custom`].
    pub custom_arc: Vec<f32>,
    /// Planned length of the set; the arc is stretched over it (then holds its last value).
    pub set_minutes: u32,
    /// Length of a blend, in bars (4 beats).
    pub transition_bars: u32,
    /// Transitions start only on multiples of this many bars of the playing track (8/16/32).
    pub phrase_bars: u32,
    pub style: StyleChoice,
    pub key_strictness: KeyStrictness,
    /// Largest tempo change (percent) the picker will ask the sync engine to make.
    pub bpm_window_pct: f32,
    /// When nothing fits [`Self::bpm_window_pct`], may the picker go further (doubled
    /// window, then any tempo)? Off: never — the queue runs dry instead.
    pub allow_tempo_jumps: bool,
    /// Don't pick any of the last this-many tracks played.
    pub recent_tracks: u32,
    /// Upcoming tracks to keep planned.
    pub queue_len: u32,
    pub source: QueueSource,
    /// Relative importance of key, tempo and energy in the score.
    pub weight_key: f32,
    pub weight_bpm: f32,
    pub weight_energy: f32,
    /// After a blend, glide the new track back to its own tempo over this many bars
    /// (0 = keep the tempo it was synced to).
    pub tempo_return_bars: u32,
}

impl Default for AutoDjSettings {
    fn default() -> Self {
        AutoDjSettings {
            arc: SetArc::default(),
            custom_arc: vec![0.3, 0.5, 0.7, 0.9, 0.6],
            set_minutes: 60,
            transition_bars: 16,
            phrase_bars: 32,
            style: StyleChoice::default(),
            key_strictness: KeyStrictness::default(),
            bpm_window_pct: 6.0,
            allow_tempo_jumps: false,
            recent_tracks: 50,
            queue_len: 5,
            source: QueueSource::default(),
            weight_key: 1.0,
            weight_bpm: 0.7,
            weight_energy: 0.6,
            tempo_return_bars: 16,
        }
    }
}

/// Choices offered for phrase and transition lengths.
pub const PHRASE_CHOICES: [u32; 3] = [8, 16, 32];
pub const TRANSITION_CHOICES: [u32; 5] = [4, 8, 16, 32, 64];

impl AutoDjSettings {
    /// Clamp everything into the range the planner and scheduler handle.
    pub fn sanitized(mut self) -> Self {
        if !PHRASE_CHOICES.contains(&self.phrase_bars) {
            self.phrase_bars = 32;
        }
        self.transition_bars = self.transition_bars.clamp(1, 64);
        self.set_minutes = self.set_minutes.clamp(5, 24 * 60);
        self.bpm_window_pct = finite_or(self.bpm_window_pct, 6.0).clamp(0.5, 25.0);
        self.recent_tracks = self.recent_tracks.min(10_000);
        self.queue_len = self.queue_len.clamp(1, 20);
        for w in [
            &mut self.weight_key,
            &mut self.weight_bpm,
            &mut self.weight_energy,
        ] {
            *w = finite_or(*w, 1.0).clamp(0.0, 5.0);
        }
        self.custom_arc.retain(|v| v.is_finite());
        for v in &mut self.custom_arc {
            *v = v.clamp(0.0, 1.0);
        }
        if self.custom_arc.is_empty() {
            self.custom_arc = AutoDjSettings::default().custom_arc;
        }
        self.tempo_return_bars = self.tempo_return_bars.min(256);
        self
    }

    pub fn parse(text: &str) -> AutoDjSettings {
        let mut s = AutoDjSettings::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            let num = |d: f32| v.parse::<f32>().unwrap_or(d);
            let int = |d: u32| v.parse::<u32>().unwrap_or(d);
            match k.as_str() {
                "arc" => s.arc = SetArc::parse(v).unwrap_or(s.arc),
                "custom_arc" => s.custom_arc = parse_curve(v),
                "set_minutes" => s.set_minutes = int(s.set_minutes),
                "transition_bars" => s.transition_bars = int(s.transition_bars),
                "phrase_bars" => s.phrase_bars = int(s.phrase_bars),
                "style" => s.style = StyleChoice::parse(v).unwrap_or(s.style),
                "key_strictness" => {
                    s.key_strictness = KeyStrictness::parse(v).unwrap_or(s.key_strictness)
                }
                "bpm_window_pct" => s.bpm_window_pct = num(s.bpm_window_pct),
                "allow_tempo_jumps" => {
                    s.allow_tempo_jumps = match v.to_ascii_lowercase().as_str() {
                        "true" | "yes" | "on" | "1" => true,
                        "false" | "no" | "off" | "0" => false,
                        _ => s.allow_tempo_jumps,
                    }
                }
                "recent_tracks" => s.recent_tracks = int(s.recent_tracks),
                "queue_len" => s.queue_len = int(s.queue_len),
                "source" => {
                    s.source = match v.strip_prefix("crate:") {
                        Some(id) => id.parse().map_or(s.source, QueueSource::Crate),
                        None => QueueSource::Library,
                    }
                }
                "weight_key" => s.weight_key = num(s.weight_key),
                "weight_bpm" => s.weight_bpm = num(s.weight_bpm),
                "weight_energy" => s.weight_energy = num(s.weight_energy),
                "tempo_return_bars" => s.tempo_return_bars = int(s.tempo_return_bars),
                _ => {}
            }
        }
        s.sanitized()
    }

    pub fn to_text(&self) -> String {
        let curve = format_curve(&self.custom_arc);
        let source = match self.source {
            QueueSource::Library => "library".to_owned(),
            QueueSource::Crate(id) => format!("crate:{id}"),
        };
        format!(
            "# Wheelsync Auto-DJ settings (edited from the Auto-DJ panel)\n\
             arc = {}\ncustom_arc = {curve}\nset_minutes = {}\ntransition_bars = {}\n\
             phrase_bars = {}\nstyle = {}\nkey_strictness = {}\nbpm_window_pct = {}\n\
             allow_tempo_jumps = {}\nrecent_tracks = {}\nqueue_len = {}\nsource = {source}\n\
             weight_key = {}\nweight_bpm = {}\nweight_energy = {}\ntempo_return_bars = {}\n",
            self.arc.name(),
            self.set_minutes,
            self.transition_bars,
            self.phrase_bars,
            self.style.name(),
            self.key_strictness.name(),
            self.bpm_window_pct,
            self.allow_tempo_jumps,
            self.recent_tracks,
            self.queue_len,
            self.weight_key,
            self.weight_bpm,
            self.weight_energy,
            self.tempo_return_bars,
        )
    }

    /// Read `path`; missing or unreadable gives the defaults.
    pub fn load(path: &Path) -> AutoDjSettings {
        std::fs::read_to_string(path)
            .map(|t| AutoDjSettings::parse(&t))
            .unwrap_or_default()
    }

    /// Write via a temporary file and rename, so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("conf.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, path)
    }
}

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() { v } else { d }
}

/// `"0.3, 0.5, 0.8"` → points (invalid entries dropped).
pub fn parse_curve(s: &str) -> Vec<f32> {
    s.split([',', ' '])
        .filter_map(|p| p.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0))
        .collect()
}

pub fn format_curve(points: &[f32]) -> String {
    points
        .iter()
        .map(|v| format!("{v:.2}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Style;

    #[test]
    fn round_trips_through_text_and_file() {
        let s = AutoDjSettings {
            arc: SetArc::Custom,
            custom_arc: vec![0.2, 0.9, 0.4],
            set_minutes: 90,
            transition_bars: 32,
            phrase_bars: 16,
            style: StyleChoice::Fixed(Style::EchoOut),
            key_strictness: KeyStrictness::Loose,
            bpm_window_pct: 4.5,
            allow_tempo_jumps: true,
            recent_tracks: 20,
            queue_len: 8,
            source: QueueSource::Crate(42),
            weight_key: 2.0,
            weight_bpm: 0.5,
            weight_energy: 0.0,
            tempo_return_bars: 0,
        };
        assert_eq!(AutoDjSettings::parse(&s.to_text()), s);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE);
        assert_eq!(AutoDjSettings::load(&path), AutoDjSettings::default());
        s.save(&path).unwrap();
        assert_eq!(AutoDjSettings::load(&path), s);
    }

    #[test]
    fn junk_falls_back_to_defaults_and_values_are_clamped() {
        let s = AutoDjSettings::parse(
            "arc = sideways\nphrase_bars = 12\nbpm_window_pct = NaN\nqueue_len = 999\n\
             custom_arc = a, b\nweight_key = -3\nsource = crate:x\nallow_tempo_jumps = maybe\n",
        );
        let d = AutoDjSettings::default();
        assert_eq!(s.arc, d.arc);
        assert_eq!(s.phrase_bars, 32);
        assert_eq!(s.bpm_window_pct, 6.0);
        assert_eq!(s.queue_len, 20);
        assert_eq!(s.custom_arc, d.custom_arc);
        assert_eq!(s.weight_key, 0.0);
        assert_eq!(s.source, QueueSource::Library);
        assert!(!s.allow_tempo_jumps);
    }
}
