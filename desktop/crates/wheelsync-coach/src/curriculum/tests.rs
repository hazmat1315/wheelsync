use super::*;
use crate::report::{AxisReport, MixedBy, TrackLabel};
use serde_json::json;
use std::path::Path;
use wheelsync_core::DeckId;

/// A transition from track `from` to `to` with the given axis scores (`None` = n/a).
fn tr(index: usize, from: u64, to: u64, scores: [Option<f32>; 5]) -> TransitionReport {
    let axes = Axis::ALL
        .into_iter()
        .map(|a| AxisReport {
            axis: a,
            score: scores[a.index()],
            fault: false,
            headline: String::new(),
            findings: vec![],
            tips: vec![],
            metrics: match a {
                Axis::BeatDrift => json!({"max_ms": 25.0}),
                _ => json!({}),
            },
        })
        .collect();
    TransitionReport {
        index,
        start_s: 30.0 + 40.0 * index as f64,
        end_s: 60.0 + 40.0 * index as f64,
        crossover_s: 45.0 + 40.0 * index as f64,
        from_deck: DeckId::A,
        to_deck: DeckId::B,
        from_track: TrackLabel {
            id: Some(from),
            label: "One".into(),
        },
        to_track: TrackLabel {
            id: Some(to),
            label: "Two".into(),
        },
        blend: true,
        mixed_by: MixedBy::Human,
        axes,
        overall: Some(80.0),
        key_warning: None,
        key_check: true,
        drift_point_s: None,
        from_position_s: None,
        to_position_s: None,
        attribution: crate::report::Attribution::Engine,
    }
}

/// Scores with beat drift `d` and phrase alignment `p`, other axes clean.
fn dp(d: Option<f32>, p: Option<f32>) -> [Option<f32>; 5] {
    let mut s = [Some(100.0); 5];
    s[Axis::BeatDrift.index()] = d;
    s[Axis::PhraseAlignment.index()] = p;
    s
}

fn report(ts: Vec<TransitionReport>) -> SessionReport {
    SessionReport {
        scoring_version: crate::SCORING_VERSION,
        duration_s: 300.0,
        transitions: ts,
        overall: Some(80.0),
        energy: vec![],
        energy_notes: vec![],
        notes: vec![],
        import: None,
    }
}

fn plan_id(id: &str) -> LessonPlan {
    plan_of(id).unwrap_or_else(|| panic!("lesson {id}"))
}

// ------------------------------------------------------------------ content

#[test]
fn every_pack_lesson_has_a_runnable_plan() {
    let c = content();
    assert_eq!(c.packs.len(), 8);
    let lessons: Vec<&Lesson> = c.packs.iter().flat_map(|p| &p.lesson).collect();
    assert_eq!(
        lessons.len(),
        55,
        "54 authored lessons + the guided first mix"
    );
    let mut scored = 0;
    for cur in &c.packs {
        for (i, l) in cur.lesson.iter().enumerate() {
            validate(&cur.pack, l).unwrap();
            let p = plan_of(&l.id).unwrap();
            assert_eq!((p.index, p.pack_id.as_str()), (i, cur.pack.id.as_str()));
            assert_eq!(p.is_scored(), !l.scored_by.is_empty(), "{}", l.id);
            if p.is_scored() {
                scored += 1;
                assert!(!p.gate.is_empty() && !p.focus.is_empty(), "{}", l.id);
                assert!(p.pass_rule().starts_with("Pass: "), "{}", l.id);
            }
        }
    }
    assert_eq!(scored, 33);
}

#[test]
fn guided_first_mix_is_lesson_one_of_beatmatching() {
    let g = guided_lesson();
    assert_eq!(g.id, "beatmatching.first_mix");
    let p = plan_id(&g.id);
    assert_eq!(
        (p.mode, p.index, p.pass_band),
        (Mode::Guided, 0, PassBand::Any)
    );
    assert_eq!(p.session_kind(), Some(KIND_GUIDED));
    assert_eq!(
        content().pack("beatmatching").unwrap().lesson[0].id,
        "beatmatching.first_mix"
    );
}

#[test]
fn validation_rejects_bad_practice_tables() {
    let c = content().pack("beatmatching").unwrap();
    let base = c
        .lesson
        .iter()
        .find(|l| l.id == "beatmatching.start_on_the_beat")
        .unwrap()
        .clone();
    validate(&c.pack, &base).unwrap();
    let bad = |f: &dyn Fn(&mut Lesson)| {
        let mut l = base.clone();
        f(&mut l);
        validate(&c.pack, &l).unwrap_err()
    };
    assert!(bad(&|l| l.practice.as_mut().unwrap().mode = "jam".into()).contains("mode"));
    assert!(bad(&|l| l.practice.as_mut().unwrap().drill = Some("spin".into())).contains("drill"));
    assert!(bad(&|l| l.practice.as_mut().unwrap().reps = Some(MAX_REPS + 1)).contains("reps"));
    assert!(bad(&|l| l.practice.as_mut().unwrap().pass_count = 9).contains("pass_count"));
    assert!(bad(&|l| l.practice.as_mut().unwrap().pass_count = 0).contains("pass_count"));
    assert!(bad(&|l| l.practice.as_mut().unwrap().pass_band = "great".into()).contains("band"));
    assert!(bad(&|l| l.practice.as_mut().unwrap().axes = vec!["clipping".into()]).contains("axis"));
    assert!(bad(&|l| l.practice = None).contains("no [lesson.practice]"));
    assert!(bad(&|l| l.scored_by = vec!["vibes".into()]).contains("unknown axis"));
    assert!(bad(&|l| l.skill = "juggling".into()).contains("skill"));
    assert!(bad(&|l| l.id = "phrasing.x".into()).contains("pack id"));
    let mut free = base.clone();
    let p = free.practice.as_mut().unwrap();
    p.mode = "free".into();
    assert!(validate(&c.pack, &free).unwrap_err().contains("drill mode"));
}

#[test]
fn pass_rules_and_targets_come_from_band_calibration() {
    let p = plan_id("beatmatching.start_on_the_beat");
    assert_eq!(p.mode, Mode::Drill(DrillKind::Loop));
    assert_eq!((p.reps, p.pass_count), (4, 3));
    assert_eq!(p.drill_target(), 80.0, "beat drift clean from 80");
    let r = p.pass_rule();
    assert!(r.contains("3 of 4 reps") && r.contains("Beat drift") && r.contains("80 or more"));

    let mild = plan_id("beatmatching.which_is_faster");
    assert_eq!(mild.drill_target(), 60.0, "beat drift mild from 60");
    assert_eq!(
        mild.pass_rule(),
        "Pass: 3 of 4 reps with Beat drift out of \"fix this first\" (60 or more)."
    );

    let multi = plan_id("phrasing.long_blend");
    assert_eq!(multi.drill_target(), DEFAULT_TARGET);
    assert!(multi.pass_rule().contains(" and "));

    let keys = plan_id("harmonic_mixing.build_a_run");
    assert_eq!(keys.mode, Mode::Free);
    assert!(
        keys.pass_rule()
            .contains("4 transitions with no likely key clash")
    );

    let read = plan_id("phrasing.count_the_bar");
    assert_eq!((read.mode, read.session_kind()), (Mode::Read, None));
    assert_eq!(read.pass_rule(), "Read the lesson, then mark it done.");

    let g = plan_id("beatmatching.first_mix");
    assert_eq!(g.pass_rule(), "Pass: complete 1 transition.");
}

#[test]
fn practice_axes_narrow_the_gate_but_not_the_focus() {
    let p = plan_id("harmonic_mixing.mixing_across_keys");
    assert_eq!(p.gate, vec![Target::Axis(Axis::PhraseAlignment)]);
    assert!(p.focus.contains(&Target::KeyClash));
    // Distant keys always raise the warning; the lesson is about mixing anyway.
    let mut t = tr(0, 1, 2, dp(None, Some(100.0)));
    t.key_warning = Some("Likely key clash".into());
    assert!(unit_passes(&p, &t));
    let strict = plan_id("harmonic_mixing.mood_shift");
    assert!(!unit_passes(&strict, &t));
}

#[test]
fn key_gate_is_unmeasured_when_the_check_never_ran() {
    // A missing key means the coach never compared anything: "no warning" must not
    // pass the gate (the honesty rule that a unit with nothing measured fails).
    let p = plan_id("harmonic_mixing.mood_shift");
    let mut t = tr(0, 1, 2, dp(None, Some(100.0)));
    t.key_check = false;
    assert!(!unit_passes(&p, &t), "keys unknown: unmeasured, not a pass");
    t.key_check = true;
    assert!(unit_passes(&p, &t), "keys compared, compatible");
    t.key_warning = Some("Likely key clash".into());
    assert!(!unit_passes(&p, &t), "keys compared, clash");
}

// ------------------------------------------------------------------ evaluation

#[test]
fn units_pass_on_calibrated_bands() {
    let clean = plan_id("beatmatching.start_on_the_beat"); // beat drift, clean
    let mild = plan_id("beatmatching.which_is_faster"); // beat drift, mild
    let cases = [
        (Some(85.0), true, true),
        (Some(80.0), true, true),
        (Some(79.0), false, true),
        (Some(60.0), false, true),
        (Some(59.0), false, false),
        // Not applicable (a hard cut): nothing measured, so not a pass.
        (None, false, false),
    ];
    for (d, c, m) in cases {
        let t = tr(0, 1, 2, dp(d, Some(100.0)));
        assert_eq!(unit_passes(&clean, &t), c, "clean {d:?}");
        assert_eq!(unit_passes(&mild, &t), m, "mild {d:?}");
    }
    // A Phase 0 fault is never clean even at a high score.
    let mut t = tr(0, 1, 2, dp(Some(90.0), None));
    t.axes[Axis::BeatDrift.index()].fault = true;
    assert!(!unit_passes(&clean, &t) && unit_passes(&mild, &t));
}

#[test]
fn multi_axis_units_skip_axes_that_did_not_apply() {
    let p = plan_id("phrasing.long_blend"); // phrase + drift, clean
    assert!(unit_passes(&p, &tr(0, 1, 2, dp(Some(90.0), Some(100.0)))));
    assert!(unit_passes(&p, &tr(0, 1, 2, dp(None, Some(100.0)))));
    assert!(!unit_passes(&p, &tr(0, 1, 2, dp(Some(90.0), Some(70.0)))));
    let s = unit_score(&p, &tr(0, 1, 2, dp(Some(90.0), Some(70.0)))).unwrap();
    assert!((s - 80.0).abs() < 1e-4);
    assert_eq!(unit_score(&p, &tr(0, 1, 2, dp(None, None))), None);
}

#[test]
fn free_lessons_judge_every_transition() {
    let p = plan_id("eq_mixing.gain_staging"); // gain + clipping clean, 3 needed
    let mut s = [Some(100.0); 5];
    let good = tr(0, 1, 2, s);
    s[Axis::GainMatch.index()] = Some(70.0);
    let bad = tr(1, 2, 3, s);
    let a = evaluate(&p, &report(vec![good.clone(), bad, good.clone()]), None);
    assert_eq!((a.units.len(), a.passed_units, a.passed), (3, 2, false));
    assert!((a.score.unwrap() - 95.0).abs() < 0.06);
    let a = evaluate(&p, &report(vec![good.clone(), good.clone(), good]), None);
    assert!(a.passed);
    let empty = evaluate(&p, &report(vec![]), None);
    assert_eq!(
        (empty.units.len(), empty.score, empty.passed),
        (0, None, false)
    );
}

#[test]
fn drill_lessons_judge_each_reps_transition() {
    let p = plan_id("beatmatching.start_on_the_beat"); // 3 of 4 clean
    let mut d = DrillPlan::new(DrillKind::Loop, 1, 2, "One", "Two", 4, 80.0, 0.0, 0.0);
    for m in [0.0, 40.0, 80.0, 120.0] {
        d.mark_rep(m);
    }
    // Rep windows [0,40) [40,80) [80,120) [120,∞): transitions start 30/70/110/150, with
    // re-cue (B → A) transitions in between that must be ignored.
    let mut ts = vec![
        tr(0, 1, 2, dp(Some(90.0), None)),
        tr(1, 1, 2, dp(Some(85.0), None)),
        tr(2, 1, 2, dp(Some(50.0), None)),
        tr(3, 1, 2, dp(Some(95.0), None)),
    ];
    let mut recue = tr(9, 2, 1, dp(Some(10.0), None));
    recue.start_s = 75.0;
    ts.push(recue);
    let a = evaluate(&p, &report(ts.clone()), Some(&d));
    assert_eq!(a.units.len(), 4);
    assert_eq!(
        a.units.iter().map(|u| u.passed).collect::<Vec<_>>(),
        [true, true, false, true]
    );
    assert!(a.passed);
    assert!((a.score.unwrap() - 80.0).abs() < 0.06);
    // A rep with no transition fails; 2 of 4 isn't enough.
    ts.remove(3);
    let a = evaluate(&p, &report(ts), Some(&d));
    assert_eq!(
        a.units[3],
        Unit {
            transition: None,
            score: None,
            passed: false
        }
    );
    assert!(!a.passed);
}

#[test]
fn reading_lessons_never_pass_from_a_session() {
    let p = plan_id("phrasing.count_the_bar");
    let a = evaluate(
        &p,
        &report(vec![tr(0, 1, 2, dp(Some(90.0), Some(90.0)))]),
        None,
    );
    assert!(!a.passed);
}

// ------------------------------------------------------------------ lesson report

#[test]
fn focus_tips_are_lesson_axes_only_worst_first() {
    let p = plan_id("beatmatching.long_hold"); // beat drift
    let mut s = dp(Some(50.0), Some(30.0));
    s[Axis::GainMatch.index()] = Some(10.0);
    let r = report(vec![
        tr(0, 1, 2, s),
        tr(1, 1, 2, dp(Some(70.0), Some(100.0))),
    ]);
    let a = evaluate(&p, &r, None);
    let tips = focus_tips(&p, &r, &a);
    assert!(!tips.is_empty() && tips.len() <= FOCUS_TIPS);
    assert!(tips.iter().all(|t| t.axis == "beat_drift"), "{tips:?}");
    assert_eq!(tips[0].severity, Severity::Bad);
    let ids: std::collections::BTreeSet<_> = tips.iter().map(|t| &t.id).collect();
    assert_eq!(ids.len(), tips.len(), "no repeated tips");

    // Nothing to fix: one clean tip on what to keep doing.
    let r = report(vec![tr(0, 1, 2, dp(Some(95.0), Some(100.0)))]);
    let a = evaluate(&p, &r, None);
    let tips = focus_tips(&p, &r, &a);
    assert_eq!(tips.len(), 1);
    assert_eq!(
        (tips[0].axis.as_str(), tips[0].severity),
        ("beat_drift", Severity::Clean)
    );
}

#[test]
fn transition_tips_put_the_lessons_axes_first() {
    let p = plan_id("phrasing.clean_exit");
    let mut s = dp(Some(50.0), Some(30.0));
    s[Axis::GainMatch.index()] = Some(10.0);
    let tips = crate::report::coach_tips(&tr(0, 1, 2, s));
    assert!(tips.len() >= 2);
    let ordered = order_tips(&p, tips);
    assert_eq!(ordered[0].axis, "phrase_alignment");
}

#[test]
fn focus_markdown_states_rule_and_result() {
    let p = plan_id("beatmatching.long_hold");
    let r = report(vec![tr(0, 1, 2, dp(Some(95.0), Some(100.0)))]);
    let a = evaluate(&p, &r, None);
    let f = Focus {
        tips: focus_tips(&p, &r, &a),
        title: "Holding a 32 bar blend".into(),
        objective: "Hold it.".into(),
        pass_rule: p.pass_rule(),
        attempt: a,
        unit: "reps",
        plan: p,
    };
    assert!(f.targets(Axis::BeatDrift) && !f.targets(Axis::GainMatch));
    let md = f.to_markdown();
    assert!(md.starts_with("## Lesson: Holding a 32 bar blend"));
    assert!(
        md.contains("not passed yet (1/1 reps passed, lesson score 95)"),
        "{md}"
    );
    assert!(md.contains("Targets: Beat drift"));
}

// ------------------------------------------------------------------ storage round trip

fn store(lib: &Library, kind: &str, lesson: Option<&str>, r: &SessionReport) -> SessionRow {
    let id = lib
        .create_session_kind(Path::new("/s"), 48_000, 16, kind, None)
        .unwrap();
    lib.set_session_lesson(id, lesson).unwrap();
    lib.finish_session_recording(id, 300.0).unwrap();
    crate::store_report(lib, id, r).unwrap();
    lib.get_session(id).unwrap().unwrap()
}

#[test]
fn record_stores_and_replaces_the_attempt() {
    let lib = Library::open_in_memory().unwrap();
    let r = report(vec![tr(0, 1, 2, dp(Some(95.0), Some(96.0)))]);
    let row = store(&lib, KIND_FREE, Some("phrasing.long_blend"), &r);
    let a = record(&lib, &row, &crate::load_report(&lib, &row).unwrap())
        .unwrap()
        .unwrap();
    assert!(!a.passed, "needs 2 clean transitions");
    let r2 = report(vec![
        tr(0, 1, 2, dp(Some(95.0), Some(96.0))),
        tr(1, 2, 3, dp(Some(85.0), Some(100.0))),
    ]);
    crate::store_report(&lib, row.id, &r2).unwrap();
    let a = record(&lib, &row, &r2).unwrap().unwrap();
    assert!(a.passed);
    let rows = lib.lesson_results().unwrap();
    assert_eq!(rows.len(), 1, "re-analysis replaces");
    assert_eq!(
        (rows[0].passed, rows[0].units, rows[0].passed_units),
        (true, 2, 2)
    );
    assert_eq!(rows[0].at, row.started_at);

    // Untagged, unknown and reading lessons record nothing.
    let free = store(&lib, KIND_FREE, None, &r);
    assert_eq!(record(&lib, &free, &r).unwrap(), None);
    let gone = store(&lib, KIND_FREE, Some("phrasing.renamed_away"), &r);
    assert_eq!(record(&lib, &gone, &r).unwrap(), None);
    let read = store(&lib, KIND_FREE, Some("phrasing.count_the_bar"), &r);
    assert_eq!(record(&lib, &read, &r).unwrap(), None);
    assert_eq!(lib.lesson_results().unwrap().len(), 1);
}

#[test]
fn phase1_guided_mixes_backfill_lesson_one() {
    let lib = Library::open_in_memory().unwrap();
    let r = report(vec![tr(0, 1, 2, dp(Some(40.0), Some(20.0)))]);
    let done = store(&lib, KIND_GUIDED, None, &r);
    let pending = lib
        .create_session_kind(Path::new("/p"), 48_000, 16, KIND_GUIDED, None)
        .unwrap();
    let free = store(&lib, KIND_FREE, None, &r);
    assert_eq!(backfill_guided(&lib).unwrap(), 2);
    assert_eq!(backfill_guided(&lib).unwrap(), 0, "idempotent");
    let tag = |id| lib.get_session(id).unwrap().unwrap().lesson_id;
    assert_eq!(tag(done.id).as_deref(), Some("beatmatching.first_mix"));
    assert_eq!(tag(pending).as_deref(), Some("beatmatching.first_mix"));
    assert_eq!(tag(free.id), None);
    let c = course(&lib.lesson_results().unwrap());
    // Any completed transition passes the guided lesson, whatever it scored.
    assert!(c.status("beatmatching.first_mix").passed);
    assert_eq!(
        c.pack("beatmatching").unwrap().next.as_deref(),
        Some("beatmatching.hear_the_flam")
    );
}

// ------------------------------------------------------------------ progress + mastery

fn res(id: i64, lesson: &str, at: i64, score: Option<f32>, passed: bool) -> LessonResultRow {
    LessonResultRow {
        id,
        lesson_id: lesson.into(),
        session_id: Some(id),
        at,
        score,
        passed,
        units: 1,
        passed_units: passed as u32,
        scoring_version: Some(1),
    }
}

#[test]
fn mastery_needs_history_not_one_run() {
    use Mastery::*;
    assert_eq!(mastery_of(&[], 0, 3, true), None);
    assert_eq!(
        mastery_of(&[100.0], 1, 3, true),
        Bronze,
        "one perfect run is bronze"
    );
    assert_eq!(mastery_of(&[80.0, 80.0], 2, 3, true), Bronze);
    assert_eq!(mastery_of(&[80.0, 80.0, 80.0], 2, 3, true), Silver);
    assert_eq!(
        mastery_of(&[80.0, 80.0, 80.0], 1, 3, true),
        Bronze,
        "half the lessons"
    );
    assert_eq!(
        mastery_of(&[70.0, 72.0, 74.0], 3, 3, true),
        Bronze,
        "mean under 75"
    );
    let g = [90.0, 88.0, 86.0, 92.0, 95.0];
    assert_eq!(mastery_of(&g, 3, 3, true), Gold);
    assert_eq!(
        mastery_of(&g, 2, 3, true),
        Silver,
        "gold needs every lesson"
    );
    assert_eq!(
        mastery_of(&[99.0, 99.0, 99.0, 99.0, 65.0], 3, 3, true),
        Silver,
        "one weak run in the window blocks gold"
    );
    // Old weak runs fall out of the window.
    assert_eq!(
        mastery_of(&[20.0, 30.0, 90.0, 90.0, 90.0, 90.0, 90.0], 3, 3, true),
        Gold
    );
    assert_eq!(
        mastery_of(&g, 3, 3, false),
        Bronze,
        "unmeasurable caps at bronze"
    );
    assert!(Gold > Silver && Silver > Bronze && Bronze > None);
    assert_eq!(Gold.rank(), 3);
}

#[test]
fn course_progress_sequences_and_grades() {
    let rs = vec![
        res(1, "beatmatching.first_mix", 10, Some(50.0), true),
        res(2, "beatmatching.start_on_the_beat", 20, Some(60.0), false),
        res(3, "beatmatching.start_on_the_beat", 30, Some(88.0), true),
        res(4, "beatmatching.start_on_the_beat", 40, Some(70.0), false),
        LessonResultRow {
            session_id: None,
            ..res(5, "beatmatching.hear_the_flam", 5, None, true)
        },
    ];
    let c = course(&rs);
    let s = c.status("beatmatching.start_on_the_beat");
    assert_eq!(
        (s.attempts, s.best, s.last, s.passed, s.completed_at),
        (3, Some(88.0), Some(70.0), true, Some(30))
    );
    assert_eq!(c.status("phrasing.clean_exit"), LessonStatus::default());
    let bm = c.pack("beatmatching").unwrap();
    assert_eq!((bm.done, bm.total), (3, 9));
    assert_eq!(bm.next.as_deref(), Some("beatmatching.headphone_cueing"));
    assert_eq!(c.next_lesson(), Some("beatmatching.headphone_cueing"));
    assert_eq!((c.done(), c.total()), (3, 55));
    assert_eq!(c.skills.len(), 24);
    let skill = |k: &str| c.skills.iter().find(|s| s.skill == k).unwrap();
    let pa = skill("phase_alignment");
    assert_eq!(pa.level, Mastery::Bronze);
    assert_eq!(
        (pa.scored_attempts, pa.lessons_done, pa.lessons_total),
        (3, 2, 3)
    );
    assert!((pa.recent.unwrap() - 72.666).abs() < 0.01);
    assert_eq!(skill("tempo_matching").level, Mastery::None);
    // Scratching has no measured axis yet: bronze at most.
    assert!(!skill("record_hand").measurable);
    // The guided lesson teaches headphone cueing, scored on phrase alignment.
    assert!(skill("headphone_cueing").measurable);
    assert_eq!(skill("headphone_cueing").level, Mastery::Bronze);
    // Key-only lessons are checked, not scored.
    assert!(!skill("key_compatible_selection").measurable);
}

#[test]
fn completed_course_has_no_next_lesson() {
    let rs: Vec<LessonResultRow> = content()
        .packs
        .iter()
        .flat_map(|p| &p.lesson)
        .enumerate()
        .map(|(i, l)| res(i as i64, &l.id, i as i64, Some(95.0), true))
        .collect();
    let c = course(&rs);
    assert_eq!(c.next_lesson(), None);
    assert_eq!(c.done(), c.total());
    // Every measurable skill with one attempt per lesson: no gold without 5 attempts.
    assert!(c.skills.iter().all(|s| s.level >= Mastery::Bronze));
}

#[test]
fn skill_labels_are_readable() {
    assert_eq!(skill_label("tempo_matching"), "Tempo matching");
    assert_eq!(
        skill_label("eq_cuts"),
        "EQ cuts",
        "from the pack's skill_names"
    );
    assert_eq!(skill_label("unknown_skill"), "Unknown skill");
    assert_eq!(humanise(""), "");
    for c in &content().packs {
        assert_eq!(
            c.pack.skill_names.len(),
            c.pack.skills.len(),
            "{}",
            c.pack.id
        );
    }
    assert_eq!(Target::KeyClash.label(), "Key compatibility");
    assert_eq!(
        Target::parse("beat_drift"),
        Some(Target::Axis(Axis::BeatDrift))
    );
    assert_eq!(Target::parse("spectral_overlap"), None);
}
