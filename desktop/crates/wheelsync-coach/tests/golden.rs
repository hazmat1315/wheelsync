//! Golden-tip tests: a scripted practice mix with one **known** fault is rendered through
//! the real engine, recorded through the master tap, analysed, and the report must flag
//! that fault on the right axis with a measured tip — and a clean blend must not.
//!
//! Tempo 128 BPM throughout: a beat is 0.46875 s, a bar 1.875 s, an 8-bar phrase 15 s.
//! Deck A plays from 0; deck B is started at 30 s (A's bar 17 = a phrase boundary) unless
//! the fault says otherwise.

use wheelsync_audio::output::BitDepth;
use wheelsync_coach::testkit::*;
use wheelsync_coach::*;
use wheelsync_core::{ControlEvent, DeckId, MusicalKey, TransportAction};

const BAR: f64 = 1.875;

fn track(id: u64, s: Synth) -> wheelsync_audio::PreparedTrack {
    synth_track(id, if id == 1 { "Out" } else { "In" }, &s)
}

fn run(script: MixScript, seconds: f64) -> SessionReport {
    let dir = tempfile::tempdir().unwrap();
    let s = record(script, seconds, dir.path(), BitDepth::Pcm16);
    analyse(&s, &DEFAULT_WEIGHTS).unwrap()
}

/// The one transition, with the report in the panic message if there isn't exactly one.
fn only(r: &SessionReport) -> &TransitionReport {
    assert_eq!(r.transitions.len(), 1, "{}", r.to_markdown("report"));
    &r.transitions[0]
}

fn axis(t: &TransitionReport, a: Axis) -> &AxisReport {
    t.axis(a).unwrap()
}

fn md(r: &SessionReport) -> String {
    r.to_markdown("report")
}

/// A clean 8-bar crossfade on the phrase, synced, levels matched.
fn clean_blend() -> MixScript {
    two_deck_script(
        track(1, Synth::new(128.0, 90.0)),
        track(2, Synth::new(128.0, 90.0)),
        30.0,
    )
    .crossfade(30.0, 45.0, DeckId::A, true)
}

#[test]
fn clean_blend_scores_high_on_every_axis_with_no_tips() {
    let r = run(clean_blend(), 80.0);
    let t = only(&r);
    assert!(t.blend && t.mixed_by == MixedBy::Human);
    assert_eq!((t.from_deck, t.to_deck), (DeckId::A, DeckId::B));
    for a in &t.axes {
        assert!(
            !a.fault,
            "{:?} flagged on a clean blend:\n{}",
            a.axis,
            md(&r)
        );
        assert!(
            a.score.unwrap() >= 90.0,
            "{:?} {:?}\n{}",
            a.axis,
            a.score,
            md(&r)
        );
        assert!(a.tips.is_empty(), "{:?}: {:?}", a.axis, a.tips);
    }
    assert!(t.overall.unwrap() >= 95.0);
    assert_eq!(t.key_warning, None);
    assert_eq!(t.drift_point_s, None);
}

#[test]
fn golden_dead_air_four_second_gap_is_flagged() {
    // A stops dead at 40 s; B is only started at 44 s (hard cut, crossfader to B).
    let script = MixScript::new()
        .load(0.0, DeckId::A, track(1, Synth::new(128.0, 90.0)))
        .load(0.0, DeckId::B, track(2, Synth::new(128.0, 90.0)))
        .human(0.0, ControlEvent::Crossfader { position: -1.0 })
        .play(0.0, DeckId::A)
        .human(
            40.0,
            ControlEvent::Transport {
                deck: DeckId::A,
                action: TransportAction::Pause,
            },
        )
        .human(40.0, ControlEvent::Crossfader { position: 1.0 })
        .play(44.0, DeckId::B);
    let r = run(script, 80.0);
    let t = only(&r);
    assert!(!t.blend, "a cut");
    let d = axis(t, Axis::DeadAir);
    assert!(d.fault, "{}", md(&r));
    assert!(d.score.unwrap() <= 10.0, "{:?}", d.score);
    let gap = d.metrics["total_s"].as_f64().unwrap();
    assert!((gap - 4.0).abs() <= 0.25, "measured gap {gap}");
    // 100 ms windows: the window holding A's last samples isn't silent.
    assert!(
        d.findings[0].text.contains(" s of near-silence"),
        "{:?}",
        d.findings
    );
    assert!((d.findings[0].at_s - 40.0).abs() <= 0.2);
    // The tip names the decks and the measured times.
    assert!(
        d.tips[0].contains("Deck A went quiet at 0:40")
            && d.tips[0].contains("deck B only came in at 0:44"),
        "{:?}",
        d.tips
    );
    // Beat drift doesn't apply to a cut.
    assert_eq!(axis(t, Axis::BeatDrift).score, None);
}

#[test]
fn golden_gain_match_six_lu_step_is_flagged() {
    let mut hot = Synth::new(128.0, 90.0);
    hot.level = 1.0; // +6 dB over the outgoing track
    let script = two_deck_script(track(1, Synth::new(128.0, 90.0)), track(2, hot), 30.0).crossfade(
        30.0,
        45.0,
        DeckId::A,
        true,
    );
    let r = run(script, 80.0);
    let t = only(&r);
    let g = axis(t, Axis::GainMatch);
    assert!(g.fault, "{}", md(&r));
    let step = g.metrics["step_lu"].as_f64().unwrap();
    assert!((step - 6.0).abs() < 0.5, "step {step}");
    assert!(g.score.unwrap() < 50.0, "{:?}", g.score);
    assert!(
        g.findings[0].text.contains("louder than the outgoing one"),
        "{:?}",
        g.findings
    );
    // Measured trim advice: trim was 0, so about −6 dB.
    assert!(
        g.tips[0].contains("deck B trim was +0.0 dB") && g.tips[0].contains("-6 dB"),
        "{:?}",
        g.tips
    );
    // Only this axis is at fault.
    for a in [
        Axis::DeadAir,
        Axis::Clipping,
        Axis::BeatDrift,
        Axis::PhraseAlignment,
    ] {
        assert!(!axis(t, a).fault, "{a:?}\n{}", md(&r));
    }
}

#[test]
fn golden_clipping_hot_blend_drives_the_limiter() {
    // Both trims +9 dB and master at full: the blend sums into the soft clipper.
    let script = clean_blend()
        .human(0.0, ControlEvent::MasterVolume { value: 1.0 })
        .human(
            0.0,
            ControlEvent::Trim {
                deck: DeckId::A,
                gain_db: 9.0,
            },
        )
        .human(
            0.0,
            ControlEvent::Trim {
                deck: DeckId::B,
                gain_db: 9.0,
            },
        );
    let r = run(script, 80.0);
    let t = only(&r);
    let c = axis(t, Axis::Clipping);
    assert!(c.fault, "{}", md(&r));
    let f = c.metrics["limiter_fraction"].as_f64().unwrap();
    assert!(f > 0.02, "limiter fraction {f}");
    assert!(c.score.unwrap() < 70.0, "{:?}", c.score);
    assert!(
        c.findings
            .iter()
            .any(|x| x.text.contains("Master limiter working on")),
        "{:?}",
        c.findings
    );
    assert!(
        c.tips[0].contains("Leave headroom")
            && c.tips[0].contains("deck A")
            && c.tips[0].contains("deck B"),
        "{:?}",
        c.tips
    );
    // Levels were matched: gain match is fine.
    assert!(!axis(t, Axis::GainMatch).fault);
}

#[test]
fn golden_beat_drift_unsynced_tempo_is_flagged_with_tempo_tip() {
    // Deck B's pitch fader at +0.4% and no sync: B starts in phase and slides ahead.
    let script = clean_blend().human(
        0.0,
        ControlEvent::Pitch {
            deck: DeckId::B,
            position: 0.05,
            range_pct: 8,
        },
    );
    let r = run(script, 80.0);
    let t = only(&r);
    let d = axis(t, Axis::BeatDrift);
    assert!(d.fault, "{}", md(&r));
    let acc = d.metrics["accumulated_ms"].as_f64().unwrap();
    // 0.4% of 128 BPM over the ~12 s both are audible ≈ 50 ms; B early (negative).
    assert!((-70.0..=-35.0).contains(&acc), "accumulated {acc}");
    assert!((d.metrics["bpm_in"].as_f64().unwrap() - 128.512).abs() < 0.01);
    assert!(
        d.tips[0].starts_with("Tempo: deck B ran at 128.51 BPM against 128.00 (+0.40%)"),
        "{:?}",
        d.tips
    );
    assert!(d.tips.iter().any(|x| x.contains("Jump to drift point")));
    let worst = t.drift_point_s.expect("drift point");
    assert!(worst > 40.0 && worst <= t.end_s + 1e-6, "{worst}");
    // In phase at the start: no phase tip.
    assert!(
        !d.tips.iter().any(|x| x.starts_with("Phase:")),
        "{:?}",
        d.tips
    );
}

#[test]
fn golden_beat_drift_phase_offset_is_flagged_with_phase_tip() {
    // Synced tempo but B started 40 ms late: a constant flam.
    let script = two_deck_script(
        track(1, Synth::new(128.0, 90.0)),
        track(2, Synth::new(128.0, 90.0)),
        30.04,
    )
    .crossfade(30.0, 45.0, DeckId::A, true);
    let r = run(script, 80.0);
    let t = only(&r);
    let d = axis(t, Axis::BeatDrift);
    assert!(d.fault, "{}", md(&r));
    let start = d.metrics["start_offset_ms"].as_f64().unwrap();
    assert!((start - 40.0).abs() < 6.0, "start offset {start}");
    assert!(d.metrics["accumulated_ms"].as_f64().unwrap().abs() < 5.0);
    assert!(
        d.tips
            .iter()
            .any(|x| x.starts_with("Phase: the kicks were already 40 ms apart")),
        "{:?}",
        d.tips
    );
}

#[test]
fn golden_beat_drift_corrects_a_wrong_stored_grid_from_the_audio() {
    // The audio is perfectly aligned, but B's *stored* grid is 40 ms late. Engine playheads
    // alone would claim a 40 ms flam; the spectral-flux grid check measures B's onsets
    // ~40 ms ahead of its grid and cancels it, and the report hedges about that grid.
    let mut b = Synth::new(128.0, 90.0);
    b.grid_error_s = 0.04;
    let script = two_deck_script(track(1, Synth::new(128.0, 90.0)), track(2, b), 30.0).crossfade(
        30.0,
        45.0,
        DeckId::A,
        true,
    );
    let r = run(script, 80.0);
    let t = only(&r);
    let d = axis(t, Axis::BeatDrift);
    let fit_in = d.metrics["grid_fit_in_ms"].as_f64().expect("measured");
    let fit_out = d.metrics["grid_fit_out_ms"].as_f64().expect("measured");
    assert!(
        ((fit_in - fit_out) + 40.0).abs() < 6.0,
        "fits {fit_out} / {fit_in}"
    );
    assert!(!d.fault, "{}", md(&r));
    assert!(d.metrics["p90_ms"].as_f64().unwrap() < 8.0);
    let notes: Vec<String> = d.metrics["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_owned())
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("Deck B's stored beat grid sits")),
        "{notes:?}"
    );
}

#[test]
fn golden_phrase_alignment_incoming_three_bars_late_is_flagged() {
    // B started 2 bars after A's phrase boundary: its phrase begins on A's bar 3 of 8.
    let start = 30.0 + 2.0 * BAR;
    let script = two_deck_script(
        track(1, Synth::new(128.0, 90.0)),
        track(2, Synth::new(128.0, 90.0)),
        start,
    )
    .crossfade(start, start + 15.0, DeckId::A, true);
    let r = run(script, 85.0);
    let t = only(&r);
    let p = axis(t, Axis::PhraseAlignment);
    assert!(p.fault, "{}", md(&r));
    assert_eq!(p.metrics["incoming_phrase_on_outgoing_bar"], 3);
    assert!(
        p.findings[0]
            .text
            .contains("bar 3 of the outgoing track's 8-bar phrase"),
        "{:?}",
        p.findings
    );
    assert!(
        p.tips[0].starts_with("Start the incoming track 6 bars later (or 2 earlier)"),
        "{:?}",
        p.tips
    );
    // Beats are still aligned (whole bars): no drift fault.
    assert!(!axis(t, Axis::BeatDrift).fault);
}

#[test]
fn golden_phrase_alignment_in_on_the_two_is_flagged() {
    // B started one beat late: kicks line up but its bar 1 lands on A's beat 2.
    let start = 30.0 + 0.46875;
    let script = two_deck_script(
        track(1, Synth::new(128.0, 90.0)),
        track(2, Synth::new(128.0, 90.0)),
        start,
    )
    .crossfade(30.0, 45.0, DeckId::A, true);
    let r = run(script, 80.0);
    let p = axis(only(&r), Axis::PhraseAlignment);
    assert!(p.fault, "{}", md(&r));
    assert!((p.metrics["bar_offset_beats"].as_f64().unwrap() - 1.0).abs() < 0.05);
    assert!(p.tips[0].contains("downbeat"), "{:?}", p.tips);
}

#[test]
fn key_clash_is_a_passive_warning_and_not_scored() {
    let mut b = Synth::new(128.0, 90.0);
    b.key = MusicalKey::parse_camelot("3B");
    let script = two_deck_script(track(1, Synth::new(128.0, 90.0)), track(2, b), 30.0).crossfade(
        30.0,
        45.0,
        DeckId::A,
        true,
    );
    let r = run(script, 80.0);
    let t = only(&r);
    let w = t.key_warning.as_deref().expect("warning");
    assert!(w.starts_with("Likely key clash: 8A → 3B"), "{w}");
    assert!(w.contains("trust your ears"));
    // Same scores as the clean blend: the key is not an axis.
    assert!(t.axes.iter().all(|a| !a.fault));
    assert!(md(&r).contains("> ⚠ Likely key clash"));
}

#[test]
fn autodj_transitions_are_attributed_to_the_autodj() {
    // Everything after the opening setup is sent as automation (what the Auto-DJ does).
    let script = MixScript::new()
        .load(0.0, DeckId::A, track(1, Synth::new(128.0, 90.0)))
        .load(0.0, DeckId::B, track(2, Synth::new(128.0, 90.0)))
        .human(0.0, ControlEvent::Crossfader { position: -1.0 })
        .play(0.0, DeckId::A)
        .at(
            30.0,
            Step::Auto(ControlEvent::Transport {
                deck: DeckId::B,
                action: TransportAction::Play,
            }),
        )
        .crossfade(30.0, 45.0, DeckId::A, false);
    let r = run(script, 80.0);
    assert_eq!(only(&r).mixed_by, MixedBy::AutoDj);
    // A human touch inside the transition makes it shared.
    let script = clean_blend();
    let r = run(script, 80.0);
    assert_eq!(only(&r).mixed_by, MixedBy::Human);
}

#[test]
fn sub_bass_collision_tip_needs_both_basses_up_for_bars() {
    use wheelsync_core::EqBand;
    // Crossfader parked in the middle for 8 bars with both low EQs open: stacked bass.
    let stacked = two_deck_script(
        track(1, Synth::new(128.0, 90.0)),
        track(2, Synth::new(128.0, 90.0)),
        30.0,
    )
    .human(30.0, ControlEvent::Crossfader { position: 0.0 })
    .human(45.0, ControlEvent::Crossfader { position: 1.0 });
    let r = run(stacked, 80.0);
    let c = axis(only(&r), Axis::Clipping);
    let bars = c.metrics["sub_bass"]["both_bass_open_bars"]
        .as_f64()
        .unwrap();
    assert!((bars - 8.0).abs() < 0.2, "{bars}");
    assert!(
        c.tips
            .iter()
            .any(|t| t.starts_with("Possible sub-bass collision")),
        "{}",
        md(&r)
    );
    // Same blend, but deck A's bass is killed when B comes in: no tip.
    let swapped = two_deck_script(
        track(1, Synth::new(128.0, 90.0)),
        track(2, Synth::new(128.0, 90.0)),
        30.0,
    )
    .human(
        30.0,
        ControlEvent::Eq {
            deck: DeckId::A,
            band: EqBand::Low,
            gain_db: -26.0,
        },
    )
    .human(30.0, ControlEvent::Crossfader { position: 0.0 })
    .human(45.0, ControlEvent::Crossfader { position: 1.0 });
    let r = run(swapped, 80.0);
    let c = axis(only(&r), Axis::Clipping);
    assert!(
        !c.tips.iter().any(|t| t.contains("sub-bass")),
        "{:?}",
        c.tips
    );
    assert_eq!(
        c.metrics["sub_bass"]["both_bass_open_s"].as_f64().unwrap(),
        0.0
    );
}
