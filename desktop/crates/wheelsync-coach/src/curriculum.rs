//! The curriculum engine (Phase 2, spec §3.1–3.2): course mode over the content
//! library's lesson packs (`content/coach/curriculum/*.toml`).
//!
//! Everything a learner reads comes from the packs; this module only interprets them:
//!
//! * **Sequencing.** A pack's lessons run in file order. Every lesson is open (the spec's
//!   "learn while you mix" default); the *next* lesson is the first one not passed yet.
//! * **Practice.** A lesson's `[lesson.practice]` table links it to a practice session:
//!   a drill (`loop`, `tempo_ladder`, `blind`, from [`crate::drill`]), a free recording,
//!   or the guided first mix. Lessons without one are reading lessons the learner marks
//!   done.
//! * **Pass rule.** Each rep (drill) or transition (free, guided) is a *unit*. A unit
//!   passes when every gated axis lands in the lesson's `pass_band` or better, using the
//!   same per-axis calibration as the report-card tips ([`content::severity_of`]), so
//!   "clean" means the same thing on the card and in the course. The attempt passes when
//!   `pass_count` units pass. `key_clash` is not a score: a unit passes it when the
//!   coach compared the two tracks' keys and raised no "likely key clash" warning —
//!   with a key undetected the check never ran, so the unit counts as unmeasured.
//! * **Attempt score.** Mean over units of the mean of the lesson's `scored_by` axes:
//!   the number mastery and the course view track.
//! * **Mastery** per skill (bronze/silver/gold) comes from *history*, never a single
//!   run (spec §3.2): see [`mastery_of`].
//!
//! Storage is one row per attempt (`lesson_results`, library schema v9); progress and
//! mastery are recomputed from it, so changing a rule here re-grades history honestly.

use crate::content::{
    self, Curriculum, Lesson, Pack, RenderedTip, Severity, calibrated_band, card_tip, content,
    seed_of,
};
use crate::drill::{DEFAULT_TARGET, DrillKind, DrillPlan, DrillResult, MAX_REPS};
use crate::report::{Axis, SessionReport, TransitionReport};
use std::collections::BTreeMap;
use wheelsync_library::{
    KIND_FREE, KIND_GUIDED, LessonResultRow, Library, LibraryError, NewLessonResult, SessionRow,
    SessionStatus,
};

/// Attempts the mastery level looks back over.
pub const MASTERY_WINDOW: usize = 5;
/// Silver: at least this many scored attempts on the skill …
pub const SILVER_MIN_ATTEMPTS: usize = 3;
/// … averaging at least this over the last [`MASTERY_WINDOW`] …
pub const SILVER_MEAN: f32 = 75.0;
/// Gold: at least this many scored attempts …
pub const GOLD_MIN_ATTEMPTS: usize = 5;
/// … averaging at least this over the window …
pub const GOLD_MEAN: f32 = 85.0;
/// … with no attempt in the window below this (consistency, not one lucky run).
pub const GOLD_FLOOR: f32 = 70.0;
/// Most lesson-relevant tips shown at the top of a lesson report.
pub const FOCUS_TIPS: usize = 3;

// ------------------------------------------------------------------ lesson plan

/// Something a lesson is scored on: one of the five axes, or the passive key check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Axis(Axis),
    KeyClash,
}

impl Target {
    pub fn parse(k: &str) -> Option<Target> {
        match k {
            "key_clash" => Some(Target::KeyClash),
            k => Axis::from_key(k).map(Target::Axis),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Target::Axis(a) => a.key(),
            Target::KeyClash => "key_clash",
        }
    }

    /// Display name (from `axes.toml`, falling back to the axis label).
    pub fn label(self) -> String {
        content()
            .axis_info(self.key())
            .map(|a| a.name.clone())
            .unwrap_or_else(|| match self {
                Target::Axis(a) => a.label().to_owned(),
                Target::KeyClash => "Key clash".into(),
            })
    }
}

/// How a lesson is practised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Read the lesson, then mark it done.
    Read,
    /// The guided first mix walkthrough.
    Guided,
    /// A free practice recording.
    Free,
    Drill(DrillKind),
}

/// The band every gated axis must reach for a unit to pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassBand {
    /// `none`: the clean band.
    Clean,
    /// `mild`: anything but `bad`.
    Mild,
    /// `any`: completing a transition is enough.
    Any,
}

impl PassBand {
    pub fn from_key(k: &str) -> Option<PassBand> {
        match k {
            "none" => Some(PassBand::Clean),
            "mild" => Some(PassBand::Mild),
            "any" => Some(PassBand::Any),
            _ => None,
        }
    }

    /// Worst severity that still passes (`None` = anything).
    fn worst_allowed(self) -> Option<Severity> {
        match self {
            PassBand::Clean => Some(Severity::Clean),
            PassBand::Mild => Some(Severity::Mild),
            PassBand::Any => None,
        }
    }
}

/// A lesson's practice, parsed from its pack.
#[derive(Debug, Clone, PartialEq)]
pub struct LessonPlan {
    pub lesson_id: String,
    pub pack_id: String,
    /// 0-based position in the pack.
    pub index: usize,
    pub mode: Mode,
    /// Drill reps (1 for other modes).
    pub reps: u32,
    pub pass_band: PassBand,
    pub pass_count: u32,
    /// What the lesson targets (`scored_by`): highlighted on the report, averaged into
    /// the attempt score.
    pub focus: Vec<Target>,
    /// What gates passing (`practice.axes`, default `scored_by`).
    pub gate: Vec<Target>,
}

/// Check a lesson's `scored_by` and `[lesson.practice]` against what the engine can run.
/// Called for every lesson when the content loads (a failure fails the build's tests).
pub fn validate(pack: &Pack, l: &Lesson) -> Result<(), String> {
    let w = |m: &str| format!("{}: {m}", l.id);
    if !l.id.starts_with(&format!("{}.", pack.id)) {
        return Err(w("lesson id must start with the pack id"));
    }
    if !pack.skill_names.is_empty() && pack.skill_names.len() != pack.skills.len() {
        return Err(w("pack skill_names must match skills one to one"));
    }
    if !pack.skills.contains(&l.skill) {
        return Err(w("skill not in the pack's skills"));
    }
    for a in &l.scored_by {
        Target::parse(a).ok_or_else(|| w(&format!("unknown axis {a}")))?;
    }
    let Some(p) = &l.practice else {
        return if l.scored_by.is_empty() {
            Ok(())
        } else {
            Err(w("scored_by set but no [lesson.practice]"))
        };
    };
    if l.scored_by.is_empty() {
        return Err(w("practice needs scored_by axes"));
    }
    PassBand::from_key(&p.pass_band).ok_or_else(|| w("pass_band must be none, mild or any"))?;
    if p.pass_count == 0 {
        return Err(w("pass_count must be at least 1"));
    }
    for a in &p.axes {
        if !l.scored_by.contains(a) {
            return Err(w(&format!("practice axis {a} not in scored_by")));
        }
    }
    match p.mode.as_str() {
        "drill" => {
            let d = p.drill.as_deref().unwrap_or("");
            DrillKind::from_key(d).ok_or_else(|| w(&format!("unknown drill {d:?}")))?;
            let reps = p.reps.ok_or_else(|| w("drill needs reps"))?;
            if !(1..=MAX_REPS).contains(&reps) {
                return Err(w("reps out of range"));
            }
            if p.pass_count > reps {
                return Err(w("pass_count exceeds reps"));
            }
        }
        "free" | "guided" => {
            if p.drill.is_some() || p.reps.is_some() {
                return Err(w("drill/reps only apply to drill mode"));
            }
        }
        m => return Err(w(&format!("unknown practice mode {m:?}"))),
    }
    Ok(())
}

/// Parse a (validated) lesson's plan.
pub fn plan(pack: &Pack, index: usize, l: &Lesson) -> LessonPlan {
    let focus: Vec<Target> = l
        .scored_by
        .iter()
        .filter_map(|a| Target::parse(a))
        .collect();
    let (mode, reps, band, count, gate) = match &l.practice {
        None => (Mode::Read, 1, PassBand::Any, 1, vec![]),
        Some(p) => {
            let mode = match p.mode.as_str() {
                "guided" => Mode::Guided,
                "drill" => p
                    .drill
                    .as_deref()
                    .and_then(DrillKind::from_key)
                    .map_or(Mode::Free, Mode::Drill),
                _ => Mode::Free,
            };
            let gate = if p.axes.is_empty() {
                focus.clone()
            } else {
                p.axes.iter().filter_map(|a| Target::parse(a)).collect()
            };
            (
                mode,
                p.reps.unwrap_or(1),
                PassBand::from_key(&p.pass_band).unwrap_or(PassBand::Clean),
                p.pass_count,
                gate,
            )
        }
    };
    LessonPlan {
        lesson_id: l.id.clone(),
        pack_id: pack.id.clone(),
        index,
        mode,
        reps,
        pass_band: band,
        pass_count: count,
        focus,
        gate,
    }
}

/// The plan of a lesson in the embedded content.
pub fn plan_of(lesson_id: &str) -> Option<LessonPlan> {
    let c = content().pack(lesson_id.split('.').next()?)?;
    let (i, l) = c
        .lesson
        .iter()
        .enumerate()
        .find(|(_, l)| l.id == lesson_id)?;
    Some(plan(&c.pack, i, l))
}

/// The guided first mix's lesson (the one lesson whose practice mode is `guided`).
pub fn guided_lesson() -> &'static Lesson {
    content()
        .packs
        .iter()
        .flat_map(|c| &c.lesson)
        .find(|l| l.practice.as_ref().is_some_and(|p| p.mode == "guided"))
        .expect("content has a guided lesson")
}

/// A skill's display name from its pack's `skill_names`, else the humanised id.
pub fn skill_label(id: &str) -> String {
    content()
        .packs
        .iter()
        .find_map(|c| {
            let i = c.pack.skills.iter().position(|s| s == id)?;
            c.pack.skill_names.get(i).cloned()
        })
        .unwrap_or_else(|| humanise(id))
}

/// `tempo_matching` → "Tempo matching".
fn humanise(id: &str) -> String {
    let s = id.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => s,
    }
}

impl LessonPlan {
    /// Library session kind the practice records as (None: reading lesson).
    pub fn session_kind(&self) -> Option<&'static str> {
        match self.mode {
            Mode::Read => None,
            Mode::Guided => Some(KIND_GUIDED),
            Mode::Free => Some(KIND_FREE),
            Mode::Drill(k) => Some(k.key()),
        }
    }

    pub fn is_scored(&self) -> bool {
        self.mode != Mode::Read
    }

    /// The numeric per-rep target a lesson drill shows in the drill runner: the gated
    /// axis's calibrated band edge when one axis gates, else the drill default.
    pub fn drill_target(&self) -> f32 {
        let axes: Vec<Axis> = self
            .gate
            .iter()
            .filter_map(|t| match t {
                Target::Axis(a) => Some(*a),
                Target::KeyClash => None,
            })
            .collect();
        match (axes.as_slice(), self.pass_band) {
            ([a], PassBand::Clean) => calibrated_band(*a).1,
            ([a], PassBand::Mild) => calibrated_band(*a).0,
            _ => DEFAULT_TARGET,
        }
    }

    /// The pass rule in words, e.g. "Pass: 3 of 4 reps with Beat drift in the clean band
    /// (80 or more)." Band names come from `scale.toml`.
    pub fn pass_rule(&self) -> String {
        let unit = match self.mode {
            Mode::Read => return "Read the lesson, then mark it done.".into(),
            Mode::Drill(_) => format!(
                "{} of {} rep{}",
                self.pass_count,
                self.reps,
                if self.reps == 1 { "" } else { "s" }
            ),
            _ => format!(
                "{} transition{}",
                self.pass_count,
                if self.pass_count == 1 { "" } else { "s" }
            ),
        };
        let c = content();
        let band = |s: Severity| {
            c.band(s)
                .map_or(s.key().to_owned(), |b| b.label.to_lowercase())
        };
        let parts: Vec<String> = self
            .gate
            .iter()
            .map(|t| match (t, self.pass_band) {
                (Target::KeyClash, _) => "no likely key clash".to_owned(),
                (Target::Axis(a), PassBand::Clean) => format!(
                    "{} {} ({:.0} or more)",
                    Target::Axis(*a).label(),
                    band(Severity::Clean),
                    calibrated_band(*a).1.ceil()
                ),
                (Target::Axis(a), PassBand::Mild) => format!(
                    "{} out of \"{}\" ({:.0} or more)",
                    Target::Axis(*a).label(),
                    band(Severity::Bad),
                    calibrated_band(*a).0.ceil()
                ),
                (Target::Axis(_), PassBand::Any) => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect();
        if self.pass_band == PassBand::Any || parts.is_empty() {
            format!("Pass: complete {unit}.")
        } else {
            format!("Pass: {unit} with {}.", parts.join(" and "))
        }
    }
}

// ------------------------------------------------------------------ evaluation

/// One rep or transition judged against the lesson.
#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    /// Index into the report's transitions (None: the rep had no transition).
    pub transition: Option<usize>,
    pub score: Option<f32>,
    pub passed: bool,
}

/// A session judged against its lesson.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub units: Vec<Unit>,
    pub score: Option<f32>,
    pub passed_units: u32,
    pub passed: bool,
}

fn mean(v: impl IntoIterator<Item = f32>) -> Option<f32> {
    let (mut s, mut n) = (0.0f32, 0u32);
    for x in v {
        s += x;
        n += 1;
    }
    (n > 0).then(|| s / n as f32)
}

/// Mean of the lesson's focus axes that applied to `t`.
pub fn unit_score(p: &LessonPlan, t: &TransitionReport) -> Option<f32> {
    mean(p.focus.iter().filter_map(|f| match f {
        Target::Axis(a) => t.axis(*a).and_then(|r| r.score),
        Target::KeyClash => None,
    }))
}

/// Does transition `t` meet the lesson's band on every gated target? Axes that did not
/// apply (beat drift on a hard cut) are skipped; a unit with nothing measured fails.
pub fn unit_passes(p: &LessonPlan, t: &TransitionReport) -> bool {
    let Some(worst) = p.pass_band.worst_allowed() else {
        return true;
    };
    let mut measured = false;
    for g in &p.gate {
        match g {
            Target::KeyClash => {
                // Only a transition whose keys were actually compared can pass this
                // gate: with a key undetected the coach raised no warning because it
                // had nothing to compare, so the unit stays unmeasured (and fails,
                // per the rule above) rather than passing by absence.
                if t.key_check {
                    measured = true;
                    if t.key_warning.is_some() {
                        return false;
                    }
                }
            }
            Target::Axis(a) => {
                if let Some(sev) = t.axis(*a).and_then(content::severity_of) {
                    measured = true;
                    if sev > worst {
                        return false;
                    }
                }
            }
        }
    }
    measured
}

fn unit(p: &LessonPlan, report: &SessionReport, ix: Option<usize>) -> Unit {
    match ix.and_then(|i| report.transitions.get(i)) {
        Some(t) => Unit {
            transition: ix,
            score: unit_score(p, t),
            passed: unit_passes(p, t),
        },
        None => Unit {
            transition: None,
            score: None,
            passed: false,
        },
    }
}

/// Judge a session's report against the lesson. Drill lessons judge each rep's
/// transition (found as the drill engine finds it); free and guided lessons judge every
/// transition in the recording.
pub fn evaluate(p: &LessonPlan, report: &SessionReport, drill: Option<&DrillPlan>) -> Attempt {
    let units: Vec<Unit> = match (p.mode, drill) {
        (Mode::Drill(_), Some(d)) => DrillResult::score(d, report)
            .reps
            .iter()
            .map(|r| unit(p, report, r.transition))
            .collect(),
        _ => (0..report.transitions.len())
            .map(|i| unit(p, report, Some(i)))
            .collect(),
    };
    let passed_units = units.iter().filter(|u| u.passed).count() as u32;
    Attempt {
        score: mean(units.iter().filter_map(|u| u.score)).map(|s| (s * 10.0).round() / 10.0),
        passed: p.is_scored() && passed_units >= p.pass_count,
        passed_units,
        units,
    }
}

/// Evaluate an analysed session tagged with a lesson and store the attempt. Returns the
/// attempt (None: no lesson tag, or the lesson no longer exists in the content).
pub fn record(
    lib: &Library,
    row: &SessionRow,
    report: &SessionReport,
) -> Result<Option<Attempt>, LibraryError> {
    let Some(p) = row.lesson_id.as_deref().and_then(plan_of) else {
        return Ok(None);
    };
    if !p.is_scored() {
        return Ok(None);
    }
    let drill = crate::practice::drill_of(row);
    let a = evaluate(&p, report, drill.as_ref());
    lib.record_lesson_result(&NewLessonResult {
        lesson_id: &p.lesson_id,
        session_id: Some(row.id),
        at: row.started_at,
        score: a.score,
        passed: a.passed,
        units: a.units.len() as u32,
        passed_units: a.passed_units,
        scoring_version: Some(report.scoring_version),
    })?;
    Ok(Some(a))
}

/// Phase 1 guided first mixes predate lesson tags: tag every untagged guided session
/// with the guided lesson and grade the analysed ones, so a learner who already did the
/// first mix starts the course with lesson 1 behind them. Returns how many were tagged.
pub fn backfill_guided(lib: &Library) -> Result<usize, LibraryError> {
    let lesson = &guided_lesson().id;
    let mut n = 0;
    for row in lib.list_sessions()? {
        if row.kind != KIND_GUIDED || row.lesson_id.is_some() {
            continue;
        }
        // Grade before tagging: if the report can't be loaded the session stays
        // untagged and a later startup retries, instead of being tagged but never
        // graded.
        if row.status == SessionStatus::Analysed {
            let report = crate::load_report(lib, &row);
            if let Err(e) = report {
                tracing::warn!(
                    "could not load the report of guided session {}: {e}",
                    row.id
                );
                continue;
            }
            let row = SessionRow {
                lesson_id: Some(lesson.clone()),
                ..row
            };
            record(lib, &row, &report.unwrap())?;
        }
        lib.set_session_lesson(row.id, Some(lesson))?;
        n += 1;
    }
    Ok(n)
}

// ------------------------------------------------------------------ lesson report

/// What a lesson session's report card leads with.
#[derive(Debug, Clone, PartialEq)]
pub struct Focus {
    pub plan: LessonPlan,
    pub title: String,
    pub objective: String,
    pub pass_rule: String,
    pub attempt: Attempt,
    /// What a unit is in this session: "reps" (a drill with its plan) or "transitions".
    pub unit: &'static str,
    /// The lesson-relevant coach tips: focus axes only, worst first, at most
    /// [`FOCUS_TIPS`], no repeats.
    pub tips: Vec<RenderedTip>,
}

impl Focus {
    /// Is `axis` one the lesson targets (highlight it on the card)?
    pub fn targets(&self, axis: Axis) -> bool {
        self.plan.focus.contains(&Target::Axis(axis))
    }
}

/// Lesson-relevant tips from a report: for each transition the attempt judged, the
/// content tip of each focus axis that needs work (mild or bad), worst first; when
/// nothing needs work, the clean-band tip of the first focus axis (what to keep doing).
pub fn focus_tips(p: &LessonPlan, report: &SessionReport, attempt: &Attempt) -> Vec<RenderedTip> {
    let judged: Vec<&TransitionReport> = attempt
        .units
        .iter()
        .filter_map(|u| u.transition.and_then(|i| report.transitions.get(i)))
        .collect();
    let mut tips: Vec<(Severity, usize, RenderedTip)> = vec![];
    let mut clean: Option<RenderedTip> = None;
    for t in &judged {
        for f in &p.focus {
            let Target::Axis(a) = f else { continue };
            let Some(r) = t.axis(*a) else { continue };
            let Some(tip) = card_tip(r, t, seed_of(t) + a.index()) else {
                continue;
            };
            if tip.severity == Severity::Clean {
                clean.get_or_insert(tip);
            } else {
                tips.push((tip.severity, t.index, tip));
            }
        }
    }
    tips.sort_by_key(|(s, i, _)| (std::cmp::Reverse(*s), *i));
    let mut out: Vec<RenderedTip> = vec![];
    for (_, _, t) in tips {
        if !out.iter().any(|o| o.id == t.id) {
            out.push(t);
        }
        if out.len() == FOCUS_TIPS {
            break;
        }
    }
    if out.is_empty() {
        out.extend(clean);
    }
    out
}

/// Order a transition's coach tips so the lesson's axes come first (stable otherwise).
pub fn order_tips(p: &LessonPlan, mut tips: Vec<RenderedTip>) -> Vec<RenderedTip> {
    tips.sort_by_key(|t| !p.focus.iter().any(|f| f.key() == t.axis));
    tips
}

/// The lesson focus of a session (None: not a lesson session, or unknown lesson).
pub fn focus(row: &SessionRow, report: &SessionReport) -> Option<Focus> {
    let p = plan_of(row.lesson_id.as_deref()?)?;
    let l = content().lesson(&p.lesson_id)?;
    let drill = crate::practice::drill_of(row);
    let attempt = evaluate(&p, report, drill.as_ref());
    let unit = if matches!(p.mode, Mode::Drill(_)) && drill.is_some() {
        "reps"
    } else {
        "transitions"
    };
    Some(Focus {
        unit,
        tips: focus_tips(&p, report, &attempt),
        title: l.title.clone(),
        objective: l.objective.clone(),
        pass_rule: p.pass_rule(),
        attempt,
        plan: p,
    })
}

impl Focus {
    /// Markdown section for the report export.
    pub fn to_markdown(&self) -> String {
        let mut md = format!(
            "## Lesson: {}\n\n{}\n\n{}\n\n**Result:** {} ({}/{} {} passed{})\n\n",
            self.title,
            self.objective,
            self.pass_rule,
            if self.attempt.passed {
                "passed"
            } else {
                "not passed yet"
            },
            self.attempt.passed_units,
            self.attempt.units.len(),
            self.unit,
            self.attempt
                .score
                .map_or(String::new(), |s| format!(", lesson score {s:.0}"))
        );
        let names: Vec<String> = self.plan.focus.iter().map(|t| t.label()).collect();
        md.push_str(&format!("Targets: {}\n\n", names.join(", ")));
        for t in &self.tips {
            md.push_str(&format!(
                "- **{}** {} {}\n",
                t.title, t.what_happened, t.fix
            ));
        }
        if !self.tips.is_empty() {
            md.push('\n');
        }
        md
    }
}

// ------------------------------------------------------------------ course progress

/// One lesson's history.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LessonStatus {
    pub attempts: u32,
    pub best: Option<f32>,
    pub last: Option<f32>,
    pub passed: bool,
    /// When it was first passed (unix seconds).
    pub completed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackProgress {
    pub pack_id: String,
    pub done: usize,
    pub total: usize,
    /// First lesson not passed yet (None: pack complete).
    pub next: Option<String>,
}

/// Mastery level of a skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Mastery {
    #[default]
    None,
    Bronze,
    Silver,
    Gold,
}

impl Mastery {
    pub fn label(self) -> &'static str {
        match self {
            Mastery::None => "Not started",
            Mastery::Bronze => "Bronze",
            Mastery::Silver => "Silver",
            Mastery::Gold => "Gold",
        }
    }

    /// 0..=3.
    pub fn rank(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkillMastery {
    pub skill: String,
    pub pack_id: String,
    pub level: Mastery,
    /// Scored attempts on the skill's lessons, all time.
    pub scored_attempts: u32,
    /// Mean of the last [`MASTERY_WINDOW`] scored attempts.
    pub recent: Option<f32>,
    pub lessons_done: usize,
    pub lessons_total: usize,
    /// Some lesson of the skill is scored on a measured axis. Unmeasurable skills
    /// (reading-only, key checks only) top out at bronze: the coach can't tell more.
    pub measurable: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Course {
    pub lessons: BTreeMap<String, LessonStatus>,
    /// Pack order.
    pub packs: Vec<PackProgress>,
    /// Pack order, then the pack's skill order.
    pub skills: Vec<SkillMastery>,
}

impl Course {
    pub fn status(&self, lesson_id: &str) -> LessonStatus {
        self.lessons.get(lesson_id).cloned().unwrap_or_default()
    }

    pub fn pack(&self, id: &str) -> Option<&PackProgress> {
        self.packs.iter().find(|p| p.pack_id == id)
    }

    /// The first unfinished lesson in course order (None: everything passed).
    pub fn next_lesson(&self) -> Option<&str> {
        self.packs.iter().find_map(|p| p.next.as_deref())
    }

    pub fn done(&self) -> usize {
        self.packs.iter().map(|p| p.done).sum()
    }

    pub fn total(&self) -> usize {
        self.packs.iter().map(|p| p.total).sum()
    }
}

/// Mastery from a skill's scored attempt history (oldest first) and lesson completion.
///
/// * **Bronze**: at least one of the skill's lessons passed.
/// * **Silver**: bronze, ≥ [`SILVER_MIN_ATTEMPTS`] scored attempts, the last
///   [`MASTERY_WINDOW`] averaging ≥ [`SILVER_MEAN`], and at least half the skill's
///   lessons passed.
/// * **Gold**: ≥ [`GOLD_MIN_ATTEMPTS`] scored attempts, the window averaging
///   ≥ [`GOLD_MEAN`] with none below [`GOLD_FLOOR`], and every lesson of the skill passed.
///
/// Unmeasurable skills stop at bronze.
pub fn mastery_of(
    scores: &[f32],
    lessons_done: usize,
    lessons_total: usize,
    measurable: bool,
) -> Mastery {
    if lessons_done == 0 {
        return Mastery::None;
    }
    if !measurable {
        return Mastery::Bronze;
    }
    let window = &scores[scores.len().saturating_sub(MASTERY_WINDOW)..];
    let recent = mean(window.iter().copied()).unwrap_or(0.0);
    let floor = window.iter().copied().fold(f32::INFINITY, f32::min);
    if scores.len() >= GOLD_MIN_ATTEMPTS
        && recent >= GOLD_MEAN
        && floor >= GOLD_FLOOR
        && lessons_done >= lessons_total
    {
        Mastery::Gold
    } else if scores.len() >= SILVER_MIN_ATTEMPTS
        && recent >= SILVER_MEAN
        && lessons_done * 2 >= lessons_total
    {
        Mastery::Silver
    } else {
        Mastery::Bronze
    }
}

/// Course progress over `packs` from stored attempts (any order).
pub fn course_from(packs: &[Curriculum], results: &[LessonResultRow]) -> Course {
    let mut sorted: Vec<&LessonResultRow> = results.iter().collect();
    sorted.sort_by_key(|r| (r.at, r.id));
    let mut lessons: BTreeMap<String, LessonStatus> = BTreeMap::new();
    for r in &sorted {
        let s = lessons.entry(r.lesson_id.clone()).or_default();
        s.attempts += 1;
        if let Some(sc) = r.score {
            s.best = Some(s.best.map_or(sc, |b| b.max(sc)));
            s.last = Some(sc);
        }
        if r.passed && !s.passed {
            s.passed = true;
            s.completed_at = Some(r.at);
        }
    }
    let mut out_packs = vec![];
    let mut skills = vec![];
    for c in packs {
        let passed = |l: &Lesson| lessons.get(&l.id).is_some_and(|s| s.passed);
        out_packs.push(PackProgress {
            pack_id: c.pack.id.clone(),
            done: c.lesson.iter().filter(|l| passed(l)).count(),
            total: c.lesson.len(),
            next: c.lesson.iter().find(|l| !passed(l)).map(|l| l.id.clone()),
        });
        for skill in &c.pack.skills {
            let ls: Vec<&Lesson> = c.lesson.iter().filter(|l| &l.skill == skill).collect();
            let ids: Vec<&str> = ls.iter().map(|l| l.id.as_str()).collect();
            let scores: Vec<f32> = sorted
                .iter()
                .filter(|r| ids.contains(&r.lesson_id.as_str()))
                .filter_map(|r| r.score)
                .collect();
            let measurable = ls.iter().any(|l| {
                l.practice.is_some()
                    && l.scored_by
                        .iter()
                        .any(|a| matches!(Target::parse(a), Some(Target::Axis(_))))
            });
            let done = ls.iter().filter(|l| passed(l)).count();
            let window = &scores[scores.len().saturating_sub(MASTERY_WINDOW)..];
            skills.push(SkillMastery {
                skill: skill.clone(),
                pack_id: c.pack.id.clone(),
                level: mastery_of(&scores, done, ls.len(), measurable),
                scored_attempts: scores.len() as u32,
                recent: mean(window.iter().copied()),
                lessons_done: done,
                lessons_total: ls.len(),
                measurable,
            });
        }
    }
    Course {
        lessons,
        packs: out_packs,
        skills,
    }
}

/// Course progress over the embedded content.
pub fn course(results: &[LessonResultRow]) -> Course {
    course_from(&content().packs, results)
}

#[cfg(test)]
mod tests;
