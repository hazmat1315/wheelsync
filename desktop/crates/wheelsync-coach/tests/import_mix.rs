//! End-to-end headless import (Phase 3): a mix recorded "in another DJ app" — rendered
//! straight to a WAV file, no engine, no deck metadata — is imported into a library,
//! analysed, stored as an `imported` session, found again through the session filters,
//! read back, exported as Markdown and turned into a share card.

use std::sync::Mutex;
use wheelsync_audio::AudioBuffer;
use wheelsync_audio::decode::write_wav_pcm16;
use wheelsync_coach::testkit::*;
use wheelsync_coach::*;
use wheelsync_core::TrackSource;
use wheelsync_library::{KIND_IMPORTED, Library, NewTrack, SessionFilter, SessionStatus};

fn track(
    bpm: f64,
    seed: u32,
    bass_hz: Option<f32>,
    bright: bool,
    level: Option<f32>,
) -> AudioBuffer {
    let mut s = Synth::new(bpm, 170.0).patterned(seed);
    if let Some(b) = bass_hz {
        s.bass_hz = b;
    }
    if let Some(l) = level {
        s.level = l;
    }
    s.bright = bright;
    synth_audio(&s)
}

/// A → B blend over 90–106 s, B (124 BPM) pitched up to A's 128.
fn mix(a: &AudioBuffer, b: &AudioBuffer) -> AudioBuffer {
    render_mix(
        &[
            MixPart {
                audio: a,
                at_s: 0.0,
                src_start_s: 0.0,
                speed: 1.0,
                gain: Box::new(fade(90.0, 106.0, false)),
            },
            MixPart {
                audio: b,
                at_s: 45.0 * 4.0 * 60.0 / 128.0,
                src_start_s: 0.0,
                speed: 128.0 / 124.0,
                gain: Box::new(fade(90.0, 106.0, true)),
            },
        ],
        200.0,
    )
}

#[test]
fn an_outside_recording_imports_scores_stores_and_shares() {
    let dir = tempfile::tempdir().unwrap();
    let a = track(128.0, 11, None, false, None);
    let b = track(124.0, 29, Some(73.42), true, Some(0.42));
    let set = dir.path().join("friday set.wav");
    write_wav_pcm16(&set, &mix(&a, &b)).unwrap();

    // A is in the library; B is a loose file the user picked.
    let a_path = dir.path().join("alpha.wav");
    let b_path = dir.path().join("bravo.wav");
    write_wav_pcm16(&a_path, &a).unwrap();
    write_wav_pcm16(&b_path, &b).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let a_id = lib
        .add_track(&NewTrack {
            title: "Alpha".into(),
            artist: "Fixture".into(),
            duration_ms: 170_000,
            bpm: Some(128.0),
            key: None,
            path: a_path.clone(),
            source: TrackSource::Local,
            source_id: None,
        })
        .unwrap();
    assert_eq!(lib.track_id_by_path(&a_path).unwrap(), Some(a_id));
    let library = Mutex::new(lib);
    let sources = vec![
        SourceTrack {
            path: a_path,
            library_id: Some(a_id as u64),
            title: "Alpha".into(),
            artist: "Fixture".into(),
        },
        SourceTrack {
            path: b_path,
            library_id: None,
            title: "Bravo".into(),
            artist: String::new(),
        },
    ];

    let steps = Mutex::new(Vec::<String>::new());
    let progress = |s: &str| steps.lock().unwrap().push(s.to_owned());
    let (id, report) = practice::import_mix(
        &library,
        &dir.path().join("sessions"),
        &set,
        sources,
        &DEFAULT_WEIGHTS,
        &progress,
    )
    .unwrap();
    assert!(
        steps.lock().unwrap().len() >= 3,
        "{:?}",
        steps.lock().unwrap()
    );

    // Tier 2: both sources aligned, one attributed blend A → B.
    let imp = report.import.as_ref().unwrap();
    assert_eq!((imp.tier, imp.file_name.as_str()), (2, "friday set.wav"));
    assert_eq!(report.transitions.len(), 1, "{:#?}", report.transitions);
    let t = &report.transitions[0];
    assert!(matches!(t.attribution, report::Attribution::Aligned { .. }));
    assert_eq!(t.from_track.id, Some(a_id as u64));
    assert_eq!(t.to_track.id, None);

    // Stored like any session, marked imported, no deck metadata needed.
    let lib = library.lock().unwrap();
    let rows = lib
        .search_sessions(&SessionFilter {
            kinds: vec![KIND_IMPORTED.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!((row.id, row.kind.as_str()), (id, KIND_IMPORTED));
    assert_eq!(row.status, SessionStatus::Analysed);
    assert_eq!(row.transition_count, 1);
    assert!(row.overall_score.is_some());
    // The library track filter finds it through the aligned source.
    let by_track = lib
        .search_sessions(&SessionFilter {
            track: Some(a_id),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_track.iter().map(|r| r.id).collect::<Vec<_>>(), vec![id]);
    // Other kinds don't see it.
    let guided = lib
        .search_sessions(&SessionFilter {
            kinds: vec!["guided".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(guided.is_empty());

    // Round trip: what the UI reads back is what was analysed.
    let back = load_report(&lib, row).unwrap();
    assert_eq!(back.import, report.import);
    assert_eq!(back.transitions.len(), 1);
    assert_eq!(back.transitions[0].attribution, t.attribution);
    assert_eq!(back.overall, report.overall);

    let md = back.to_markdown("Imported mix");
    assert!(md.contains("friday set.wav"), "{md}");
    assert!(md.contains("Tier 2: 2 of 2 source tracks aligned"), "{md}");
    assert!(!md.contains("Deck A"), "{md}");

    let card = share::share_card(row, &back);
    assert_eq!(card.kind, "Imported mix");
    assert_eq!(card.transitions, 1);
    assert!(card.alt_text().contains("Imported mix"));

    // The session directory holds the converted recording and its import metadata.
    let session = Session::load(&row.dir).unwrap();
    let info = session.import.as_ref().unwrap();
    assert_eq!(info.file_name, "friday set.wav");
    assert_eq!(info.sources.len(), 2);
    assert!(session.wav_path().exists());
}

#[test]
fn a_recording_without_sources_is_scored_audio_only() {
    let dir = tempfile::tempdir().unwrap();
    let a = track(128.0, 11, None, false, None);
    let b = track(124.0, 29, Some(73.42), true, Some(0.42));
    let set = dir.path().join("set.wav");
    write_wav_pcm16(&set, &mix(&a, &b)).unwrap();
    let library = Mutex::new(Library::open_in_memory().unwrap());
    let (_, report) = practice::import_mix(
        &library,
        &dir.path().join("sessions"),
        &set,
        Vec::new(),
        &DEFAULT_WEIGHTS,
        &|_| {},
    )
    .unwrap();
    assert_eq!(report.import.as_ref().unwrap().tier, 1);
    assert_eq!(report.transitions.len(), 1, "{:#?}", report.transitions);
    let t = &report.transitions[0];
    assert_eq!(t.attribution, report::Attribution::AudioOnly);
    // Beat drift is an estimate, never a number of milliseconds.
    let drift = t.axis(Axis::BeatDrift).unwrap();
    assert_eq!(drift.score, None);
    assert!(drift.metrics.get("p90_ms").is_none_or(|v| v.is_null()));
    assert!(
        report
            .to_markdown("Imported mix")
            .contains("Tier 1: audio only")
    );
}

#[test]
fn a_too_short_recording_is_refused_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let short = synth_audio(&Synth::new(128.0, 20.0));
    let set = dir.path().join("clip.wav");
    write_wav_pcm16(&set, &short).unwrap();
    let library = Mutex::new(Library::open_in_memory().unwrap());
    let root = dir.path().join("sessions");
    let err = practice::import_mix(&library, &root, &set, Vec::new(), &DEFAULT_WEIGHTS, &|_| {})
        .unwrap_err();
    assert!(err.to_string().contains("at least a minute"), "{err}");
    assert!(library.lock().unwrap().list_sessions().unwrap().is_empty());
    let left = std::fs::read_dir(&root).map_or(0, |d| d.count());
    assert_eq!(left, 0, "session directory removed");
}
