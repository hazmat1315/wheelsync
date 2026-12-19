//! One deck: sample-accurate playhead over an in-memory track.
//!
//! Positions are kept in *source* frames as `f64`. The per-output-frame increment is
//! `rate = (source_sr / output_sr) × tempo_ratio × (1 + jog_bend)`, and samples are read
//! with 4-point cubic Hermite interpolation. That makes tempo a plain resample in v0
//! (pitch follows tempo, like a turntable without key-lock). Upgrade path: replace
//! `read_frame`'s resampler with a time-stretcher (e.g. Signalsmith Stretch or
//! Rubber Band) to provide key-lock without touching the deck logic.

use crate::decode::AudioBuffer;
use crate::stream::StreamBuffer;
use std::sync::Arc;
use wheelsync_core::*;

/// Seconds of audio per platter revolution (33⅓ RPM vinyl).
pub const SECONDS_PER_REV: f64 = 1.8;
/// Tempo bend added per revolution of the jog ring in bend mode (decays back to 0).
pub const BEND_PER_REV: f32 = 1.0;
/// Bend decay time constant.
const BEND_DECAY_S: f32 = 0.08;
/// Scratch follower time constant: playhead chases the platter with ~10 ms lag.
const SCRATCH_LAG_S: f64 = 0.010;
/// Tempo assumed for beat-relative operations on tracks without a detected BPM.
const FALLBACK_BPM: f64 = 120.0;
/// Pitch fader ranges, in percent, tried in order when sync needs a wider range.
pub const PITCH_RANGES: [u8; 4] = [8, 16, 50, 100];

/// Length of the crossfade when a deck's audio is replaced under the playhead (stream →
/// downloaded file). The two sources carry the same samples, so this only hides a click if
/// they differ slightly (e.g. a different encode of the same video).
pub const REPLACE_FADE_S: f64 = 0.005;

/// The samples a deck plays: fully decoded, or a stream still arriving.
#[derive(Debug, Clone)]
pub enum DeckAudio {
    Full(Arc<AudioBuffer>),
    Stream(Arc<StreamBuffer>),
}

impl From<Arc<AudioBuffer>> for DeckAudio {
    fn from(a: Arc<AudioBuffer>) -> Self {
        DeckAudio::Full(a)
    }
}

impl DeckAudio {
    pub fn sample_rate(&self) -> u32 {
        match self {
            DeckAudio::Full(a) => a.sample_rate,
            DeckAudio::Stream(s) => s.sample_rate(),
        }
    }

    /// Length in frames (for a stream: as far as it is known).
    pub fn frames(&self) -> f64 {
        match self {
            DeckAudio::Full(a) => a.frames() as f64,
            DeckAudio::Stream(s) => s.frames_hint() as f64,
        }
    }

    pub fn is_stream(&self) -> bool {
        matches!(self, DeckAudio::Stream(_))
    }

    /// The frame at `pos`, or `None` if a stream has not delivered it yet.
    #[inline]
    fn read(&self, pos: f64) -> Option<(f32, f32)> {
        match self {
            DeckAudio::Full(a) => Some(Deck::read_frame(a, pos)),
            DeckAudio::Stream(s) => s.read_frame(pos),
        }
    }
}

/// A track loaded onto a deck.
#[derive(Debug, Clone)]
pub struct DeckTrack {
    pub audio: DeckAudio,
    pub track_id: u64,
    pub bpm: Option<f32>,
    pub beat_offset_s: f64,
    pub key: Option<MusicalKey>,
    /// Where the music starts (first downbeat), seconds. Load and JumpToStart go here.
    pub start_s: f64,
    /// Stored hot cues to restore, seconds.
    pub hot_cues: [Option<f64>; NUM_HOT_CUES],
}

pub struct Deck {
    id: DeckId,
    out_sr: u32,
    track: Option<DeckTrack>,
    pos: f64,
    /// The track's musical start (frames): where load, the default cue and JumpToStart put
    /// the playhead. Literal 0 is still reachable with `Seek { position_s: 0.0 }`.
    start: f64,
    playing: bool,
    pitch_position: f32,
    pitch_range_pct: u8,
    cue_point: f64,
    cue_preview: bool,
    hot_cues: [Option<f64>; NUM_HOT_CUES],
    loop_in: Option<f64>,
    loop_out: Option<f64>,
    loop_active: bool,
    pub(crate) sync_enabled: bool,
    jog_touched: bool,
    scratch_target: f64,
    bend: f32,
    fx: [FxSlotState; 4],
    /// Audio being faded out after [`Deck::replace_audio`]: (source, its frames per frame
    /// of the new source, fade frames left).
    fade: Option<(DeckAudio, f64, u32)>,
    fade_len: u32,
    /// Faded-out audio waiting to be freed off the audio thread.
    retired: Option<DeckAudio>,
    /// The playhead is waiting for stream data.
    stalled: bool,
}

#[inline]
pub(crate) fn hermite(xm1: f32, x0: f32, x1: f32, x2: f32, t: f32) -> f32 {
    let c1 = 0.5 * (x1 - xm1);
    let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
    let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
    ((c3 * t + c2) * t + c1) * t + x0
}

impl Deck {
    pub fn new(id: DeckId, out_sr: u32) -> Self {
        Deck {
            id,
            out_sr,
            track: None,
            pos: 0.0,
            start: 0.0,
            playing: false,
            pitch_position: 0.0,
            pitch_range_pct: PITCH_RANGES[0],
            cue_point: 0.0,
            cue_preview: false,
            hot_cues: [None; NUM_HOT_CUES],
            loop_in: None,
            loop_out: None,
            loop_active: false,
            sync_enabled: false,
            jog_touched: false,
            scratch_target: 0.0,
            bend: 0.0,
            fx: [FxSlotState::default(); 4],
            fade: None,
            fade_len: ((REPLACE_FADE_S * out_sr as f64) as u32).max(1),
            retired: None,
            stalled: false,
        }
    }

    /// Load a track; returns the previous one so the caller can free it off the audio thread.
    pub fn load(&mut self, track: DeckTrack) -> Option<DeckTrack> {
        let (hot_cues, start_s) = (track.hot_cues, track.start_s);
        let old = self.track.replace(track);
        let (sr, total) = (self.src_sr(), self.frames_total());
        self.start = Self::start_frames(start_s, sr, total);
        self.pos = self.start;
        self.playing = false;
        self.cue_point = self.start;
        self.cue_preview = false;
        self.hot_cues = hot_cues.map(|c| c.map(|s| (s * sr).clamp(0.0, total)));
        self.loop_in = None;
        self.loop_out = None;
        self.loop_active = false;
        self.fx[FxKind::BeatLoop as usize].enabled = false;
        self.bend = 0.0;
        self.scratch_target = self.start;
        self.stalled = false;
        self.retire_fade();
        old
    }

    /// Swap the audio under the playhead for the same track from another source (the
    /// downloaded file replacing the stream) without interrupting playback. Positions —
    /// playhead, cue, hot cues, loop — keep their time; they are rescaled if the sample
    /// rates differ. Grid and key come from `new`. Returns `new` back if the deck holds a
    /// different track (or none).
    pub fn replace_audio(&mut self, new: DeckTrack) -> Result<(), Box<DeckTrack>> {
        let Some(cur) = self.track.as_mut() else {
            return Err(Box::new(new));
        };
        if cur.track_id != new.track_id {
            return Err(Box::new(new));
        }
        let ratio = new.audio.sample_rate() as f64 / cur.audio.sample_rate() as f64;
        let new_total = new.audio.frames();
        let scale = |f: f64| (f * ratio).clamp(0.0, new_total);
        self.pos = scale(self.pos);
        self.scratch_target = scale(self.scratch_target);
        self.cue_point = scale(self.cue_point);
        self.hot_cues = self.hot_cues.map(|c| c.map(scale));
        self.loop_in = self.loop_in.map(scale);
        self.loop_out = self.loop_out.map(scale);
        // The new source's analysis may place the start elsewhere (a stream has none); the
        // playhead and cue point stay put.
        self.start = Self::start_frames(new.start_s, new.audio.sample_rate() as f64, new_total);
        let old_audio = std::mem::replace(&mut cur.audio, new.audio);
        cur.start_s = new.start_s;
        cur.bpm = new.bpm;
        cur.beat_offset_s = new.beat_offset_s;
        cur.key = new.key;
        self.retire_fade();
        self.fade = Some((old_audio, 1.0 / ratio, self.fade_len));
        self.stalled = false;
        Ok(())
    }

    fn retire_fade(&mut self) {
        if let Some((a, _, _)) = self.fade.take() {
            // If an earlier one is still waiting, it is dropped here; the engine collects
            // retired audio every block, so that only happens on back-to-back replaces.
            self.retired = Some(a);
        }
    }

    /// Audio the deck no longer reads, to be freed off the audio thread.
    pub fn take_retired(&mut self) -> Option<DeckAudio> {
        self.retired.take()
    }

    /// Waiting for stream data at the playhead.
    pub fn is_stalled(&self) -> bool {
        self.stalled
    }

    pub fn unload(&mut self) -> Option<DeckTrack> {
        let old = self.track.take();
        self.load_reset_empty();
        old
    }

    fn start_frames(start_s: f64, sr: f64, total: f64) -> f64 {
        if start_s.is_finite() {
            (start_s * sr).clamp(0.0, total)
        } else {
            0.0
        }
    }

    fn load_reset_empty(&mut self) {
        self.pos = 0.0;
        self.start = 0.0;
        self.playing = false;
        self.cue_preview = false;
        self.loop_active = false;
        self.loop_in = None;
        self.loop_out = None;
        self.hot_cues = [None; NUM_HOT_CUES];
    }

    pub fn id(&self) -> DeckId {
        self.id
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }
    pub fn position_frames(&self) -> f64 {
        self.pos
    }
    pub fn track(&self) -> Option<&DeckTrack> {
        self.track.as_ref()
    }
    /// Hot cue position in seconds of track time.
    pub fn hot_cue_s(&self, index: usize) -> Option<f64> {
        self.hot_cues.get(index)?.map(|f| f / self.src_sr())
    }

    fn src_sr(&self) -> f64 {
        self.track
            .as_ref()
            .map_or(self.out_sr as f64, |t| t.audio.sample_rate() as f64)
    }

    fn frames_total(&self) -> f64 {
        self.track.as_ref().map_or(0.0, |t| t.audio.frames())
    }

    pub fn tempo_ratio(&self) -> f32 {
        1.0 + self.pitch_position * self.pitch_range_pct as f32 / 100.0
    }

    /// Tempo including momentary jog bend.
    pub fn effective_tempo(&self) -> f32 {
        self.tempo_ratio() * (1.0 + self.bend)
    }

    pub fn track_bpm(&self) -> Option<f32> {
        self.track.as_ref().and_then(|t| t.bpm).filter(|b| *b > 0.0)
    }

    pub fn effective_bpm(&self) -> Option<f32> {
        self.track_bpm().map(|b| b * self.tempo_ratio())
    }

    fn beat_frames(&self) -> f64 {
        let bpm = self.track_bpm().map_or(FALLBACK_BPM, |b| b as f64);
        60.0 / bpm * self.src_sr()
    }

    fn beat_offset_frames(&self) -> f64 {
        self.track
            .as_ref()
            .map_or(0.0, |t| t.beat_offset_s * self.src_sr())
    }

    /// Position within the current beat, 0..1 (None without a BPM).
    pub fn beat_phase(&self) -> Option<f64> {
        self.track_bpm()?;
        Some(((self.pos - self.beat_offset_frames()) / self.beat_frames()).rem_euclid(1.0))
    }

    /// Nearest beat-grid line to `pos` (identity when BPM unknown).
    fn snap_to_beat(&self, pos: f64) -> f64 {
        if self.track_bpm().is_none() {
            return pos;
        }
        let bf = self.beat_frames();
        let off = self.beat_offset_frames();
        (off + ((pos - off) / bf).round() * bf).max(0.0)
    }

    /// Set the tempo ratio, widening the pitch range if needed. Returns false if even the
    /// widest range cannot reach it.
    pub fn set_tempo_ratio(&mut self, ratio: f32) -> bool {
        let pct = (ratio - 1.0) * 100.0;
        let range = if pct.abs() <= self.pitch_range_pct as f32 {
            self.pitch_range_pct
        } else {
            match PITCH_RANGES.iter().find(|r| pct.abs() <= **r as f32) {
                Some(r) => *r,
                None => return false,
            }
        };
        self.pitch_range_pct = range;
        self.pitch_position = (pct / range as f32).clamp(-1.0, 1.0);
        true
    }

    /// Shift the playhead by a fraction of a beat (used for phase sync).
    pub fn shift_beats(&mut self, beats: f64) {
        self.pos = (self.pos + beats * self.beat_frames()).clamp(0.0, self.frames_total());
    }

    fn seek_frames(&mut self, f: f64) {
        self.pos = f.clamp(0.0, self.frames_total());
        self.scratch_target = self.pos;
    }

    /// Apply a deck-scoped control event. Mixer and sync events are handled by the engine.
    pub fn apply(&mut self, ev: &ControlEvent) {
        use ControlEvent as C;
        let loaded = self.track.is_some();
        match *ev {
            C::Transport { action, .. } if loaded => self.transport(action),
            C::JogTouch { touched, .. } => {
                self.jog_touched = touched;
                self.scratch_target = self.pos;
            }
            C::Jog {
                mode, delta_revs, ..
            } if loaded && delta_revs.is_finite() => {
                let delta_frames = delta_revs as f64 * SECONDS_PER_REV * self.src_sr();
                if self.jog_touched && mode == JogMode::Scratch {
                    self.scratch_target =
                        (self.scratch_target + delta_frames).clamp(0.0, self.frames_total());
                } else if self.playing {
                    self.bend = (self.bend + delta_revs * BEND_PER_REV).clamp(-0.9, 0.9);
                } else {
                    // Paused: the jog searches through the track.
                    self.seek_frames(self.pos + delta_frames);
                }
            }
            C::Pitch {
                position,
                range_pct,
                ..
            } if position.is_finite() => {
                self.pitch_position = position.clamp(-1.0, 1.0);
                self.pitch_range_pct = range_pct.clamp(1, 100);
                self.sync_enabled = false;
            }
            C::Seek { position_s, .. } if loaded && position_s.is_finite() => {
                self.seek_frames(position_s * self.src_sr());
            }
            C::HotCue { index, action, .. } if loaded && (index as usize) < NUM_HOT_CUES => {
                let i = index as usize;
                match action {
                    HotCueAction::Set => self.hot_cues[i] = Some(self.pos),
                    // Pressing an empty pad stores the current position (Serato/rekordbox
                    // performance-pad behaviour); a stored pad jumps, keeping play state.
                    HotCueAction::Jump => match self.hot_cues[i] {
                        Some(p) => self.seek_frames(p),
                        None => self.hot_cues[i] = Some(self.pos),
                    },
                    HotCueAction::Clear => self.hot_cues[i] = None,
                }
            }
            C::Loop { action, beats, .. } if loaded => self.loop_action(action, beats),
            C::Fx {
                kind,
                action,
                amount,
                beats,
                ..
            } => self.fx_action(kind, action, amount, beats),
            _ => {}
        }
    }

    fn transport(&mut self, action: TransportAction) {
        match action {
            TransportAction::Play => {
                self.playing = true;
                // Play while cue is held keeps playing after the cue button is released.
                self.cue_preview = false;
            }
            TransportAction::Pause => {
                self.playing = false;
                self.cue_preview = false;
            }
            TransportAction::TogglePlay => {
                let p = !self.playing;
                self.transport(if p {
                    TransportAction::Play
                } else {
                    TransportAction::Pause
                });
            }
            TransportAction::CueDown => {
                if self.playing {
                    // CDJ: cue while playing returns to the cue point and stops.
                    self.playing = false;
                    self.seek_frames(self.cue_point);
                } else if (self.pos - self.cue_point).abs() < 1.0 {
                    // At the cue point: preview while held.
                    self.playing = true;
                    self.cue_preview = true;
                } else {
                    // Paused elsewhere: store a new cue point here.
                    self.cue_point = self.pos;
                }
            }
            TransportAction::CueUp => {
                if self.cue_preview {
                    self.cue_preview = false;
                    self.playing = false;
                    self.seek_frames(self.cue_point);
                }
            }
            TransportAction::JumpToStart => self.seek_frames(self.start),
        }
    }

    fn loop_action(&mut self, action: LoopAction, beats: f32) {
        match action {
            LoopAction::LoopIn => {
                self.loop_in = Some(self.pos);
                self.loop_out = None;
                self.loop_active = false;
            }
            LoopAction::LoopOut => {
                if let Some(i) = self.loop_in
                    && self.pos > i
                {
                    self.loop_out = Some(self.pos);
                    self.loop_active = true;
                    self.wrap_loop();
                }
            }
            LoopAction::Exit => {
                self.loop_active = false;
                self.fx[FxKind::BeatLoop as usize].enabled = false;
            }
            LoopAction::Reloop => {
                if let (Some(i), Some(_)) = (self.loop_in, self.loop_out) {
                    self.loop_active = true;
                    self.seek_frames(i);
                }
            }
            LoopAction::AutoBeat => {
                let beats = if beats.is_finite() && beats > 0.0 {
                    beats as f64
                } else {
                    4.0
                };
                let start = self.snap_to_beat(self.pos);
                let end = (start + beats * self.beat_frames()).min(self.frames_total());
                if end > start {
                    self.loop_in = Some(start);
                    self.loop_out = Some(end);
                    self.loop_active = true;
                    if self.pos >= end {
                        self.seek_frames(start);
                    }
                }
            }
            LoopAction::Halve | LoopAction::Double => {
                if let (Some(i), Some(o)) = (self.loop_in, self.loop_out) {
                    let len = o - i;
                    let new_len = if action == LoopAction::Halve {
                        len / 2.0
                    } else {
                        len * 2.0
                    };
                    if new_len >= 1.0 {
                        self.loop_out = Some((i + new_len).min(self.frames_total()));
                        let bl = &mut self.fx[FxKind::BeatLoop as usize].beats;
                        *bl = if action == LoopAction::Halve {
                            *bl / 2.0
                        } else {
                            *bl * 2.0
                        };
                        self.wrap_loop();
                    }
                }
            }
        }
    }

    fn fx_action(&mut self, kind: FxKind, action: FxAction, amount: f32, beats: f32) {
        let slot = &mut self.fx[kind as usize];
        if amount.is_finite() {
            slot.amount = amount.clamp(0.0, 1.0);
        }
        if beats.is_finite() && beats > 0.0 {
            slot.beats = beats.clamp(1.0 / 32.0, 64.0);
        }
        let enable = match action {
            FxAction::On => true,
            FxAction::Off => false,
            FxAction::Toggle => !slot.enabled,
            FxAction::SetParams => return,
        };
        slot.enabled = enable;
        if kind == FxKind::BeatLoop && self.track.is_some() {
            let b = slot.beats;
            if enable {
                self.loop_action(LoopAction::AutoBeat, b);
            } else {
                self.loop_active = false;
            }
            self.fx[FxKind::BeatLoop as usize].enabled = enable && self.loop_active;
        }
    }

    fn wrap_loop(&mut self) {
        if let (true, Some(i), Some(o)) = (self.loop_active, self.loop_in, self.loop_out)
            && self.pos >= o
        {
            let len = o - i;
            self.pos = i + (self.pos - o) % len;
        }
    }

    #[inline]
    fn read_frame(audio: &AudioBuffer, pos: f64) -> (f32, f32) {
        let i = pos.floor() as isize;
        let t = (pos - i as f64) as f32;
        let s = &audio.samples;
        let n = (s.len() / 2) as isize;
        let at = |k: isize, ch: usize| {
            if k >= 0 && k < n {
                s[k as usize * 2 + ch]
            } else {
                0.0
            }
        };
        if t == 0.0 {
            return (at(i, 0), at(i, 1));
        }
        (
            hermite(at(i - 1, 0), at(i, 0), at(i + 1, 0), at(i + 2, 0), t),
            hermite(at(i - 1, 1), at(i, 1), at(i + 1, 1), at(i + 2, 1), t),
        )
    }

    /// Render `out.len() / 2` frames of raw deck audio (pre-mixer) and advance the playhead.
    pub fn render(&mut self, out: &mut [f32]) {
        let n = out.len() / 2;
        let scratching = self.jog_touched;
        let Some(track) = self.track.as_ref() else {
            out.fill(0.0);
            return;
        };
        let audio = track.audio.clone(); // refcount bump only; no allocation
        if let DeckAudio::Stream(s) = &audio
            && s.read_frame(self.pos).is_none()
        {
            // Paused on a part that has not arrived (e.g. after a seek): fetch it now.
            s.request(self.pos.max(0.0) as u64);
        }
        if !self.playing && !scratching && self.bend == 0.0 {
            out.fill(0.0);
            self.stalled = false;
            return;
        }
        let total = audio.frames();
        let base = audio.sample_rate() as f64 / self.out_sr as f64;
        let normal_rate = base * self.tempo_ratio() as f64 * (1.0 + self.bend as f64);
        let lag = SCRATCH_LAG_S * self.out_sr as f64;
        self.stalled = false;
        for fr in out.as_chunks_mut::<2>().0 {
            let rate = if scratching {
                (self.scratch_target - self.pos) / lag
            } else if self.playing {
                normal_rate
            } else {
                0.0
            };
            if rate == 0.0 {
                fr[0] = 0.0;
                fr[1] = 0.0;
                continue;
            }
            let Some((mut l, mut r)) = audio.read(self.pos) else {
                // Stream underrun: hold the position, play silence, ask for the data.
                if let DeckAudio::Stream(s) = &audio {
                    s.request(self.pos.max(0.0) as u64);
                }
                self.stalled = true;
                fr[0] = 0.0;
                fr[1] = 0.0;
                continue;
            };
            if let Some((old, scale, left)) = self.fade.as_mut() {
                let g = *left as f32 / self.fade_len as f32;
                let (ol, or) = old.read(self.pos * *scale).unwrap_or((l, r));
                l = l * (1.0 - g) + ol * g;
                r = r * (1.0 - g) + or * g;
                *left -= 1;
            }
            if matches!(self.fade, Some((_, _, 0))) {
                self.retire_fade();
            }
            fr[0] = l;
            fr[1] = r;
            self.pos += rate;
            if rate > 0.0 {
                self.wrap_loop();
            }
            if self.pos >= total {
                self.pos = total;
                self.playing = false;
                self.cue_preview = false;
            } else if self.pos < 0.0 {
                self.pos = 0.0;
            }
        }
        let dt = n as f32 / self.out_sr as f32;
        self.bend *= (-dt / BEND_DECAY_S).exp();
        if self.bend.abs() < 1e-4 {
            self.bend = 0.0;
        }
    }

    pub fn state(&self) -> DeckState {
        let sr = self.src_sr();
        let to_s = |f: f64| f / sr;
        let mut fx = self.fx;
        fx[FxKind::BeatLoop as usize].enabled &= self.loop_active;
        DeckState {
            deck: self.id,
            track_id: self.track.as_ref().map(|t| t.track_id),
            playing: self.playing,
            position_s: to_s(self.pos),
            duration_s: to_s(self.frames_total()),
            tempo_ratio: self.tempo_ratio(),
            pitch_position: self.pitch_position,
            pitch_range_pct: self.pitch_range_pct,
            original_bpm: self.track_bpm(),
            beat_offset_s: self.track.as_ref().map_or(0.0, |t| t.beat_offset_s),
            key: self.track.as_ref().and_then(|t| t.key),
            cue_point_s: to_s(self.cue_point),
            hot_cues: self.hot_cues.map(|c| c.map(to_s)),
            loop_in_s: self.loop_in.map(to_s),
            loop_out_s: self.loop_out.map(to_s),
            loop_active: self.loop_active,
            sync_enabled: self.sync_enabled,
            jog_touched: self.jog_touched,
            fx,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 1000;

    /// Ramp track: sample k has value k/frames on both channels.
    fn ramp(frames: usize, bpm: Option<f32>) -> DeckTrack {
        let samples = (0..frames).flat_map(|k| [k as f32, k as f32]).collect();
        DeckTrack {
            audio: DeckAudio::Full(Arc::new(AudioBuffer {
                sample_rate: SR,
                samples,
            })),
            track_id: 1,
            bpm,
            beat_offset_s: 0.0,
            key: None,
            start_s: 0.0,
            hot_cues: [None; NUM_HOT_CUES],
        }
    }

    fn deck(frames: usize, bpm: Option<f32>) -> Deck {
        let mut d = Deck::new(DeckId::A, SR);
        d.load(ramp(frames, bpm));
        d
    }

    fn t(d: &mut Deck, action: TransportAction) {
        d.apply(&ControlEvent::Transport {
            deck: DeckId::A,
            action,
        });
    }

    fn render(d: &mut Deck, frames: usize) -> Vec<f32> {
        let mut buf = vec![0.0; frames * 2];
        d.render(&mut buf);
        buf
    }

    #[test]
    fn paused_deck_is_silent_and_static() {
        let mut d = deck(10_000, None);
        assert!(render(&mut d, 100).iter().all(|x| *x == 0.0));
        assert_eq!(d.position_frames(), 0.0);
    }

    #[test]
    fn plays_sample_exact_at_unity_rate() {
        let mut d = deck(10_000, None);
        t(&mut d, TransportAction::Play);
        let out = render(&mut d, 100);
        for k in 0..100 {
            assert_eq!(out[k * 2], k as f32);
            assert_eq!(out[k * 2 + 1], k as f32);
        }
        assert_eq!(d.position_frames(), 100.0);
    }

    #[test]
    fn tempo_and_sample_rate_conversion_scale_the_rate() {
        let mut d = deck(100_000, None);
        d.apply(&ControlEvent::Pitch {
            deck: DeckId::A,
            position: 1.0,
            range_pct: 8,
        });
        assert!((d.tempo_ratio() - 1.08).abs() < 1e-6);
        t(&mut d, TransportAction::Play);
        render(&mut d, 1000);
        assert!((d.position_frames() - 1080.0).abs() < 1e-3);
        // Output at 2 kHz from a 1 kHz source advances half a source frame per output frame.
        let mut d2 = Deck::new(DeckId::B, 2000);
        d2.load(ramp(10_000, None));
        d2.apply(&ControlEvent::Transport {
            deck: DeckId::B,
            action: TransportAction::Play,
        });
        let out = render(&mut d2, 4);
        assert_eq!(d2.position_frames(), 2.0);
        // Away from the track edge (which pads with zeros), Hermite interpolation
        // reproduces a linear ramp exactly.
        assert_eq!(&out[4..8], &[1.0, 1.0, 1.5, 1.5]);
    }

    #[test]
    fn load_and_jump_to_start_use_the_first_downbeat() {
        let mut track = ramp(10_000, Some(120.0));
        track.start_s = 2.5; // frame 2500
        track.hot_cues[0] = Some(1.0);
        let mut d = Deck::new(DeckId::A, SR);
        d.load(track);
        // Load parks the playhead and the default cue on the start, not on 0.
        assert_eq!(d.position_frames(), 2500.0);
        assert_eq!(d.state().cue_point_s, 2.5);
        // Hot cues are their own thing.
        assert_eq!(d.state().hot_cues[0], Some(1.0));

        t(&mut d, TransportAction::Play);
        render(&mut d, 1000);
        t(&mut d, TransportAction::JumpToStart);
        assert_eq!(d.position_frames(), 2500.0);
        assert!(d.is_playing(), "JumpToStart keeps the play state");
        // Literal 0 stays reachable with a seek.
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 0.0,
        });
        assert_eq!(d.position_frames(), 0.0);
        // CUE while playing returns to the (start) cue point.
        t(&mut d, TransportAction::CueDown);
        assert_eq!((d.position_frames(), d.is_playing()), (2500.0, false));

        // A start past the end, or garbage, is clamped / ignored.
        let mut track = ramp(1000, None);
        track.start_s = 99.0;
        d.load(track);
        assert_eq!(d.position_frames(), 1000.0);
        let mut track = ramp(1000, None);
        track.start_s = f64::NAN;
        d.load(track);
        assert_eq!(d.position_frames(), 0.0);
        // Unloading forgets the start.
        d.unload();
        d.load(ramp(1000, None));
        t(&mut d, TransportAction::JumpToStart);
        assert_eq!(d.position_frames(), 0.0);
    }

    #[test]
    fn replacing_audio_updates_the_start_without_moving_the_playhead() {
        // A stream has no analysis (start 0); the downloaded file brings one.
        let mut d = deck(10_000, None);
        t(&mut d, TransportAction::Play);
        render(&mut d, 300);
        let mut file = ramp(10_000, Some(120.0));
        file.start_s = 1.5;
        d.replace_audio(file).unwrap();
        assert_eq!(d.position_frames(), 300.0);
        assert_eq!(d.state().cue_point_s, 0.0);
        t(&mut d, TransportAction::JumpToStart);
        assert_eq!(d.position_frames(), 1500.0);
    }

    #[test]
    fn stops_at_end_of_track() {
        let mut d = deck(50, None);
        t(&mut d, TransportAction::Play);
        let out = render(&mut d, 80);
        assert!(!d.is_playing());
        assert_eq!(d.position_frames(), 50.0);
        assert_eq!(out[49 * 2], 49.0);
        assert!(out[60 * 2..].iter().all(|x| *x == 0.0));
    }

    #[test]
    fn manual_loop_wraps_sample_accurately() {
        let mut d = deck(10_000, None);
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 0.1,
        }); // frame 100
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::LoopIn,
            beats: 0.0,
        });
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 0.11,
        }); // frame 110
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::LoopOut,
            beats: 0.0,
        });
        assert!(d.state().loop_active);
        t(&mut d, TransportAction::Play);
        let out = render(&mut d, 25);
        let left: Vec<f32> = out.chunks(2).map(|f| f[0]).collect();
        // Setting loop-out at the playhead wraps immediately to loop-in.
        assert_eq!(
            &left[..12],
            &[
                100.0, 101.0, 102.0, 103.0, 104.0, 105.0, 106.0, 107.0, 108.0, 109.0, 100.0, 101.0
            ]
        );
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::Exit,
            beats: 0.0,
        });
        let p = d.position_frames();
        render(&mut d, 50);
        assert_eq!(d.position_frames(), p + 50.0);
    }

    #[test]
    fn auto_beat_loop_snaps_to_grid_and_halves() {
        // 120 BPM at 1 kHz → 500 frames per beat.
        let mut d = deck(100_000, Some(120.0));
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 1.03,
        }); // frame 1030 → snaps to 1000
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::AutoBeat,
            beats: 2.0,
        });
        let s = d.state();
        assert_eq!(s.loop_in_s, Some(1.0));
        assert_eq!(s.loop_out_s, Some(2.0));
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::Halve,
            beats: 0.0,
        });
        assert_eq!(d.state().loop_out_s, Some(1.5));
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::Double,
            beats: 0.0,
        });
        d.apply(&ControlEvent::Loop {
            deck: DeckId::A,
            action: LoopAction::Double,
            beats: 0.0,
        });
        assert_eq!(d.state().loop_out_s, Some(3.0));
        t(&mut d, TransportAction::Play);
        render(&mut d, 5000);
        let p = d.position_frames();
        assert!((1000.0..3000.0).contains(&p), "position {p} escaped loop");
    }

    #[test]
    fn beat_loop_fx_engages_and_exits_loop() {
        let mut d = deck(100_000, Some(120.0));
        d.apply(&ControlEvent::Fx {
            deck: DeckId::A,
            kind: FxKind::BeatLoop,
            action: FxAction::On,
            amount: 1.0,
            beats: 1.0,
        });
        let s = d.state();
        assert!(s.loop_active && s.fx[3].enabled);
        assert_eq!(s.loop_out_s, Some(0.5));
        d.apply(&ControlEvent::Fx {
            deck: DeckId::A,
            kind: FxKind::BeatLoop,
            action: FxAction::Toggle,
            amount: 1.0,
            beats: 1.0,
        });
        let s = d.state();
        assert!(!s.loop_active && !s.fx[3].enabled);
    }

    #[test]
    fn hot_cues_set_jump_clear() {
        let mut d = deck(10_000, None);
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 2.0,
        });
        d.apply(&ControlEvent::HotCue {
            deck: DeckId::A,
            index: 3,
            action: HotCueAction::Set,
        });
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 5.0,
        });
        // Jump on empty pad stores.
        d.apply(&ControlEvent::HotCue {
            deck: DeckId::A,
            index: 0,
            action: HotCueAction::Jump,
        });
        assert_eq!(d.state().hot_cues[0], Some(5.0));
        d.apply(&ControlEvent::HotCue {
            deck: DeckId::A,
            index: 3,
            action: HotCueAction::Jump,
        });
        assert_eq!(d.position_frames(), 2000.0);
        d.apply(&ControlEvent::HotCue {
            deck: DeckId::A,
            index: 3,
            action: HotCueAction::Clear,
        });
        assert_eq!(d.state().hot_cues[3], None);
    }

    #[test]
    fn cdj_cue_semantics() {
        let mut d = deck(100_000, None);
        // Paused away from cue: CueDown sets cue point.
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 3.0,
        });
        t(&mut d, TransportAction::CueDown);
        t(&mut d, TransportAction::CueUp);
        assert_eq!(d.state().cue_point_s, 3.0);
        assert!(!d.is_playing());
        // At cue: hold previews, release returns.
        t(&mut d, TransportAction::CueDown);
        assert!(d.is_playing());
        render(&mut d, 500);
        assert_eq!(d.position_frames(), 3500.0);
        t(&mut d, TransportAction::CueUp);
        assert!(!d.is_playing());
        assert_eq!(d.position_frames(), 3000.0);
        // Hold cue, press play, release: keeps playing.
        t(&mut d, TransportAction::CueDown);
        t(&mut d, TransportAction::Play);
        t(&mut d, TransportAction::CueUp);
        assert!(d.is_playing());
        render(&mut d, 100);
        // Cue while playing: back to cue and stop.
        t(&mut d, TransportAction::CueDown);
        assert!(!d.is_playing());
        assert_eq!(d.position_frames(), 3000.0);
    }

    #[test]
    fn scratch_follows_platter() {
        let mut d = deck(100_000, None);
        d.apply(&ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 10.0,
        });
        t(&mut d, TransportAction::Play);
        d.apply(&ControlEvent::JogTouch {
            deck: DeckId::A,
            touched: true,
        });
        // Touching holds the record even though the deck is "playing".
        render(&mut d, 200);
        assert_eq!(d.position_frames(), 10_000.0);
        // Back-spin a quarter revolution = 0.45 s = 450 frames.
        d.apply(&ControlEvent::Jog {
            deck: DeckId::A,
            mode: JogMode::Scratch,
            delta_revs: -0.25,
        });
        render(&mut d, 500);
        assert!(
            (d.position_frames() - 9550.0).abs() < 1.0,
            "pos {}",
            d.position_frames()
        );
        // Release: normal playback resumes from there.
        d.apply(&ControlEvent::JogTouch {
            deck: DeckId::A,
            touched: false,
        });
        let p = d.position_frames();
        render(&mut d, 100);
        assert!((d.position_frames() - (p + 100.0)).abs() < 1e-9);
    }

    #[test]
    fn jog_bends_when_playing_and_searches_when_paused() {
        let mut d = deck(100_000, None);
        d.apply(&ControlEvent::Jog {
            deck: DeckId::A,
            mode: JogMode::Bend,
            delta_revs: 0.5,
        });
        assert_eq!(d.position_frames(), 900.0); // 0.5 rev × 1.8 s × 1 kHz
        t(&mut d, TransportAction::Play);
        d.apply(&ControlEvent::Jog {
            deck: DeckId::A,
            mode: JogMode::Bend,
            delta_revs: 0.1,
        });
        render(&mut d, 100);
        let advanced = d.position_frames() - 900.0;
        assert!(
            (advanced - 110.0).abs() < 1e-3,
            "bent block advanced {advanced}"
        );
        // Bend decays.
        for _ in 0..20 {
            render(&mut d, 100);
        }
        let p = d.position_frames();
        render(&mut d, 100);
        assert!((d.position_frames() - p - 100.0).abs() < 0.1);
    }

    #[test]
    fn tempo_ratio_widens_range_for_sync() {
        let mut d = deck(1000, Some(120.0));
        assert!(d.set_tempo_ratio(1.05));
        assert_eq!(d.pitch_range_pct, 8);
        assert!(d.set_tempo_ratio(1.12));
        assert_eq!(d.pitch_range_pct, 16);
        assert!((d.tempo_ratio() - 1.12).abs() < 1e-6);
        assert!(!d.set_tempo_ratio(2.5));
    }

    #[test]
    fn unloaded_deck_ignores_transport() {
        let mut d = Deck::new(DeckId::A, SR);
        t(&mut d, TransportAction::Play);
        assert!(!d.is_playing());
        assert!(render(&mut d, 10).iter().all(|x| *x == 0.0));
    }
}
