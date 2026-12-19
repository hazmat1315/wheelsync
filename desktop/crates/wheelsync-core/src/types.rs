//! Deck / mixer state model and musical metadata types shared by every crate.

use std::fmt;

/// Number of decks in the v0 engine.
pub const NUM_DECKS: usize = 2;
/// Hot cue slots per deck.
pub const NUM_HOT_CUES: usize = 8;

/// Deck identifier. Wire encoding: `u8` (0 = A, 1 = B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeckId {
    A = 0,
    B = 1,
}

impl DeckId {
    pub const ALL: [DeckId; NUM_DECKS] = [DeckId::A, DeckId::B];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: u8) -> Option<DeckId> {
        match i {
            0 => Some(DeckId::A),
            1 => Some(DeckId::B),
            _ => None,
        }
    }

    pub fn other(self) -> DeckId {
        match self {
            DeckId::A => DeckId::B,
            DeckId::B => DeckId::A,
        }
    }
}

impl fmt::Display for DeckId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DeckId::A => "A",
            DeckId::B => "B",
        })
    }
}

/// Generates a `u8`-backed enum with `from_u8` for wire decoding.
macro_rules! wire_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $var:ident = $val:expr),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum $name { $($(#[$vm])* $var = $val),+ }

        impl $name {
            pub fn from_u8(v: u8) -> Option<Self> {
                match v { $($val => Some($name::$var),)+ _ => None }
            }
        }
    };
}
pub(crate) use wire_enum;

wire_enum!(
    /// Deck transport buttons.
    TransportAction {
        Play = 0,
        Pause = 1,
        TogglePlay = 2,
        /// CDJ-style cue button pressed.
        CueDown = 3,
        /// CDJ-style cue button released.
        CueUp = 4,
        /// Jump to the start of the track (keeps play state).
        JumpToStart = 5,
    }
);

wire_enum!(
    /// What jog wheel rotation does.
    JogMode {
        /// Outer-ring nudge: temporary tempo bend proportional to rotation speed.
        Bend = 0,
        /// Vinyl mode: the platter directly drives the playhead while touched.
        Scratch = 1,
    }
);

wire_enum!(
    /// EQ bands.
    EqBand { Low = 0, Mid = 1, High = 2 }
);

wire_enum!(
    /// Crossfader curve.
    CrossfaderCurve {
        /// Constant power (cos/sin), no dip in the middle.
        Smooth = 0,
        /// Linear amplitude.
        Linear = 1,
        /// Scratch/cut curve: both channels at full volume except at the very edges.
        Sharp = 2,
    }
);

wire_enum!(
    /// Deck effects.
    FxKind { Echo = 0, Reverb = 1, FilterSweep = 2, BeatLoop = 3 }
);

wire_enum!(
    FxAction {
        Off = 0,
        On = 1,
        Toggle = 2,
        /// Change amount/beats without changing the on/off state.
        SetParams = 3,
    }
);

wire_enum!(
    HotCueAction { Set = 0, Jump = 1, Clear = 2 }
);

wire_enum!(
    LoopAction {
        LoopIn = 0,
        LoopOut = 1,
        Exit = 2,
        Reloop = 3,
        /// Loop `beats` beats starting at the playhead (snapped to the beat grid when known).
        AutoBeat = 4,
        Halve = 5,
        Double = 6,
    }
);

wire_enum!(
    SyncAction {
        /// Match tempo and beat phase to the other deck once.
        BeatMatchOnce = 0,
        /// Keep tempo locked to the other deck.
        Enable = 1,
        Disable = 2,
    }
);

wire_enum!(
    TrackSource { Local = 0, YouTube = 1 }
);

/// Tempo in beats per minute.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Bpm(pub f32);

impl Bpm {
    /// Seconds per beat.
    pub fn beat_seconds(self) -> f64 {
        60.0 / self.0 as f64
    }

    /// Valid range for stored BPM values.
    pub fn is_plausible(self) -> bool {
        self.0.is_finite() && (20.0..=400.0).contains(&self.0)
    }
}

/// Musical key in Camelot notation: number 1..=12, `minor` = "A" column, major = "B".
///
/// Wire encoding (`u8`): `(number - 1) * 2 + (major as u8)`, i.e. 0..=23; 0xFF = unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MusicalKey {
    number: u8,
    major: bool,
}

impl MusicalKey {
    pub const UNKNOWN_WIRE: u8 = 0xFF;

    pub fn new(number: u8, major: bool) -> Option<Self> {
        (1..=12)
            .contains(&number)
            .then_some(MusicalKey { number, major })
    }
    /// Key from its tonic pitch class (0 = C, 1 = C♯ … 11 = B).
    ///
    /// Each Camelot step is a fifth (7 semitones) with C major at 8B; a minor key shares
    /// the number of its relative major, three semitones up.
    pub fn from_tonic(pitch_class: u8, major: bool) -> Self {
        let relative_major = (pitch_class % 12 + if major { 0 } else { 3 }) % 12;
        MusicalKey {
            number: (7 + 7 * relative_major) % 12 + 1,
            major,
        }
    }
    pub fn number(self) -> u8 {
        self.number
    }
    pub fn is_major(self) -> bool {
        self.major
    }
    pub fn to_wire(self) -> u8 {
        (self.number - 1) * 2 + self.major as u8
    }
    pub fn from_wire(v: u8) -> Option<Self> {
        (v < 24).then(|| MusicalKey {
            number: v / 2 + 1,
            major: v % 2 == 1,
        })
    }
    pub fn opt_to_wire(k: Option<Self>) -> u8 {
        k.map_or(Self::UNKNOWN_WIRE, Self::to_wire)
    }
    /// Camelot code like "8A".
    pub fn camelot(self) -> String {
        format!("{}{}", self.number, if self.major { 'B' } else { 'A' })
    }
    pub fn parse_camelot(s: &str) -> Option<Self> {
        let s = s.trim();
        let (num, letter) = s.split_at(s.len().checked_sub(1)?);
        let major = match letter {
            "A" | "a" => false,
            "B" | "b" => true,
            _ => return None,
        };
        Self::new(num.parse().ok()?, major)
    }
    /// Harmonically compatible (same, ±1 on the wheel, or relative major/minor).
    pub fn is_compatible(self, other: MusicalKey) -> bool {
        let d = (self.number as i8 - other.number as i8).rem_euclid(12);
        (self.major == other.major && (d == 0 || d == 1 || d == 11))
            || (self.number == other.number)
    }
}

/// Per-effect state on a deck.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FxSlotState {
    pub enabled: bool,
    /// Dry/wet or depth, 0..=1.
    pub amount: f32,
    /// Tempo-sync length in beats (echo time, sweep period, beat-loop length).
    pub beats: f32,
}

impl Default for FxSlotState {
    fn default() -> Self {
        FxSlotState {
            enabled: false,
            amount: 0.5,
            beats: 1.0,
        }
    }
}

/// Snapshot of one deck's player state (everything except mixer-channel settings).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeckState {
    pub deck: DeckId,
    /// Library track id, `None` when empty.
    pub track_id: Option<u64>,
    pub playing: bool,
    pub position_s: f64,
    pub duration_s: f64,
    /// Effective tempo multiplier from the pitch fader (excluding momentary jog bend).
    pub tempo_ratio: f32,
    /// Pitch fader position -1..=1.
    pub pitch_position: f32,
    /// Pitch fader range in percent (e.g. 8, 16, 50).
    pub pitch_range_pct: u8,
    /// Detected BPM of the track at tempo 1.0.
    pub original_bpm: Option<f32>,
    /// Position of the first beat-grid line, seconds.
    pub beat_offset_s: f64,
    pub key: Option<MusicalKey>,
    pub cue_point_s: f64,
    pub hot_cues: [Option<f64>; NUM_HOT_CUES],
    pub loop_in_s: Option<f64>,
    pub loop_out_s: Option<f64>,
    pub loop_active: bool,
    pub sync_enabled: bool,
    pub jog_touched: bool,
    pub fx: [FxSlotState; 4],
}

impl DeckState {
    pub fn empty(deck: DeckId) -> Self {
        DeckState {
            deck,
            track_id: None,
            playing: false,
            position_s: 0.0,
            duration_s: 0.0,
            tempo_ratio: 1.0,
            pitch_position: 0.0,
            pitch_range_pct: 8,
            original_bpm: None,
            beat_offset_s: 0.0,
            key: None,
            cue_point_s: 0.0,
            hot_cues: [None; NUM_HOT_CUES],
            loop_in_s: None,
            loop_out_s: None,
            loop_active: false,
            sync_enabled: false,
            jog_touched: false,
            fx: [FxSlotState::default(); 4],
        }
    }

    /// Current effective BPM (track BPM × tempo ratio).
    pub fn effective_bpm(&self) -> Option<f32> {
        self.original_bpm.map(|b| b * self.tempo_ratio)
    }
}

/// Mixer channel strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelState {
    /// Channel (volume) fader 0..=1.
    pub fader: f32,
    /// Trim gain in dB, -12..=+12.
    pub trim_db: f32,
    /// EQ gains in dB indexed by [`EqBand`]; -26 = kill, max +6.
    pub eq_db: [f32; 3],
    /// Filter knob -1 (low-pass) .. 0 (off) .. +1 (high-pass).
    pub filter: f32,
    /// Sent to the headphone cue bus.
    pub cue: bool,
}

impl Default for ChannelState {
    fn default() -> Self {
        ChannelState {
            fader: 1.0,
            trim_db: 0.0,
            eq_db: [0.0; 3],
            filter: 0.0,
            cue: false,
        }
    }
}

/// Whole-mixer snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixerState {
    /// -1 = full deck A, +1 = full deck B.
    pub crossfader: f32,
    pub curve: CrossfaderCurve,
    pub master_volume: f32,
    /// Headphone mix 0 = cue only, 1 = master only.
    pub headphone_mix: f32,
    pub channels: [ChannelState; NUM_DECKS],
}

impl Default for MixerState {
    fn default() -> Self {
        MixerState {
            crossfader: 0.0,
            curve: CrossfaderCurve::Smooth,
            master_volume: 0.8,
            headphone_mix: 0.0,
            channels: [ChannelState::default(); NUM_DECKS],
        }
    }
}

/// Peak meters (linear 0..=1+), sent ~30 Hz.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Meters {
    pub deck: [f32; NUM_DECKS],
    pub master_l: f32,
    pub master_r: f32,
}

/// One waveform column: peak amplitude and per-band energy, each scaled to 0..=255.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WaveBin {
    pub peak: u8,
    pub low: u8,
    pub mid: u8,
    pub high: u8,
}

/// Stored result of analysing a track: constant-tempo beat grid and key. `None` means the
/// analysis ran and found nothing (e.g. beatless or atonal material).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TrackAnalysis {
    pub bpm: Option<f32>,
    /// Time of a beat-grid line, seconds; grid = offset + k·60/bpm.
    pub beat_offset_s: f64,
    pub key: Option<MusicalKey>,
    /// Where the music starts, seconds: the first beat-grid line at or after the first
    /// audible onset (or that onset when there is no grid; 0 for silence). "Jump to start"
    /// and track load put the playhead here. `None` = not computed yet (analysed before
    /// this existed); it is filled in from the audio on the next load.
    pub start_offset_s: Option<f64>,
}

/// Library track summary as exposed to controllers.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackSummary {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub duration_ms: u32,
    pub bpm: Option<f32>,
    pub key: Option<MusicalKey>,
    pub source: TrackSource,
}

/// Every control-surface operation. These map 1:1 to wire messages in the 0x01xx range
/// and are also what the desktop UI sends to the engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ControlEvent {
    Transport {
        deck: DeckId,
        action: TransportAction,
    },
    JogTouch {
        deck: DeckId,
        touched: bool,
    },
    /// Relative platter rotation in revolutions (positive = clockwise/forward).
    Jog {
        deck: DeckId,
        mode: JogMode,
        delta_revs: f32,
    },
    Pitch {
        deck: DeckId,
        position: f32,
        range_pct: u8,
    },
    Seek {
        deck: DeckId,
        position_s: f64,
    },
    Crossfader {
        position: f32,
    },
    CrossfaderCurve {
        curve: CrossfaderCurve,
    },
    ChannelFader {
        deck: DeckId,
        value: f32,
    },
    Trim {
        deck: DeckId,
        gain_db: f32,
    },
    Eq {
        deck: DeckId,
        band: EqBand,
        gain_db: f32,
    },
    Filter {
        deck: DeckId,
        value: f32,
    },
    MasterVolume {
        value: f32,
    },
    HeadphoneCue {
        deck: DeckId,
        enabled: bool,
    },
    HeadphoneMix {
        value: f32,
    },
    Fx {
        deck: DeckId,
        kind: FxKind,
        action: FxAction,
        amount: f32,
        beats: f32,
    },
    HotCue {
        deck: DeckId,
        index: u8,
        action: HotCueAction,
    },
    Loop {
        deck: DeckId,
        action: LoopAction,
        beats: f32,
    },
    Sync {
        deck: DeckId,
        action: SyncAction,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_wire_roundtrip_and_camelot() {
        for v in 0..24u8 {
            let k = MusicalKey::from_wire(v).unwrap();
            assert_eq!(k.to_wire(), v);
            assert_eq!(MusicalKey::parse_camelot(&k.camelot()), Some(k));
        }
        assert!(MusicalKey::from_wire(24).is_none());
        assert_eq!(MusicalKey::opt_to_wire(None), 0xFF);
        let a8 = MusicalKey::parse_camelot("8A").unwrap();
        assert!(a8.is_compatible(MusicalKey::parse_camelot("9A").unwrap()));
        assert!(a8.is_compatible(MusicalKey::parse_camelot("8B").unwrap()));
        assert!(a8.is_compatible(MusicalKey::parse_camelot("7A").unwrap()));
        assert!(!a8.is_compatible(MusicalKey::parse_camelot("10A").unwrap()));
        assert!(
            MusicalKey::parse_camelot("12A")
                .unwrap()
                .is_compatible(MusicalKey::parse_camelot("1A").unwrap())
        );
    }

    #[test]
    fn camelot_from_tonic() {
        for (pc, major, code) in [
            (0, true, "8B"),   // C
            (7, true, "9B"),   // G
            (5, true, "7B"),   // F
            (4, true, "12B"),  // E
            (9, false, "8A"),  // Am
            (4, false, "9A"),  // Em
            (0, false, "5A"),  // Cm
            (8, false, "1A"),  // G♯m
            (11, true, "1B"),  // B
            (1, false, "12A"), // C♯m
        ] {
            assert_eq!(MusicalKey::from_tonic(pc, major).camelot(), code);
        }
    }

    #[test]
    fn deck_ids() {
        assert_eq!(DeckId::from_index(1), Some(DeckId::B));
        assert_eq!(DeckId::A.other(), DeckId::B);
        assert!(DeckId::from_index(2).is_none());
    }
}
