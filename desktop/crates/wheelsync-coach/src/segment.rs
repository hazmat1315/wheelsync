//! Transition detection from the recording's mixer timeline.
//!
//! The engine logged, every [`TIMELINE_STEP_S`], what each deck sent into the master
//! (playing, channel gain, peak level). That makes segmentation exact rather than
//! inferred from mixed audio:
//!
//! 1. A deck is **audible** while it plays, its channel gain (fader × crossfader side) is
//!    at least [`AUDIBLE_GAIN`] and its contribution peaks above [`AUDIBLE_PEAK`] within
//!    half a second.
//! 2. The **dominant** deck is the louder audible one (with a 3 dB hysteresis so two
//!    decks at similar level don't flicker). Runs of one dominant deck+track shorter than
//!    [`MIN_RUN_S`] (scratches, quick cuts) are ignored.
//! 3. Each change of dominant deck/track is a **transition**. Its crossover point is the
//!    switch (where the faders crossed). Its window runs from the incoming deck becoming
//!    audible to the outgoing deck going silent (a **blend**), or — when they never
//!    overlapped — from the outgoing deck going silent to the incoming deck starting (a
//!    **cut**, possibly with a gap of silence).
//! 4. Each transition gets a *pre* context (outgoing track alone, up to [`CONTEXT_S`]
//!    before the window) and a *post* context (incoming alone, up to [`CONTEXT_S`] after),
//!    never reaching into a neighbouring transition.

use wheelsync_audio::output::{TIMELINE_STEP_S, TimelineFrame};
use wheelsync_core::DeckId;

/// Channel gain below which a deck counts as faded out (−20 dB).
pub const AUDIBLE_GAIN: f32 = 0.1;
/// Contribution to the master below which a deck counts as silent (≈ −50 dBFS).
pub const AUDIBLE_PEAK: f32 = 0.003;
/// Shortest dominant run that counts as a track being "on".
pub const MIN_RUN_S: f64 = 4.0;
/// Longest pre/post context, seconds.
pub const CONTEXT_S: f64 = 20.0;
/// Level smoothing window (± seconds) for audibility.
const SMOOTH_S: f64 = 0.5;
/// Hysteresis between two audible decks, as a level ratio (3 dB).
const HYSTERESIS: f32 = 1.41;

/// One detected transition. Times are recording seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub index: usize,
    pub from_deck: DeckId,
    pub to_deck: DeckId,
    pub from_track: Option<u64>,
    pub to_track: Option<u64>,
    /// Window: blend = [incoming audible, outgoing silent]; cut = [outgoing silent,
    /// incoming audible].
    pub start_s: f64,
    pub end_s: f64,
    /// Where the dominant deck switched (faders crossed).
    pub crossover_s: f64,
    /// Both decks were audible together.
    pub blend: bool,
    /// First moment the incoming deck was audible.
    pub in_audible_s: f64,
    /// Last moment the outgoing deck was audible.
    pub out_silent_s: f64,
    /// Outgoing deck alone before the window.
    pub pre: (f64, f64),
    /// Incoming deck alone after the window.
    pub post: (f64, f64),
}

impl Segment {
    pub fn overlap_s(&self) -> f64 {
        if self.blend {
            self.end_s - self.start_s
        } else {
            0.0
        }
    }
}

/// Per-frame audibility and smoothed level of each deck.
pub(crate) fn audibility(timeline: &[TimelineFrame]) -> Vec<[(bool, f32); 2]> {
    let r = (SMOOTH_S / TIMELINE_STEP_S).round() as usize;
    let n = timeline.len();
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(r), (i + r + 1).min(n));
            std::array::from_fn(|d| {
                let f = &timeline[i].decks[d];
                let level = timeline[a..b]
                    .iter()
                    .filter(|g| g.decks[d].track_id == f.track_id)
                    .map(|g| g.decks[d].peak)
                    .fold(0.0f32, f32::max);
                let on = f.playing
                    && f.track_id.is_some()
                    && f.gain >= AUDIBLE_GAIN
                    && level >= AUDIBLE_PEAK;
                (on, level)
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Run {
    deck: usize,
    track: Option<u64>,
    first: usize,
    last: usize,
}

/// Detect the transitions of a session (see the module docs).
pub fn segment(timeline: &[TimelineFrame]) -> Vec<Segment> {
    let aud = audibility(timeline);
    // Dominant deck per frame.
    let mut dom: Vec<Option<usize>> = Vec::with_capacity(timeline.len());
    let mut prev: Option<usize> = None;
    for a in &aud {
        let d = match (a[0].0, a[1].0) {
            (true, true) => {
                let (la, lb) = (a[0].1, a[1].1);
                match prev {
                    Some(0) if lb <= la * HYSTERESIS => Some(0),
                    Some(1) if la <= lb * HYSTERESIS => Some(1),
                    _ => Some(if la >= lb { 0 } else { 1 }),
                }
            }
            (true, false) => Some(0),
            (false, true) => Some(1),
            (false, false) => None,
        };
        if d.is_some() {
            prev = d;
        }
        dom.push(d);
    }
    // Runs of one dominant deck+track.
    let mut runs: Vec<Run> = Vec::new();
    for (i, d) in dom.iter().enumerate() {
        let Some(d) = *d else { continue };
        let track = timeline[i].decks[d].track_id;
        match runs.last_mut() {
            Some(r) if r.deck == d && r.track == track && r.last + 1 == i => r.last = i,
            _ => runs.push(Run {
                deck: d,
                track,
                first: i,
                last: i,
            }),
        }
    }
    let min_frames = (MIN_RUN_S / TIMELINE_STEP_S).round() as usize;
    runs.retain(|r| r.last - r.first + 1 >= min_frames);
    // Merge neighbours that are the same deck+track again (a short blip removed between).
    let mut merged: Vec<Run> = Vec::new();
    for r in runs {
        match merged.last_mut() {
            Some(m) if m.deck == r.deck && m.track == r.track => m.last = r.last,
            _ => merged.push(r),
        }
    }
    let t = |i: usize| timeline[i].t_s;
    let audible = |i: usize, deck: usize, track: Option<u64>| {
        aud[i][deck].0 && timeline[i].decks[deck].track_id == track
    };
    let mut segs: Vec<Segment> = Vec::new();
    for w in merged.windows(2) {
        let (x, y) = (w[0], w[1]);
        let switch = y.first;
        let mut y_on = switch;
        while y_on > 0 && audible(y_on - 1, y.deck, y.track) {
            y_on -= 1;
        }
        let mut x_off = x.last;
        while x_off + 1 < timeline.len() && audible(x_off + 1, x.deck, x.track) {
            x_off += 1;
        }
        let blend = y_on <= x_off && x.deck != y.deck;
        let (start, end) = if blend {
            (t(y_on), t(x_off))
        } else {
            (t(x_off), t(y_on))
        };
        segs.push(Segment {
            index: segs.len(),
            from_deck: DeckId::from_index(x.deck as u8).unwrap(),
            to_deck: DeckId::from_index(y.deck as u8).unwrap(),
            from_track: x.track,
            to_track: y.track,
            start_s: start,
            end_s: end,
            crossover_s: t(switch),
            blend,
            in_audible_s: t(y_on),
            out_silent_s: t(x_off),
            pre: (t(x.first).max(start - CONTEXT_S), start),
            post: (end, t(y.last).min(end + CONTEXT_S)),
        });
    }
    // Contexts never reach into the neighbours' windows.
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
pub(crate) mod tests {
    use super::*;
    use wheelsync_audio::DeckFrame;

    /// A timeline from per-frame (gain A, gain B) with both decks playing tracks 1 and 2.
    pub fn timeline(gains: impl Fn(f64) -> (f32, f32), seconds: f64) -> Vec<TimelineFrame> {
        let n = (seconds / TIMELINE_STEP_S) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 * TIMELINE_STEP_S;
                let (ga, gb) = gains(t);
                let deck = |id: u64, g: f32| DeckFrame {
                    track_id: Some(id),
                    playing: true,
                    position_s: t,
                    tempo_ratio: 1.0,
                    gain: g,
                    trim_db: 0.0,
                    eq_low_db: 0.0,
                    peak: 0.5 * g,
                };
                TimelineFrame {
                    t_s: t,
                    decks: [deck(1, ga), deck(2, gb)],
                    master_peak: 0.5,
                }
            })
            .collect()
    }

    #[test]
    fn a_crossfade_is_one_blend_with_its_crossover() {
        // A alone to 30 s, B fades in 30–46 s while A fades out, B alone after.
        let tl = timeline(
            |t| {
                let x = ((t - 30.0) / 16.0).clamp(0.0, 1.0) as f32;
                (1.0 - x, x)
            },
            80.0,
        );
        let segs = segment(&tl);
        assert_eq!(segs.len(), 1, "{segs:?}");
        let s = &segs[0];
        assert!(s.blend);
        assert_eq!((s.from_deck, s.to_deck), (DeckId::A, DeckId::B));
        assert_eq!((s.from_track, s.to_track), (Some(1), Some(2)));
        // B audible from gain 0.1 (31.6 s), A until gain 0.1 (44.4 s); crossover ~38 s.
        assert!((s.start_s - 31.6).abs() < 0.11, "{}", s.start_s);
        assert!((s.end_s - 44.4).abs() < 0.11, "{}", s.end_s);
        assert!((s.crossover_s - 38.0).abs() < 1.5, "{}", s.crossover_s);
        assert!((s.pre.0 - (s.start_s - CONTEXT_S)).abs() < 1e-9);
        assert!((s.post.1 - (s.end_s + CONTEXT_S)).abs() < 1e-9);
    }

    #[test]
    fn a_gap_between_decks_is_a_cut_spanning_the_silence() {
        let tl = timeline(
            |t| {
                if t < 40.0 {
                    (1.0, 0.0)
                } else if t < 44.0 {
                    (0.0, 0.0)
                } else {
                    (0.0, 1.0)
                }
            },
            80.0,
        );
        let segs = segment(&tl);
        assert_eq!(segs.len(), 1);
        let s = &segs[0];
        assert!(!s.blend);
        assert!(
            (s.start_s - 39.95).abs() < 0.06 && (s.end_s - 44.0).abs() < 0.06,
            "{s:?}"
        );
        assert_eq!(s.overlap_s(), 0.0);
    }

    #[test]
    fn short_blips_and_scratches_are_not_transitions() {
        // B flashed in for 1 s at 20 s; real transition at 50 s; back to A at 90 s.
        let tl = timeline(
            |t| {
                if (20.0..21.0).contains(&t) || (50.0..90.0).contains(&t) {
                    (0.0, 1.0)
                } else {
                    (1.0, 0.0)
                }
            },
            130.0,
        );
        let segs = segment(&tl);
        assert_eq!(segs.len(), 2, "{segs:?}");
        assert_eq!(segs[0].to_deck, DeckId::B);
        assert_eq!(segs[1].to_deck, DeckId::A);
        // Contexts stop at the neighbour.
        assert!(segs[0].post.1 <= segs[1].start_s + 1e-9);
        assert!(segs[1].pre.0 >= segs[0].end_s - 1e-9);
        assert!(segment(&tl[..10]).is_empty());
    }
}
