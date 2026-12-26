//! Phase 1 end-to-end: drills recorded through the real engine (master tap → session),
//! analysed by the normal pipeline, stored with their kind and plan, scored per rep,
//! found by the recording library's filters, aggregated by the progress dashboard and
//! exported (Markdown with coach tips + PDF).

use wheelsync_audio::output::BitDepth;
use wheelsync_coach::drill::{DrillKind, DrillPlan, DrillResult};
use wheelsync_coach::practice::{drill_of, session_markdown, share_text};
use wheelsync_coach::testkit::*;
use wheelsync_coach::*;
use wheelsync_core::{ControlEvent, DeckId};
use wheelsync_library::{Library, SessionFilter};

const BPM: f64 = 128.0;
/// 8 bars at 128 BPM.
const PHRASE_S: f64 = 15.0;
const REP_S: f64 = 45.0;
const OUT: u64 = 21;
const IN: u64 = 22;

fn tracks() -> (
    wheelsync_audio::engine::PreparedTrack,
    wheelsync_audio::engine::PreparedTrack,
) {
    (
        synth_track(OUT, "Outgoing", &Synth::new(BPM, 120.0)),
        synth_track(IN, "Incoming", &Synth::new(BPM, 120.0)),
    )
}

/// The drill's re-cue at the start of rep `rep` (automation, as the app sends it).
fn recue(mut s: MixScript, plan: &DrillPlan, rep: u32, t: f64) -> MixScript {
    for ev in plan.rep_setup(rep, Some(BPM as f32), Some(BPM as f32)) {
        s = s.at(t, Step::Auto(ev));
    }
    s
}

/// One learner rep: B started `late_beats` after A's second phrase line, an 8-bar
/// crossfade, then B on its own until the next rep.
fn rep(s: MixScript, t0: f64, late_beats: f64) -> MixScript {
    let start = t0 + PHRASE_S + late_beats * 60.0 / BPM;
    s.play(start, DeckId::B)
        .crossfade(start, start + PHRASE_S, DeckId::A, true)
}

fn store(lib: &Library, session: &Session, plan: &DrillPlan, report: &SessionReport) -> i64 {
    let id = lib
        .create_session_kind(&session.dir, SR, 16, plan.kind.key(), Some(&plan.to_json()))
        .unwrap();
    lib.finish_session_recording(id, session.duration_s)
        .unwrap();
    store_report(lib, id, report).unwrap();
    id
}

#[test]
fn loop_drill_scores_each_rep_and_flows_into_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = tracks();
    let mut plan = DrillPlan::new(
        DrillKind::Loop,
        OUT,
        IN,
        "Outgoing",
        "Incoming",
        3,
        70.0,
        0.0,
        0.0,
    );
    let mut s = MixScript::new()
        .load(0.0, DeckId::A, a)
        .load(0.0, DeckId::B, b)
        .human(0.0, ControlEvent::MasterVolume { value: 0.8 });
    // Rep 2 starts B one beat late: off the bar line against A.
    for (r, late) in [(0u32, 0.0), (1, 1.0), (2, 0.0)] {
        let t0 = r as f64 * REP_S;
        plan.mark_rep(t0);
        s = recue(s, &plan, r, t0);
        s = rep(s, t0, late);
    }
    let session = record(s, 3.0 * REP_S, &dir.path().join("loop"), BitDepth::Pcm16);
    let report = analyse(&session, &DEFAULT_WEIGHTS).unwrap();
    let res = DrillResult::score(&plan, &report);
    let md = report.to_markdown("loop");
    assert_eq!(res.reps.len(), 3, "{md}");
    for r in &res.reps {
        assert!(
            r.transition.is_some(),
            "rep {} has no transition\n{md}",
            r.rep
        );
    }
    let (s0, s1, s2) = (
        res.reps[0].score.unwrap(),
        res.reps[1].score.unwrap(),
        res.reps[2].score.unwrap(),
    );
    assert!(s0 >= 70.0 && s2 >= 70.0, "clean reps pass: {s0} {s2}\n{md}");
    assert!(s1 < s0, "the late rep scores lower: {s1} vs {s0}\n{md}");
    let phrase = res.reps[1].axes[Axis::PhraseAlignment.index()].unwrap();
    assert!(phrase < 100.0, "late start is a phrase fault\n{md}");
    assert_eq!(res.passed() as u32, 2 + u32::from(s1 >= 70.0));
    // The re-cue cuts (B → A) are transitions in the report but not reps.
    assert!(report.transitions.len() >= 3);

    // Library: stored as a loop drill, found by kind, pair and score band.
    let lib = Library::open_in_memory().unwrap();
    let id = store(&lib, &session, &plan, &report);
    let row = lib.get_session(id).unwrap().unwrap();
    assert_eq!(row.kind, "loop");
    assert_eq!(drill_of(&row), Some(plan.clone()));
    let found = |f: SessionFilter| lib.search_sessions(&f).unwrap().len();
    assert_eq!(
        found(SessionFilter {
            kinds: vec!["loop".into()],
            ..Default::default()
        }),
        1
    );
    assert_eq!(
        found(SessionFilter {
            kinds: vec!["blind".into()],
            ..Default::default()
        }),
        0
    );
    assert_eq!(
        found(SessionFilter {
            track_pair: Some((IN as i64, OUT as i64)),
            ..Default::default()
        }),
        1
    );
    let o = row.overall_score.unwrap();
    assert_eq!(
        found(SessionFilter {
            score: Some((o.floor(), o.floor() + 1.0)),
            ..Default::default()
        }),
        1
    );

    // Progress: one session point, the pair has every forward rep.
    let trans = lib.scored_transitions().unwrap();
    let p = progress::progress(&trans, &lib.list_sessions().unwrap(), row.started_at, 0);
    assert_eq!(p.points.len(), 1);
    assert_eq!(p.streak.current, 1);
    let pair = p
        .pairs
        .iter()
        .find(|x| (x.a, x.b) == (OUT as i64, IN as i64))
        .unwrap();
    assert!(pair.transitions >= 3);
    let hist = progress::pair_history(&trans, OUT as i64, IN as i64);
    assert_eq!(hist.iter().filter(|h| h.forward).count(), 3);

    // Export: drill table, content-library coach tip for the late rep, valid PDF.
    let md = session_markdown(&row, &load_report(&lib, &row).unwrap());
    assert!(md.starts_with("# Loop drill — "), "{md}");
    assert!(md.contains("## Loop drill"), "{md}");
    assert!(md.contains("| 2 |"), "{md}");
    assert!(md.contains("**Coach tips**"), "{md}");
    let pdf = pdf::markdown_to_pdf(&md, "Loop drill");
    assert!(pdf.starts_with(b"%PDF-1.4"));
    let share = share_text(&report, res.reps[1].transition.unwrap()).unwrap();
    assert!(share.contains("Phrase alignment"), "{share}");
}

#[test]
fn tempo_ladder_offsets_the_incoming_deck_and_blind_scores_drift_only() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = tracks();
    let mut plan = DrillPlan::new(
        DrillKind::TempoLadder,
        OUT,
        IN,
        "Outgoing",
        "Incoming",
        2,
        70.0,
        0.0,
        0.0,
    );
    let mut s = MixScript::new()
        .load(0.0, DeckId::A, a)
        .load(0.0, DeckId::B, b)
        .human(0.0, ControlEvent::MasterVolume { value: 0.8 });
    for r in 0..2u32 {
        let t0 = r as f64 * REP_S;
        plan.mark_rep(t0);
        s = recue(s, &plan, r, t0);
        if r == 0 {
            // The learner matches the +2 % rung by ear before starting B.
            s = s.human(
                t0 + 5.0,
                ControlEvent::Pitch {
                    deck: DeckId::B,
                    position: 0.0,
                    range_pct: 16,
                },
            );
        }
        // Rep 2 (−4 %) is left unmatched.
        s = rep(s, t0, 0.0);
    }
    let session = record(s, 2.0 * REP_S, &dir.path().join("ladder"), BitDepth::Pcm16);
    // The rung really reached the engine: B ran 4 % slow during rep 2.
    let ratio = session
        .timeline
        .iter()
        .filter(|f| f.t_s > REP_S + 20.0 && f.t_s < REP_S + 25.0)
        .map(|f| f.decks[DeckId::B.index()].tempo_ratio)
        .next()
        .unwrap();
    assert!((ratio - 0.96).abs() < 1e-3, "{ratio}");
    let report = analyse(&session, &DEFAULT_WEIGHTS).unwrap();
    let md = report.to_markdown("ladder");
    let res = DrillResult::score(&plan, &report);
    let d0 = res.reps[0].axes[Axis::BeatDrift.index()].unwrap();
    let d1 = res.reps[1].axes[Axis::BeatDrift.index()].unwrap();
    assert!(d0 >= 80.0, "matched rung locks: {d0}\n{md}");
    assert_eq!(d1, 0.0, "an unmatched rung never lines up\n{md}");
    assert!(res.reps[0].passed && !res.reps[1].passed, "{md}");
    // Overall the unmatched rep still looks fine; that's why the ladder scores drift.
    let t1 = &report.transitions[res.reps[1].transition.unwrap()];
    assert!(t1.overall.unwrap() >= 70.0);
    assert_eq!(res.reps[1].score, Some(0.0));
    assert_eq!(res.top_rung_pct(), Some(2.0));
    assert!(
        res.summary().contains("matched up to 2 % off"),
        "{}",
        res.summary()
    );

    // Scored as a blind drill: beat drift alone too; as a loop drill: overall.
    let blind = DrillPlan {
        kind: DrillKind::Blind,
        ..plan.clone()
    };
    let rb = DrillResult::score(&blind, &report);
    assert_eq!(rb.reps[0].score, Some(d0));
    assert_eq!(rb.reps[1].score, Some(0.0));
    let lp = DrillPlan {
        kind: DrillKind::Loop,
        ..plan.clone()
    };
    assert_eq!(DrillResult::score(&lp, &report).reps[1].score, t1.overall);
}
