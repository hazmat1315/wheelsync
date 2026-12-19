//! Transition choreography as data.
//!
//! A [`Script`] is a list of [`Step`]s: *when* (relative to the phrase boundary where the
//! incoming track starts) and *what* (set or ramp a mixer parameter, start or stop a deck).
//! [`compile`] turns a script into a timeline of plain engine [`ControlEvent`]s, timed in
//! beats from the boundary, for a given transition length and pair of decks. The conductor
//! then sends each event when the beat clock reaches it, through the same engine API as the
//! UI and controllers — there is no separate audio path, so a transition sounds exactly
//! like the same moves made by hand.
//!
//! Parameters are given per *role* (outgoing / incoming) and the crossfader in role space
//! (0 = all outgoing, 1 = all incoming), so one script works in both directions.

use wheelsync_core::{ControlEvent, DeckId, EqBand, FxAction, FxKind, SyncAction, TransportAction};

/// Ramps are sent as steps this many times per beat (the engine smooths each step over a
/// few milliseconds, so 16th-note steps are inaudible as steps).
pub const RAMP_STEPS_PER_BEAT: u32 = 4;
/// EQ kill, as the engine defines it.
pub const EQ_KILL_DB: f32 = wheelsync_audio::dsp::EQ_MIN_DB;
pub const BEATS_PER_BAR: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    /// Crossfader snaps to the incoming track on the boundary.
    Cut,
    /// Incoming comes in with its bass killed; at the midpoint the basslines swap, then the
    /// outgoing mids and highs go and the crossfader completes.
    EqSwap,
    /// Incoming rises out of a high-pass while the outgoing sinks into a low-pass.
    FilterBlend,
    /// The outgoing track is thrown into an echo for the bars before the boundary and stops
    /// on it; the incoming starts at full while the echo tail rings out.
    EchoOut,
}

impl Style {
    pub const ALL: [Style; 4] = [
        Style::Cut,
        Style::EqSwap,
        Style::FilterBlend,
        Style::EchoOut,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Style::Cut => "cut",
            Style::EqSwap => "eq-swap",
            Style::FilterBlend => "filter-blend",
            Style::EchoOut => "echo-out",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Style::Cut => "Cut",
            Style::EqSwap => "EQ swap",
            Style::FilterBlend => "Filter blend",
            Style::EchoOut => "Echo out",
        }
    }

    /// Whether the two tracks play together (and so must be beatmatched).
    pub fn needs_beatmatch(self) -> bool {
        matches!(self, Style::EqSwap | Style::FilterBlend)
    }

    /// The script for this style.
    pub fn script(self) -> Script {
        use Len as L;
        use Op::*;
        use Param::*;
        use Role::*;
        let s = |at, op| Step { at, op };
        let steps = match self {
            Style::Cut => vec![
                s(At::Frac(0.0), Set(Crossfader, 1.0)),
                s(At::Bars(1.0), Pause(Out)),
            ],
            Style::EqSwap => vec![
                s(At::Setup, Set(Eq(In, EqBand::Low), EQ_KILL_DB)),
                s(At::Setup, Set(Crossfader, 0.0)),
                s(At::Frac(0.0), Ramp(Crossfader, 0.0, 0.5, L::Frac(0.25))),
                // The bass swap: one bassline at a time, never both.
                s(At::Frac(0.5), Set(Eq(Out, EqBand::Low), EQ_KILL_DB)),
                s(At::Frac(0.5), Set(Eq(In, EqBand::Low), 0.0)),
                s(
                    At::Frac(0.625),
                    Ramp(Eq(Out, EqBand::Mid), 0.0, EQ_KILL_DB, L::Frac(0.125)),
                ),
                s(At::Frac(0.75), Ramp(Crossfader, 0.5, 1.0, L::Frac(0.25))),
                s(
                    At::Frac(0.75),
                    Ramp(Eq(Out, EqBand::High), 0.0, EQ_KILL_DB, L::Frac(0.25)),
                ),
                s(At::Frac(1.0), Pause(Out)),
            ],
            Style::FilterBlend => vec![
                s(At::Setup, Set(Filter(In), 0.6)),
                s(At::Setup, Set(Crossfader, 0.0)),
                s(At::Frac(0.0), Ramp(Crossfader, 0.0, 0.5, L::Frac(0.25))),
                s(At::Frac(0.0), Ramp(Filter(In), 0.6, 0.0, L::Frac(0.75))),
                s(At::Frac(0.25), Ramp(Filter(Out), 0.0, -0.7, L::Frac(0.75))),
                s(At::Frac(0.75), Ramp(Crossfader, 0.5, 1.0, L::Frac(0.25))),
                s(At::Frac(1.0), Pause(Out)),
            ],
            Style::EchoOut => vec![
                s(At::Setup, Set(Crossfader, 0.0)),
                s(
                    At::Frac(-0.25),
                    EchoOn {
                        role: Out,
                        amount: 0.25,
                        beats: 0.5,
                    },
                ),
                s(
                    At::Frac(-0.25),
                    Ramp(EchoAmount(Out, 0.5), 0.25, 0.7, L::Frac(0.25)),
                ),
                s(At::Frac(-0.25), Ramp(Filter(Out), 0.0, 0.35, L::Frac(0.25))),
                // On the boundary: the track stops, the echo stops being fed and its tail
                // rings out under the incoming track while the crossfader finishes.
                s(At::Frac(0.0), Pause(Out)),
                s(At::Frac(0.0), EchoOff(Out)),
                s(At::Frac(0.0), Ramp(Crossfader, 0.75, 1.0, L::Bars(2.0))),
            ],
        };
        Script {
            starts_incoming: true,
            steps,
        }
    }
}

/// Settle an unfinished mix (used when resuming after a manual takeover): bring the
/// crossfader from where it is to the incoming (main) deck over `bars`, then stop the other.
pub fn settle_script(crossfader_from: f32, bars: f32) -> Script {
    Script {
        starts_incoming: false,
        steps: vec![
            Step {
                at: At::Frac(0.0),
                op: Op::Ramp(Param::Crossfader, crossfader_from, 1.0, Len::Bars(bars)),
            },
            Step {
                at: At::Bars(bars),
                op: Op::Pause(Role::Out),
            },
        ],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Out,
    In,
}

/// When a step happens, relative to the boundary where the incoming track starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum At {
    /// While arming, before anything is audible from the incoming deck.
    Setup,
    /// Fraction of the transition length (negative = before the boundary).
    Frac(f32),
    /// Absolute bars.
    Bars(f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Len {
    Frac(f32),
    Bars(f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Param {
    /// Role space: 0 = outgoing only, 1 = incoming only.
    Crossfader,
    /// Gain in dB.
    Eq(Role, EqBand),
    /// -1 (low-pass) .. 0 .. +1 (high-pass).
    Filter(Role),
    /// Echo wet amount 0..1 at the given length in beats (echo must be on).
    EchoAmount(Role, f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Set(Param, f32),
    /// From, to, over.
    Ramp(Param, f32, f32, Len),
    EchoOn {
        role: Role,
        amount: f32,
        beats: f32,
    },
    EchoOff(Role),
    Play(Role),
    Pause(Role),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub at: At,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /// Start the incoming deck on the boundary (beatmatched). False when it already plays.
    pub starts_incoming: bool,
    pub steps: Vec<Step>,
}

/// An engine event due `beat` beats after the boundary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimedEvent {
    pub beat: f64,
    pub ev: ControlEvent,
}

/// A script resolved for one transition.
#[derive(Debug, Clone, PartialEq)]
pub struct Compiled {
    /// Sent when arming (incoming deck cued and silent).
    pub setup: Vec<ControlEvent>,
    /// Sorted by beat; same-beat events keep script order.
    pub timeline: Vec<TimedEvent>,
    /// Beats before the boundary the first event is due (0 if none).
    pub pre_beats: f64,
    /// Beats after the boundary the last event is due.
    pub post_beats: f64,
}

/// Resolve `script` for a transition of `bars` bars from `out` to `inc`.
pub fn compile(script: &Script, bars: f32, out: DeckId, inc: DeckId) -> Compiled {
    let total_beats = bars.max(0.0) as f64 * BEATS_PER_BAR;
    let at_beat = |at: At| match at {
        At::Setup => None,
        At::Frac(f) => Some(f as f64 * total_beats),
        At::Bars(b) => Some(b as f64 * BEATS_PER_BAR),
    };
    let len_beats = |l: Len| match l {
        Len::Frac(f) => f as f64 * total_beats,
        Len::Bars(b) => b as f64 * BEATS_PER_BAR,
    };
    let deck = |r: Role| if r == Role::Out { out } else { inc };
    let mut setup = vec![];
    let mut timeline = vec![];
    if script.starts_incoming {
        timeline.push(TimedEvent {
            beat: 0.0,
            ev: ControlEvent::Transport {
                deck: inc,
                action: TransportAction::Play,
            },
        });
        // Snap the beat phase to the playing deck right after starting: covers the few
        // milliseconds between the boundary and the command reaching the audio thread.
        timeline.push(TimedEvent {
            beat: 0.0,
            ev: ControlEvent::Sync {
                deck: inc,
                action: SyncAction::BeatMatchOnce,
            },
        });
    }
    for step in &script.steps {
        let t = at_beat(step.at);
        let mut emit = |beat: f64, ev: ControlEvent| match t {
            None => setup.push(ev),
            Some(_) => timeline.push(TimedEvent { beat, ev }),
        };
        let t0 = t.unwrap_or(0.0);
        match step.op {
            Op::Set(p, v) => emit(t0, param_event(p, v, out, inc)),
            Op::Ramp(p, from, to, len) => {
                let len = len_beats(len).max(0.0);
                let n = ((len * RAMP_STEPS_PER_BEAT as f64).round() as u32).max(1);
                for i in 0..=n {
                    let f = i as f64 / n as f64;
                    let v = from + (to - from) * f as f32;
                    emit(t0 + len * f, param_event(p, v, out, inc));
                }
            }
            Op::EchoOn {
                role,
                amount,
                beats,
            } => emit(
                t0,
                ControlEvent::Fx {
                    deck: deck(role),
                    kind: FxKind::Echo,
                    action: FxAction::On,
                    amount,
                    beats,
                },
            ),
            Op::EchoOff(role) => emit(t0, echo_off(deck(role))),
            Op::Play(role) => emit(
                t0,
                ControlEvent::Transport {
                    deck: deck(role),
                    action: TransportAction::Play,
                },
            ),
            Op::Pause(role) => emit(
                t0,
                ControlEvent::Transport {
                    deck: deck(role),
                    action: TransportAction::Pause,
                },
            ),
        }
    }
    timeline.sort_by(|a, b| a.beat.total_cmp(&b.beat)); // stable
    let pre_beats = timeline.first().map_or(0.0, |e| (-e.beat).max(0.0));
    let post_beats = timeline.last().map_or(0.0, |e| e.beat.max(0.0));
    Compiled {
        setup,
        timeline,
        pre_beats,
        post_beats,
    }
}

/// Crossfader position for a role-space value (0 = all `out`, 1 = all incoming).
pub fn crossfader_position(v: f32, out: DeckId) -> f32 {
    let v = v.clamp(0.0, 1.0);
    match out {
        DeckId::A => -1.0 + 2.0 * v,
        DeckId::B => 1.0 - 2.0 * v,
    }
}

/// Role-space value of a crossfader position (inverse of [`crossfader_position`]).
pub fn crossfader_role_value(position: f32, out: DeckId) -> f32 {
    let p = position.clamp(-1.0, 1.0);
    match out {
        DeckId::A => (p + 1.0) / 2.0,
        DeckId::B => (1.0 - p) / 2.0,
    }
}

fn param_event(p: Param, v: f32, out: DeckId, inc: DeckId) -> ControlEvent {
    let deck = |r: Role| if r == Role::Out { out } else { inc };
    match p {
        Param::Crossfader => ControlEvent::Crossfader {
            position: crossfader_position(v, out),
        },
        Param::Eq(r, band) => ControlEvent::Eq {
            deck: deck(r),
            band,
            gain_db: v,
        },
        Param::Filter(r) => ControlEvent::Filter {
            deck: deck(r),
            value: v,
        },
        Param::EchoAmount(r, beats) => ControlEvent::Fx {
            deck: deck(r),
            kind: FxKind::Echo,
            action: FxAction::SetParams,
            amount: v,
            beats,
        },
    }
}

fn echo_off(deck: DeckId) -> ControlEvent {
    ControlEvent::Fx {
        deck,
        kind: FxKind::Echo,
        action: FxAction::Off,
        amount: 0.0,
        beats: 1.0,
    }
}

/// Everything a script may have changed on a deck's strip, back to neutral.
pub fn reset_strip(deck: DeckId) -> Vec<ControlEvent> {
    let mut v: Vec<ControlEvent> = [EqBand::Low, EqBand::Mid, EqBand::High]
        .into_iter()
        .map(|band| ControlEvent::Eq {
            deck,
            band,
            gain_db: 0.0,
        })
        .collect();
    v.push(ControlEvent::Filter { deck, value: 0.0 });
    v.push(echo_off(deck));
    v
}

/// Resolve the style setting for one transition. "Surprise me" is deterministic for a given
/// pair of tracks (so a replay of the same set sounds the same), never repeats the previous
/// style, and only offers styles that work without beatmatching when tempo is unknown.
pub fn pick_style(
    choice: crate::settings::StyleChoice,
    previous: Option<Style>,
    seed: u64,
    can_beatmatch: bool,
) -> Style {
    let usable = |s: Style| can_beatmatch || !s.needs_beatmatch();
    match choice {
        crate::settings::StyleChoice::Fixed(s) if usable(s) => s,
        crate::settings::StyleChoice::Fixed(_) => Style::EchoOut,
        crate::settings::StyleChoice::Surprise => {
            let options: Vec<Style> = Style::ALL
                .into_iter()
                .filter(|s| usable(*s) && Some(*s) != previous)
                .collect();
            options[(splitmix(seed) % options.len() as u64) as usize]
        }
    }
}

/// SplitMix64 finaliser: a well-mixed hash of a seed.
pub fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::StyleChoice;
    use DeckId::{A, B};

    fn at(c: &Compiled, beat: f64) -> Vec<ControlEvent> {
        c.timeline
            .iter()
            .filter(|e| (e.beat - beat).abs() < 1e-9)
            .map(|e| e.ev)
            .collect()
    }

    fn eq(deck: DeckId, band: EqBand, gain_db: f32) -> ControlEvent {
        ControlEvent::Eq {
            deck,
            band,
            gain_db,
        }
    }

    fn transport(deck: DeckId, action: TransportAction) -> ControlEvent {
        ControlEvent::Transport { deck, action }
    }

    fn xfader(c: &Compiled) -> Vec<(f64, f32)> {
        c.timeline
            .iter()
            .filter_map(|e| match e.ev {
                ControlEvent::Crossfader { position } => Some((e.beat, position)),
                _ => None,
            })
            .collect()
    }

    fn assert_common(c: &Compiled, out: DeckId, inc: DeckId) {
        // Starts the incoming deck exactly on the boundary, beat-matched.
        let zero = at(c, 0.0);
        assert_eq!(zero[0], transport(inc, TransportAction::Play));
        assert_eq!(
            zero[1],
            ControlEvent::Sync {
                deck: inc,
                action: SyncAction::BeatMatchOnce
            }
        );
        // Ends on the incoming side with the outgoing deck stopped.
        let xf = xfader(c);
        assert_eq!(xf.last().unwrap().1, crossfader_position(1.0, out));
        assert!(
            c.timeline
                .iter()
                .any(|e| e.ev == transport(out, TransportAction::Pause))
        );
        // Sorted, and nothing touches the incoming deck's transport before the boundary.
        assert!(c.timeline.windows(2).all(|w| w[0].beat <= w[1].beat));
        assert!(c.timeline.iter().all(|e| {
            e.beat >= 0.0 || !matches!(e.ev, ControlEvent::Transport { deck, .. } if deck == inc)
        }));
    }

    #[test]
    fn cut_snaps_on_the_boundary() {
        let c = compile(&Style::Cut.script(), 16.0, A, B);
        assert_common(&c, A, B);
        assert!(c.setup.is_empty());
        assert_eq!(xfader(&c), vec![(0.0, 1.0)]);
        assert_eq!(at(&c, 4.0), vec![transport(A, TransportAction::Pause)]);
        assert_eq!((c.pre_beats, c.post_beats), (0.0, 4.0));
    }

    #[test]
    fn eq_swap_swaps_bass_at_the_midpoint_then_mids_then_completes() {
        let c = compile(&Style::EqSwap.script(), 16.0, B, A); // B → A, 64 beats
        assert_common(&c, B, A);
        assert_eq!(
            c.setup,
            vec![
                eq(A, EqBand::Low, EQ_KILL_DB),
                ControlEvent::Crossfader { position: 1.0 }
            ]
        );
        // Bass swap at beat 32, both moves at once.
        assert_eq!(
            at(&c, 32.0),
            vec![eq(B, EqBand::Low, EQ_KILL_DB), eq(A, EqBand::Low, 0.0)]
        );
        // Nothing touches the outgoing bass before the midpoint, or its mids before 40.
        for e in &c.timeline {
            if let ControlEvent::Eq { deck: B, band, .. } = e.ev {
                match band {
                    EqBand::Low => assert!(e.beat >= 32.0),
                    EqBand::Mid => assert!(e.beat >= 40.0 && e.beat <= 48.0),
                    EqBand::High => assert!(e.beat >= 48.0),
                }
            }
        }
        // Crossfader: to the middle over the first 16 beats, held, then to A over the last 16.
        let xf = xfader(&c);
        assert_eq!(xf.first().unwrap(), &(0.0, 1.0));
        assert!(xf.iter().any(|&(b, p)| b == 16.0 && p.abs() < 1e-6));
        assert!(xf.iter().all(|&(b, _)| b <= 16.0 || b >= 48.0));
        assert!(
            xf.windows(2).all(|w| w[1].1 <= w[0].1),
            "monotonic towards A"
        );
        assert_eq!(
            at(&c, 64.0).last(),
            Some(&transport(B, TransportAction::Pause))
        );
        assert_eq!((c.pre_beats, c.post_beats), (0.0, 64.0));
        // Ramps are sent in 16th-note steps.
        let mids = c
            .timeline
            .iter()
            .filter(|e| {
                matches!(
                    e.ev,
                    ControlEvent::Eq {
                        band: EqBand::Mid,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(mids, 8 * RAMP_STEPS_PER_BEAT as usize + 1);
    }

    #[test]
    fn filter_blend_rides_the_filters() {
        let c = compile(&Style::FilterBlend.script(), 8.0, A, B); // 32 beats
        assert_common(&c, A, B);
        assert!(c.setup.contains(&ControlEvent::Filter {
            deck: B,
            value: 0.6
        }));
        let filters = |d: DeckId| -> Vec<(f64, f32)> {
            c.timeline
                .iter()
                .filter_map(|e| match e.ev {
                    ControlEvent::Filter { deck, value } if deck == d => Some((e.beat, value)),
                    _ => None,
                })
                .collect()
        };
        let inc = filters(B);
        assert_eq!(inc.first(), Some(&(0.0, 0.6)));
        assert_eq!(inc.last(), Some(&(24.0, 0.0)));
        assert!(inc.windows(2).all(|w| w[1].1 <= w[0].1));
        let out = filters(A);
        assert_eq!(out.first(), Some(&(8.0, 0.0)));
        assert_eq!(out.last(), Some(&(32.0, -0.7)));
    }

    #[test]
    fn echo_out_builds_echo_before_the_boundary_and_stops_on_it() {
        let c = compile(&Style::EchoOut.script(), 16.0, A, B);
        assert_common(&c, A, B);
        assert_eq!(c.pre_beats, 16.0, "a quarter of 16 bars");
        assert_eq!(c.post_beats, 8.0, "two bars of tail");
        let first = &c.timeline[0];
        assert_eq!(first.beat, -16.0);
        assert!(matches!(
            first.ev,
            ControlEvent::Fx {
                deck: A,
                kind: FxKind::Echo,
                action: FxAction::On,
                ..
            }
        ));
        let zero = at(&c, 0.0);
        assert!(zero.contains(&transport(A, TransportAction::Pause)));
        assert!(zero.contains(&echo_off(A)));
        // Before the boundary only the outgoing deck is touched.
        assert!(c.timeline.iter().filter(|e| e.beat < 0.0).all(|e| matches!(
            e.ev,
            ControlEvent::Fx { deck: A, .. } | ControlEvent::Filter { deck: A, .. }
        )));
    }

    #[test]
    fn settle_finishes_from_the_current_crossfader() {
        let c = compile(&settle_script(0.3, 2.0), 0.0, B, A);
        assert!(c.timeline.iter().all(|e| !matches!(
            e.ev,
            ControlEvent::Transport {
                action: TransportAction::Play,
                ..
            }
        )));
        let xf = xfader(&c);
        assert_eq!(xf.first().unwrap().1, crossfader_position(0.3, B));
        assert_eq!(xf.last().unwrap(), &(8.0, -1.0));
        assert_eq!(
            at(&c, 8.0).last(),
            Some(&transport(B, TransportAction::Pause))
        );
    }

    #[test]
    fn crossfader_role_space_round_trips() {
        for out in [A, B] {
            for v in [0.0, 0.25, 0.5, 1.0] {
                let p = crossfader_position(v, out);
                assert!((crossfader_role_value(p, out) - v).abs() < 1e-6);
            }
        }
        assert_eq!(crossfader_position(1.0, A), 1.0);
        assert_eq!(crossfader_position(1.0, B), -1.0);
    }

    #[test]
    fn surprise_is_deterministic_varied_and_respects_beatmatch() {
        let pick = |seed, prev, bm| pick_style(StyleChoice::Surprise, prev, seed, bm);
        assert_eq!(pick(7, None, true), pick(7, None, true));
        let mut seen = std::collections::HashSet::new();
        let mut prev = None;
        for seed in 0..200 {
            let s = pick(seed, prev, true);
            assert_ne!(Some(s), prev);
            seen.insert(s);
            prev = Some(s);
        }
        assert_eq!(seen.len(), Style::ALL.len());
        for seed in 0..50 {
            assert!(!pick(seed, None, false).needs_beatmatch());
        }
        assert_eq!(
            pick_style(StyleChoice::Fixed(Style::EqSwap), None, 1, false),
            Style::EchoOut
        );
    }
}
