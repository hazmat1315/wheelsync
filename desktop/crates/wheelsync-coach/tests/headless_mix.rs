//! End-to-end headless scripted mix (the Phase 0 DoD test): two audio fixtures are written
//! to disk and decoded like library tracks, a ~3½-minute mix with two transitions is
//! played through the engine and recorded through the master tap, then analysed, stored
//! in a schema-v7 library, read back and exported as Markdown. Analysis is deterministic.

use wheelsync_audio::decode::write_wav_pcm16;
use wheelsync_audio::engine::{AnalysisSource, prepare_track};
use wheelsync_audio::output::BitDepth;
use wheelsync_coach::testkit::*;
use wheelsync_coach::*;
use wheelsync_core::{ControlEvent, DeckId, TrackAnalysis, TransportAction};
use wheelsync_library::{Library, SessionStatus};

#[test]
fn scripted_mix_records_analyses_stores_and_exports() {
    let dir = tempfile::tempdir().unwrap();
    // Fixtures: decoded from WAV files, grids stored as the library would have them.
    let fixture = |id: u64, name: &str, s: &Synth| {
        let path = dir.path().join(format!("{name}.wav"));
        write_wav_pcm16(&path, &synth_audio(s)).unwrap();
        let analysis = AnalysisSource::Stored(TrackAnalysis {
            bpm: Some(s.bpm as f32),
            beat_offset_s: s.offset_s,
            key: s.key,
            start_offset_s: Some(s.offset_s),
        });
        prepare_track(&path, id, name, "Fixture", analysis).unwrap()
    };
    let a = fixture(11, "First", &Synth::new(128.0, 120.0));
    let b = fixture(12, "Second", &Synth::new(128.0, 150.0));
    let a_again = fixture(11, "First", &Synth::new(128.0, 120.0));

    // 0:00 A. 0:30 B starts on A's phrase, 8-bar crossfade (clean).
    // 1:45 A reloaded on deck A; 2:00 B stops, 3 s gap, 2:03 A cut in (dead air).
    let script = MixScript::new()
        .load(0.0, DeckId::A, a)
        .load(0.0, DeckId::B, b)
        .human(0.0, ControlEvent::Crossfader { position: -1.0 })
        .play(0.0, DeckId::A)
        .play(30.0, DeckId::B)
        .crossfade(30.0, 45.0, DeckId::A, true)
        .human(
            60.0,
            ControlEvent::Transport {
                deck: DeckId::A,
                action: TransportAction::Pause,
            },
        )
        .load(105.0, DeckId::A, a_again)
        .human(
            120.0,
            ControlEvent::Transport {
                deck: DeckId::B,
                action: TransportAction::Pause,
            },
        )
        .human(120.0, ControlEvent::Crossfader { position: -1.0 })
        .play(123.0, DeckId::A);
    let session_dir = dir.path().join("sessions").join("s1");
    let session = record(script, 210.0, &session_dir, BitDepth::Pcm24);
    assert!((session.duration_s - 210.0).abs() < 1e-6);
    assert!(session.duration_s >= MIN_SESSION_S);
    assert!(session.gaps.is_empty());
    assert_eq!(session.tracks.len(), 2);
    assert!(session.events.iter().all(|e| e.human));

    let report = analyse(&session, &DEFAULT_WEIGHTS).unwrap();
    // Structure: two transitions, five axes each, in order.
    assert_eq!(report.transitions.len(), 2, "{}", report.to_markdown("r"));
    assert_eq!(report.scoring_version, SCORING_VERSION);
    for t in &report.transitions {
        let axes: Vec<Axis> = t.axes.iter().map(|a| a.axis).collect();
        assert_eq!(axes, Axis::ALL.to_vec());
        assert!(t.overall.is_some());
    }
    let (t1, t2) = (&report.transitions[0], &report.transitions[1]);
    assert!(t1.blend && (t1.from_deck, t1.to_deck) == (DeckId::A, DeckId::B));
    assert_eq!(t1.from_track.label, "Fixture — First");
    assert_eq!(t1.faults(), 0, "{}", report.to_markdown("r"));
    assert!(!t2.blend && (t2.from_deck, t2.to_deck) == (DeckId::B, DeckId::A));
    let dead = t2.axis(Axis::DeadAir).unwrap();
    assert!(dead.fault && (dead.metrics["total_s"].as_f64().unwrap() - 3.0).abs() < 0.25);
    assert!(report.overall.unwrap() < t1.overall.unwrap());
    assert_eq!(report.energy.len(), 7); // 0:00, 0:30 … 3:00
    assert!(t1.from_position_s.is_some() && t1.to_position_s.is_some());

    // Deterministic: the same session analyses to the same report, also when reloaded.
    let reloaded = Session::load(&session_dir).unwrap();
    assert_eq!(analyse(&reloaded, &DEFAULT_WEIGHTS).unwrap(), report);

    // Stored in the library and read back.
    let lib = Library::open(&dir.path().join("lib.db")).unwrap();
    let id = lib
        .create_session(&session_dir, session.sample_rate, 24)
        .unwrap();
    lib.add_session_events(id, &event_rows(&session)).unwrap();
    lib.finish_session_recording(id, session.duration_s)
        .unwrap();
    store_report(&lib, id, &report).unwrap();
    let row = lib.get_session(id).unwrap().unwrap();
    assert_eq!(row.status, SessionStatus::Analysed);
    assert_eq!(row.transition_count, 2);
    assert_eq!(lib.session_events(id).unwrap().len(), session.events.len());
    let back = load_report(&lib, &row).unwrap();
    // Everything a person reads survives the round trip (raw metric floats may differ in
    // their last digit through JSON text, so compare what is shown).
    assert_eq!(back.overall, report.overall);
    assert_eq!(back.transitions.len(), report.transitions.len());
    for (b, r) in back.transitions.iter().zip(&report.transitions) {
        assert_eq!(
            (b.start_s, b.end_s, b.blend, b.mixed_by),
            (r.start_s, r.end_s, r.blend, r.mixed_by)
        );
        for (x, y) in b.axes.iter().zip(&r.axes) {
            assert_eq!(
                (x.axis, x.score, x.fault, &x.headline, &x.tips),
                (y.axis, y.score, y.fault, &y.headline, &y.tips)
            );
            let texts = |a: &AxisReport| {
                a.findings
                    .iter()
                    .map(|f| f.text.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(texts(x), texts(y));
        }
    }
    assert_eq!(
        back.to_markdown("Practice mix"),
        report.to_markdown("Practice mix")
    );

    // Markdown export.
    let md = back.to_markdown("Practice mix");
    assert!(md.contains("## Transition 1 · 0:3"), "{md}");
    assert!(
        md.contains("## Transition 2 · 2:00–2:03 · Deck B → Deck A"),
        "{md}"
    );
    assert!(md.contains("| Dead air |") && md.contains("- *Dead air:*"));
    assert!(md.contains("Length 3:30 · 2 transitions"));
}
