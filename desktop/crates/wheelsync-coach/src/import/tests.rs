//! Import pipeline on synthetic external mixes ([`crate::testkit::render_mix`]): the
//! recording is made outside the engine, as another DJ app would, then imported.

use super::*;
use crate::content::{Severity, card_tip};
use crate::testkit::{MixPart, Synth, fade, render_mix, synth_audio};
use std::path::PathBuf;
use std::sync::OnceLock;
use wheelsync_audio::decode::write_wav_pcm16;

/// Outgoing track: 128 BPM, bass on A.
fn track_a() -> &'static AudioBuffer {
    static A: OnceLock<AudioBuffer> = OnceLock::new();
    A.get_or_init(|| synth_audio(&Synth::new(128.0, 170.0).patterned(11)))
}

/// Incoming track: a different record — 124 BPM (pitched up to 128 in the mix), bass on
/// D, quieter, 16th hats and a clap.
fn track_b() -> &'static AudioBuffer {
    static B: OnceLock<AudioBuffer> = OnceLock::new();
    B.get_or_init(|| {
        let mut s = Synth::new(124.0, 170.0).patterned(29);
        s.bass_hz = 73.42;
        s.level = 0.42;
        s.bright = true;
        synth_audio(&s)
    })
}

/// A track that is not in the mix.
fn track_c() -> AudioBuffer {
    let mut s = Synth::new(140.0, 120.0).patterned(77);
    s.bass_hz = 61.7;
    synth_audio(&s)
}

/// Bar line of track A nearest 84 s: B enters on it.
const B_IN: f64 = 45.0 * 4.0 * 60.0 / 128.0;
const MIX_S: f64 = 200.0;

/// A → B blend over 90–106 s; B pitched to 128 BPM × `speed_error`.
fn blend_mix(speed_error: f64) -> AudioBuffer {
    render_mix(
        &[
            MixPart {
                audio: track_a(),
                at_s: 0.0,
                src_start_s: 0.0,
                speed: 1.0,
                gain: Box::new(fade(90.0, 106.0, false)),
            },
            MixPart {
                audio: track_b(),
                at_s: B_IN,
                src_start_s: 0.0,
                speed: 128.0 / 124.0 * speed_error,
                gain: Box::new(fade(90.0, 106.0, true)),
            },
        ],
        MIX_S,
    )
}

/// A out at 100 s, 3 s of silence, B in at 103 s.
fn gap_mix() -> AudioBuffer {
    render_mix(
        &[
            MixPart {
                audio: track_a(),
                at_s: 0.0,
                src_start_s: 0.0,
                speed: 1.0,
                gain: Box::new(|t| if t < 100.0 { 1.0 } else { 0.0 }),
            },
            MixPart {
                audio: track_b(),
                at_s: 103.0,
                src_start_s: 0.0,
                speed: 128.0 / 124.0,
                gain: Box::new(|_| 1.0),
            },
        ],
        MIX_S,
    )
}

struct Imported {
    _dir: tempfile::TempDir,
    report: SessionReport,
}

fn source(dir: &Path, name: &str, audio: &AudioBuffer) -> SourceTrack {
    let path = dir.join(format!("{name}.wav"));
    write_wav_pcm16(&path, audio).unwrap();
    SourceTrack {
        path,
        library_id: None,
        title: name.into(),
        artist: String::new(),
    }
}

fn import(mix: &AudioBuffer, sources: &[(&str, &AudioBuffer)]) -> Imported {
    let dir = tempfile::tempdir().unwrap();
    let set = dir.path().join("set.wav");
    write_wav_pcm16(&set, mix).unwrap();
    let srcs = sources
        .iter()
        .map(|(n, a)| source(dir.path(), n, a))
        .collect();
    let sdir = dir.path().join("session");
    let c = convert(&set, &sdir, &|_| {}).unwrap();
    let info = ImportInfo {
        file_name: "set.wav".into(),
        original_path: set,
        sources: srcs,
    };
    let s = session(&sdir, c, info);
    let report = analyse_imported(&s, &[1; 5], &|_| {}).unwrap();
    Imported { _dir: dir, report }
}

fn axis(t: &TransitionReport, a: Axis) -> &AxisReport {
    t.axis(a).unwrap()
}

#[test]
fn tier1_finds_the_blend_and_hedges_what_it_cannot_attribute() {
    let r = import(&blend_mix(1.0), &[]).report;
    assert_eq!(r.transitions.len(), 1, "{:#?}", r.transitions);
    let t = &r.transitions[0];
    assert!(t.blend, "{t:#?}");
    assert!(
        (t.crossover_s - 98.0).abs() < 8.0,
        "crossover {}",
        t.crossover_s
    );
    assert!(
        t.start_s > 80.0 && t.end_s < 116.0,
        "{} – {}",
        t.start_s,
        t.end_s
    );
    assert_eq!(t.attribution, Attribution::AudioOnly);
    assert_eq!(t.mixed_by, MixedBy::Imported);
    assert_eq!(
        (t.from_track.label.as_str(), t.to_track.label.as_str()),
        ("Track 1", "Track 2")
    );
    assert_eq!((t.from_track.id, t.to_track.id), (None, None));
    // Measured from the audio: no gap, levels compared, clipping checked.
    let dead = axis(t, Axis::DeadAir);
    assert!(!dead.fault && dead.score == Some(100.0), "{dead:#?}");
    assert!(axis(t, Axis::GainMatch).score.is_some());
    assert!(axis(t, Axis::Clipping).score.is_some());
    // Hedged: beat drift is an estimate, never scored, and says it can't attribute.
    let drift = axis(t, Axis::BeatDrift);
    assert_eq!(drift.score, None);
    assert!(
        drift.headline.starts_with("Estimated"),
        "{}",
        drift.headline
    );
    assert!(drift.headline.contains("can't be told"));
    assert_eq!(drift.metrics["estimate"], "steady", "{:#?}", drift.metrics);
    assert!(drift.metrics.get("max_ms").is_none() && drift.metrics.get("p90_ms").is_none());
    // Blend bar placement needs the sources.
    let phrase = axis(t, Axis::PhraseAlignment);
    assert_eq!(phrase.score, None);
    assert_eq!(phrase.metrics["estimate"], "unattributed");
    // No deck names, trims or limiter claims anywhere in the card.
    for a in &t.axes {
        let text = format!("{} {:?} {:?}", a.headline, a.findings, a.tips);
        for banned in [
            "deck A", "deck B", "Deck A", "Deck B", "trim was", "limiter",
        ] {
            assert!(!text.contains(banned), "{banned:?} in {text}");
        }
    }
    let imp = r.import.as_ref().unwrap();
    assert_eq!((imp.tier, imp.file_name.as_str()), (1, "set.wav"));
    assert!(
        r.notes.iter().any(|n| n.contains("breakdown")),
        "{:?}",
        r.notes
    );
}

#[test]
fn tier1_scores_a_gap_as_a_cut_with_dead_air() {
    let r = import(&gap_mix(), &[]).report;
    assert_eq!(r.transitions.len(), 1, "{:#?}", r.transitions);
    let t = &r.transitions[0];
    assert!(!t.blend);
    assert!(
        (t.start_s - 100.0).abs() < 0.6 && (t.end_s - 103.0).abs() < 0.6,
        "{t:#?}"
    );
    let dead = axis(t, Axis::DeadAir);
    assert!(dead.fault, "{dead:#?}");
    let gap = dead.metrics["total_s"].as_f64().unwrap();
    assert!((gap - 3.0).abs() < 0.6, "{gap}");
    assert!(
        dead.tips[0]
            .to_lowercase()
            .contains("the outgoing track went quiet"),
        "{:?}",
        dead.tips
    );
    assert_eq!(axis(t, Axis::BeatDrift).score, None, "a cut has no overlap");
}

#[test]
fn tier2_aligns_the_sources_and_scores_per_track() {
    let r = import(
        &blend_mix(1.0),
        &[("Alpha", track_a()), ("Bravo", track_b())],
    )
    .report;
    let imp = r.import.as_ref().unwrap();
    assert_eq!(imp.tier, 2, "{imp:#?}");
    for s in &imp.sources {
        assert!(s.used && s.confidence >= align::USE_CONFIDENCE, "{s:#?}");
    }
    let b = &imp.sources[1];
    assert!(
        (b.tempo_ratio.unwrap() - 128.0 / 124.0).abs() < 0.003,
        "speed {:?}",
        b.tempo_ratio
    );
    let (s0, _) = b.span_s.unwrap();
    assert!((s0 - 92.0).abs() < 8.0, "B heard from {s0}");
    assert_eq!(r.transitions.len(), 1, "{:#?}", r.transitions);
    let t = &r.transitions[0];
    assert!(
        matches!(t.attribution, Attribution::Aligned { confidence } if confidence >= align::USE_CONFIDENCE)
    );
    assert_eq!(
        (t.from_track.label.as_str(), t.to_track.label.as_str()),
        ("Alpha", "Bravo")
    );
    assert_eq!(
        t.to_track.id, None,
        "files outside the library get no track id"
    );
    assert!(t.blend);
    // Beat drift is measured per track now: matched tempos, B on A's bar line.
    let drift = axis(t, Axis::BeatDrift);
    let p90 = drift.metrics["p90_ms"].as_f64().unwrap();
    assert!(
        drift.score.is_some() && p90 < 20.0 && !drift.fault,
        "{drift:#?}"
    );
    let phrase = axis(t, Axis::PhraseAlignment);
    assert!(phrase.score.is_some(), "{phrase:#?}");
    let off = phrase.metrics["bar_offset_beats"].as_f64().unwrap();
    assert!(off < 0.5, "B entered on A's bar line, off {off}");
    // Still no control-state claims (trim, fader, limiter) on an imported card.
    let gain = axis(t, Axis::GainMatch);
    assert!(gain.metrics["incoming_trim_db"].is_null());
    assert!(!format!("{:?}", gain.tips).contains("trim was"));
    let md = r.to_markdown("Imported");
    assert!(md.contains("Tier 2: 2 of 2 source tracks aligned"), "{md}");
    assert!(md.contains("track change") && !md.contains("Deck A → Deck B"));
}

#[test]
fn tier2_attributes_drift_to_the_incoming_track() {
    // B runs 0.8 % fast against A: ≈ 120 ms of slip over the 16 s blend.
    let r = import(
        &blend_mix(1.008),
        &[("Alpha", track_a()), ("Bravo", track_b())],
    )
    .report;
    assert_eq!(r.import.as_ref().unwrap().tier, 2, "{:#?}", r.import);
    let t = &r.transitions[0];
    let drift = axis(t, Axis::BeatDrift);
    assert!(drift.fault, "{drift:#?}");
    let acc = drift.metrics["accumulated_ms"].as_f64().unwrap();
    assert!(acc.abs() > 25.0, "accumulated {acc}");
    assert!(t.drift_point_s.is_some());
    // The content tip names the deck: attribution is recovered.
    let tip = card_tip(drift, t, 0).unwrap();
    assert!(tip.severity >= Severity::Mild);
}

#[test]
fn an_unmatched_source_is_not_used_and_the_report_degrades_to_tier1() {
    let c = track_c();
    let r = import(&blend_mix(1.0), &[("Alpha", track_a()), ("Charlie", &c)]).report;
    let imp = r.import.as_ref().unwrap();
    assert_eq!(imp.tier, 1, "{imp:#?}");
    let charlie = &imp.sources[1];
    assert!(
        !charlie.used && charlie.confidence < align::USE_CONFIDENCE,
        "{charlie:#?}"
    );
    assert!(charlie.reason.is_some());
    assert!(
        imp.sources[0].used,
        "Alpha is in the mix: {:#?}",
        imp.sources[0]
    );
    assert!(
        r.notes.iter().any(|n| n.contains("Only one source track")),
        "{:?}",
        r.notes
    );
    assert_eq!(r.transitions.len(), 1);
    let t = &r.transitions[0];
    assert_eq!(t.attribution, Attribution::AudioOnly);
    assert_eq!(axis(t, Axis::BeatDrift).score, None);
    let md = r.to_markdown("Imported");
    assert!(md.contains("Charlie**: not attributed"), "{md}");
}

#[test]
fn hedged_axes_render_only_hedged_tips() {
    let r = import(&blend_mix(1.0), &[]).report;
    let t = &r.transitions[0];
    let mut drift = axis(t, Axis::BeatDrift).clone();
    // Whatever the estimate, its tip is the audio_only copy and never names a deck.
    for (est, sev) in [
        ("steady", Severity::Clean),
        ("loose", Severity::Mild),
        ("unsteady", Severity::Bad),
    ] {
        drift.metrics["estimate"] = est.into();
        let tip = card_tip(&drift, t, 3).unwrap();
        assert_eq!(
            (tip.context.as_str(), tip.severity),
            ("audio_only", sev),
            "{tip:#?}"
        );
        assert!(!tip.what_happened.contains('{') && !tip.fix.contains('{'));
        assert!(!tip.what_happened.contains("incoming track"), "{tip:#?}");
    }
    drift.metrics["estimate"] = "unclear".into();
    assert!(
        card_tip(&drift, t, 0).is_none(),
        "nothing to say about an unclear estimate"
    );
    // The blend's unattributed phrase estimate carries no tip either.
    assert!(card_tip(axis(t, Axis::PhraseAlignment), t, 0).is_none());
    // A Tier 1 card never gets a control-log context for a measured axis.
    let mut gain = axis(t, Axis::GainMatch).clone();
    gain.score = Some(40.0);
    gain.fault = true;
    gain.metrics["step_lu"] = (-5.0).into();
    gain.metrics["incoming_gain_db"] = (-6.0).into();
    let ctx = crate::content::context_of(&gain, t, Severity::Bad);
    assert_ne!(ctx, "fader_position");
}

#[test]
fn convert_rejects_short_and_unreadable_files() {
    let dir = tempfile::tempdir().unwrap();
    let short = dir.path().join("short.wav");
    write_wav_pcm16(&short, &synth_audio(&Synth::new(128.0, 20.0))).unwrap();
    let out = dir.path().join("s1");
    assert!(matches!(
        convert(&short, &out, &|_| {}),
        Err(ImportError::TooShort(_))
    ));
    assert!(!out.join(WAV_FILE).exists(), "nothing left behind");
    let junk = dir.path().join("junk.mp3");
    std::fs::write(&junk, b"not audio at all").unwrap();
    assert!(convert(&junk, &dir.path().join("s2"), &|_| {}).is_err());
    assert!(is_audio_file(&PathBuf::from("/x/Set.MP3")));
    assert!(!is_audio_file(&PathBuf::from("/x/notes.txt")));
}

#[test]
fn level_fit_recovers_the_mixture() {
    let a = [1.0f32, 0.5, 0.2, 0.1, 0.05, 0.01];
    let b = [0.1f32, 0.2, 0.4, 0.3, 0.2, 0.1];
    let mix: [f32; NB] = std::array::from_fn(|i| 0.25 * a[i] + 0.81 * b[i]);
    let w = fit_levels(&mix, &[a, b]);
    assert!(
        (w[0] - 0.25).abs() < 1e-3 && (w[1] - 0.81).abs() < 1e-3,
        "{w:?}"
    );
    // A source that isn't there gets zero weight, never negative.
    let w = fit_levels(&a, &[a, b]);
    assert!((w[0] - 1.0).abs() < 1e-3 && w[1].abs() < 1e-3, "{w:?}");
}
