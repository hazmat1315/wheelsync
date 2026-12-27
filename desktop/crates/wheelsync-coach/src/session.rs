//! A recorded practice session: the master WAV, the per-deck mixer timeline, the tracks
//! that were played and the control-event log (human vs Auto-DJ).
//!
//! On disk, a session directory holds `mix.wav`, `timeline.tsv` (one row per
//! [`TIMELINE_STEP_S`]) and `session.json` (tracks, events, recording gaps), so a session
//! can be analysed again later (e.g. after a `SCORING_VERSION` bump) without the library.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use wheelsync_audio::output::{BitDepth, Recording, TIMELINE_STEP_S, TimelineFrame};
use wheelsync_audio::{DeckFrame, InputSource, LoggedEvent, TrackMeta};
use wheelsync_core::{ControlEvent, DeckId, MusicalKey, NUM_DECKS, TrackFeatures};

pub const WAV_FILE: &str = "mix.wav";
pub const TIMELINE_FILE: &str = "timeline.tsv";
pub const SESSION_FILE: &str = "session.json";
pub const REPORT_FILE: &str = "report.md";

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad session file: {0}")]
    Format(String),
}

/// What the coach needs to know about a track that was played.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackRef {
    pub track_id: u64,
    pub title: String,
    pub artist: String,
    pub bpm: Option<f32>,
    /// A beat-grid line, seconds of track time.
    pub beat_offset_s: f64,
    pub key: Option<MusicalKey>,
    /// Beat 1 of bar 1 of the music, when the track's meter is known (else bars count
    /// from the grid line, 4 beats each).
    pub phrase_origin_s: Option<f64>,
    pub beats_per_bar: u32,
}

impl TrackRef {
    /// From a deck's track metadata and its stored features (meter), as the Auto-DJ reads
    /// them.
    pub fn from_meta(meta: &TrackMeta, features: Option<&TrackFeatures>) -> TrackRef {
        let info = wheelsync_autodj::phrase::DeckInfo::from_meta(meta, features);
        TrackRef {
            track_id: meta.track_id,
            title: meta.title.clone(),
            artist: meta.artist.clone(),
            bpm: meta.bpm,
            beat_offset_s: meta.beat_offset_s,
            key: meta.key,
            phrase_origin_s: info.phrase_origin_s,
            beats_per_bar: info.beats_per_bar,
        }
    }

    pub fn label(&self) -> String {
        if self.artist.trim().is_empty() {
            self.title.clone()
        } else {
            format!("{} — {}", self.artist, self.title)
        }
    }
}

/// One logged control event, in recording time.
#[derive(Debug, Clone, PartialEq)]
pub struct CoachEvent {
    pub t_s: f64,
    pub human: bool,
    /// `crossfader`, `fader`, `trim`, `eq`, `jog`, `pitch`, `sync`, `transport`, …
    pub kind: String,
    pub deck: Option<DeckId>,
    pub payload: Value,
}

/// `(kind, deck, payload)` of a control event, for the log.
pub fn describe_event(ev: &ControlEvent) -> (&'static str, Option<DeckId>, Value) {
    use ControlEvent as C;
    match *ev {
        C::Transport { deck, action } => (
            "transport",
            Some(deck),
            json!({"action": format!("{action:?}")}),
        ),
        C::JogTouch { deck, touched } => ("jog_touch", Some(deck), json!({"touched": touched})),
        C::Jog {
            deck, delta_revs, ..
        } => ("jog", Some(deck), json!({"revs": delta_revs})),
        C::Pitch {
            deck,
            position,
            range_pct,
        } => (
            "pitch",
            Some(deck),
            json!({"position": position, "range_pct": range_pct}),
        ),
        C::Seek { deck, position_s } => ("seek", Some(deck), json!({"position_s": position_s})),
        C::Crossfader { position } => ("crossfader", None, json!({"position": position})),
        C::CrossfaderCurve { curve } => (
            "crossfader_curve",
            None,
            json!({"curve": format!("{curve:?}")}),
        ),
        C::ChannelFader { deck, value } => ("fader", Some(deck), json!({"value": value})),
        C::Trim { deck, gain_db } => ("trim", Some(deck), json!({"db": gain_db})),
        C::Eq {
            deck,
            band,
            gain_db,
        } => (
            "eq",
            Some(deck),
            json!({"band": format!("{band:?}"), "db": gain_db}),
        ),
        C::Filter { deck, value } => ("filter", Some(deck), json!({"value": value})),
        C::MasterVolume { value } => ("master", None, json!({"value": value})),
        C::HeadphoneCue { deck, enabled } => {
            ("headphone_cue", Some(deck), json!({"enabled": enabled}))
        }
        C::HeadphoneMix { value } => ("headphone_mix", None, json!({"value": value})),
        C::Fx {
            deck, kind, action, ..
        } => (
            "fx",
            Some(deck),
            json!({"kind": format!("{kind:?}"), "action": format!("{action:?}")}),
        ),
        C::HotCue {
            deck,
            index,
            action,
        } => (
            "hot_cue",
            Some(deck),
            json!({"index": index, "action": format!("{action:?}")}),
        ),
        C::Loop {
            deck,
            action,
            beats,
        } => (
            "loop",
            Some(deck),
            json!({"action": format!("{action:?}"), "beats": beats}),
        ),
        C::Sync { deck, action } => ("sync", Some(deck), json!({"action": format!("{action:?}")})),
    }
}

impl CoachEvent {
    /// A logged engine event placed on the recording's clock.
    pub fn from_logged(e: &LoggedEvent, engine_start_frame: u64, sample_rate: u32) -> CoachEvent {
        let (kind, deck, payload) = describe_event(&e.event);
        CoachEvent {
            t_s: (e.frame as f64 - engine_start_frame as f64) / sample_rate.max(1) as f64,
            human: e.source == InputSource::Human,
            kind: kind.into(),
            deck,
            payload,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "t": self.t_s,
            "human": self.human,
            "kind": self.kind,
            "deck": self.deck.map(|d| d.index()),
            "payload": self.payload,
        })
    }

    fn from_json(v: &Value) -> Option<CoachEvent> {
        Some(CoachEvent {
            t_s: v.get("t")?.as_f64()?,
            human: v.get("human")?.as_bool()?,
            kind: v.get("kind")?.as_str()?.to_owned(),
            deck: v
                .get("deck")
                .and_then(Value::as_u64)
                .and_then(|d| DeckId::from_index(d as u8)),
            payload: v.get("payload").cloned().unwrap_or(Value::Null),
        })
    }
}

fn track_to_json(t: &TrackRef) -> Value {
    json!({
        "id": t.track_id,
        "title": t.title,
        "artist": t.artist,
        "bpm": t.bpm,
        "beat_offset_s": t.beat_offset_s,
        "key": t.key.map(|k| k.camelot()),
        "phrase_origin_s": t.phrase_origin_s,
        "beats_per_bar": t.beats_per_bar,
    })
}

fn track_from_json(v: &Value) -> Option<TrackRef> {
    Some(TrackRef {
        track_id: v.get("id")?.as_u64()?,
        title: v.get("title")?.as_str()?.to_owned(),
        artist: v.get("artist")?.as_str().unwrap_or("").to_owned(),
        bpm: v.get("bpm").and_then(Value::as_f64).map(|b| b as f32),
        beat_offset_s: v.get("beat_offset_s")?.as_f64()?,
        key: v
            .get("key")
            .and_then(Value::as_str)
            .and_then(MusicalKey::parse_camelot),
        phrase_origin_s: v.get("phrase_origin_s").and_then(Value::as_f64),
        beats_per_bar: v.get("beats_per_bar").and_then(Value::as_u64).unwrap_or(4) as u32,
    })
}

/// A practice session ready for analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub dir: PathBuf,
    pub sample_rate: u32,
    pub bits: BitDepth,
    pub duration_s: f64,
    pub timeline: Vec<TimelineFrame>,
    /// Recorder dropouts (filled with silence), seconds.
    pub gaps: Vec<(f64, f64)>,
    pub tracks: Vec<TrackRef>,
    pub events: Vec<CoachEvent>,
    pub reached_limit: bool,
    /// Set for a recording imported from another DJ app ("score any mix"): no timeline,
    /// no tracks, no events — the analysis works from the audio (and any source tracks).
    pub import: Option<ImportInfo>,
}

/// A source track the user says was played in an imported mix (for alignment).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceTrack {
    pub path: PathBuf,
    /// The Wheelsync library track at that path, if any (enables solo playback and the
    /// per-pair history).
    pub library_id: Option<u64>,
    pub title: String,
    pub artist: String,
}

impl SourceTrack {
    pub fn label(&self) -> String {
        if self.artist.trim().is_empty() {
            self.title.clone()
        } else {
            format!("{} — {}", self.artist, self.title)
        }
    }
}

/// Where an imported session came from.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportInfo {
    /// The original file's name (shown in reports; the path stays local).
    pub file_name: String,
    /// The original file (the session keeps its own converted copy as `mix.wav`).
    pub original_path: PathBuf,
    pub sources: Vec<SourceTrack>,
}

impl ImportInfo {
    fn to_json(&self) -> Value {
        json!({
            "file_name": self.file_name,
            "original_path": self.original_path.to_string_lossy(),
            "sources": self.sources.iter().map(|s| json!({
                "path": s.path.to_string_lossy(),
                "library_id": s.library_id,
                "title": s.title,
                "artist": s.artist,
            })).collect::<Vec<_>>(),
        })
    }

    fn from_json(v: &Value) -> Option<ImportInfo> {
        Some(ImportInfo {
            file_name: v.get("file_name")?.as_str()?.to_owned(),
            original_path: PathBuf::from(v.get("original_path")?.as_str()?),
            sources: v
                .get("sources")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| {
                            Some(SourceTrack {
                                path: PathBuf::from(s.get("path")?.as_str()?),
                                library_id: s.get("library_id").and_then(Value::as_u64),
                                title: s.get("title")?.as_str()?.to_owned(),
                                artist: s
                                    .get("artist")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

impl Session {
    pub fn from_recording(
        dir: &Path,
        rec: Recording,
        tracks: Vec<TrackRef>,
        logged: &[LoggedEvent],
    ) -> Session {
        let events = logged
            .iter()
            .map(|e| CoachEvent::from_logged(e, rec.engine_start_frame, rec.sample_rate))
            .filter(|e| e.t_s >= -1.0)
            .collect();
        Session {
            dir: dir.to_owned(),
            sample_rate: rec.sample_rate,
            bits: rec.bits,
            duration_s: rec.duration_s(),
            timeline: rec.timeline,
            gaps: rec.gaps,
            tracks,
            events,
            reached_limit: rec.reached_limit,
            import: None,
        }
    }

    pub fn wav_path(&self) -> PathBuf {
        self.dir.join(WAV_FILE)
    }

    pub fn track(&self, id: Option<u64>) -> Option<&TrackRef> {
        let id = id?;
        self.tracks.iter().find(|t| t.track_id == id)
    }

    pub fn step_s(&self) -> f64 {
        TIMELINE_STEP_S
    }

    /// Write `timeline.tsv` and `session.json` next to the WAV.
    pub fn save(&self) -> Result<(), SessionError> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(
            self.dir.join(TIMELINE_FILE),
            timeline_to_tsv(&self.timeline),
        )?;
        let meta = json!({
            "format": 1,
            "sample_rate": self.sample_rate,
            "bits": self.bits.bits(),
            "duration_s": self.duration_s,
            "reached_limit": self.reached_limit,
            "gaps": self.gaps.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
            "tracks": self.tracks.iter().map(track_to_json).collect::<Vec<_>>(),
            "events": self.events.iter().map(CoachEvent::to_json).collect::<Vec<_>>(),
            "import": self.import.as_ref().map(ImportInfo::to_json),
        });
        std::fs::write(
            self.dir.join(SESSION_FILE),
            serde_json::to_string_pretty(&meta).expect("json"),
        )?;
        Ok(())
    }

    pub fn load(dir: &Path) -> Result<Session, SessionError> {
        let bad = |m: &str| SessionError::Format(m.to_owned());
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(SESSION_FILE))?)
            .map_err(|e| SessionError::Format(e.to_string()))?;
        let timeline = timeline_from_tsv(&std::fs::read_to_string(dir.join(TIMELINE_FILE))?)
            .ok_or_else(|| bad("timeline.tsv"))?;
        let arr = |k: &str| {
            meta.get(k)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        Ok(Session {
            dir: dir.to_owned(),
            sample_rate: meta
                .get("sample_rate")
                .and_then(Value::as_u64)
                .ok_or_else(|| bad("sample_rate"))? as u32,
            bits: meta
                .get("bits")
                .and_then(Value::as_u64)
                .and_then(|b| BitDepth::from_bits(b as u32))
                .ok_or_else(|| bad("bits"))?,
            duration_s: meta
                .get("duration_s")
                .and_then(Value::as_f64)
                .ok_or_else(|| bad("duration_s"))?,
            reached_limit: meta
                .get("reached_limit")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            gaps: arr("gaps")
                .iter()
                .filter_map(|g| Some((g.get(0)?.as_f64()?, g.get(1)?.as_f64()?)))
                .collect(),
            tracks: arr("tracks").iter().filter_map(track_from_json).collect(),
            events: arr("events")
                .iter()
                .filter_map(CoachEvent::from_json)
                .collect(),
            import: meta.get("import").and_then(ImportInfo::from_json),
            timeline,
        })
    }
}

const DECK_COLS: usize = 8;

fn timeline_to_tsv(timeline: &[TimelineFrame]) -> String {
    let mut out = String::with_capacity(timeline.len() * 96 + 128);
    out.push_str("t\tmaster_peak");
    for d in ["a", "b"] {
        for c in [
            "track", "playing", "pos", "tempo", "gain", "trim", "eq_low", "peak",
        ] {
            out.push_str(&format!("\t{d}_{c}"));
        }
    }
    out.push('\n');
    for f in timeline {
        // `{}` prints the shortest text that parses back to the same float.
        out.push_str(&format!("{}\t{}", f.t_s, f.master_peak));
        for d in &f.decks {
            out.push_str(&format!(
                "\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                d.track_id.map_or(-1, |t| t as i64),
                d.playing as u8,
                d.position_s,
                d.tempo_ratio,
                d.gain,
                d.trim_db,
                d.eq_low_db,
                d.peak
            ));
        }
        out.push('\n');
    }
    out
}

fn timeline_from_tsv(text: &str) -> Option<Vec<TimelineFrame>> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let v: Vec<&str> = line.split('\t').collect();
        if v.len() != 2 + DECK_COLS * NUM_DECKS {
            return None;
        }
        let f = |i: usize| v[i].parse::<f64>().ok();
        let g = |i: usize| v[i].parse::<f32>().ok();
        let mut decks = [DeckFrame::default(); NUM_DECKS];
        for (d, deck) in decks.iter_mut().enumerate() {
            let b = 2 + d * DECK_COLS;
            let id: i64 = v[b].parse().ok()?;
            *deck = DeckFrame {
                track_id: (id >= 0).then_some(id as u64),
                playing: v[b + 1] == "1",
                position_s: f(b + 2)?,
                tempo_ratio: g(b + 3)?,
                gain: g(b + 4)?,
                trim_db: g(b + 5)?,
                eq_low_db: g(b + 6)?,
                peak: g(b + 7)?,
            };
        }
        out.push(TimelineFrame {
            t_s: f(0)?,
            master_peak: g(1)?,
            decks,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trips_through_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let frame = |t: f64| TimelineFrame {
            t_s: t,
            master_peak: 0.5,
            decks: [
                DeckFrame {
                    track_id: Some(4),
                    playing: true,
                    position_s: 10.0 + t,
                    tempo_ratio: 1.02,
                    gain: 0.7,
                    trim_db: -3.0,
                    eq_low_db: -26.0,
                    peak: 0.25,
                },
                DeckFrame::default(),
            ],
        };
        let s = Session {
            dir: dir.path().to_owned(),
            sample_rate: 48_000,
            bits: BitDepth::Pcm24,
            duration_s: 0.1,
            timeline: vec![frame(0.0), frame(0.05)],
            gaps: vec![(0.01, 0.02)],
            tracks: vec![TrackRef {
                track_id: 4,
                title: "T".into(),
                artist: String::new(),
                bpm: Some(128.0),
                beat_offset_s: 0.25,
                key: MusicalKey::parse_camelot("8A"),
                phrase_origin_s: Some(0.25),
                beats_per_bar: 4,
            }],
            events: vec![CoachEvent {
                t_s: 0.03,
                human: true,
                kind: "jog".into(),
                deck: Some(DeckId::B),
                payload: json!({"revs": 0.1}),
            }],
            reached_limit: false,
            import: Some(ImportInfo {
                file_name: "set.mp3".into(),
                original_path: PathBuf::from("/music/set.mp3"),
                sources: vec![SourceTrack {
                    path: PathBuf::from("/music/a.flac"),
                    library_id: Some(7),
                    title: "A".into(),
                    artist: "Someone".into(),
                }],
            }),
        };
        s.save().unwrap();
        let back = Session::load(dir.path()).unwrap();
        assert_eq!(back, s);
        assert_eq!(s.track(Some(4)).unwrap().label(), "T");
        assert!(s.track(Some(5)).is_none());
    }

    #[test]
    fn events_are_described_and_placed_on_the_recording_clock() {
        let e = LoggedEvent {
            frame: 48_000 * 3,
            source: InputSource::Automation,
            event: ControlEvent::ChannelFader {
                deck: DeckId::B,
                value: 0.5,
            },
        };
        let c = CoachEvent::from_logged(&e, 48_000, 48_000);
        assert_eq!(c.t_s, 2.0);
        assert!(!c.human);
        assert_eq!((c.kind.as_str(), c.deck), ("fader", Some(DeckId::B)));
        assert_eq!(c.payload["value"], 0.5);
    }
}
