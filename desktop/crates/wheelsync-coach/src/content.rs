//! The Mix Coach content library (`/content/coach`, plain TOML) wired in as data: the tip
//! library, severity and set-score bands, axis explainers, curriculum lessons and
//! onboarding copy. Everything is embedded at build time (`include_str!`), parsed once and
//! validated by tests, so no teaching copy is hard-coded here.
//!
//! **Severity calibration.** `scale.toml` ships one suggested band set for every axis
//! (`none` 85–100, `mild` 60–84, `bad` 0–59) and says the engineer owns final
//! calibration against the metric hints. Phase 0's scorers are not linear in the same
//! way per axis, so [`calibrated_band`] maps each axis's score onto the content's bands at
//! the *measurement* the content was written for (the table below), then two rules keep
//! the copy honest: an axis Phase 0 flagged as a fault is never shown a `none` tip, and
//! the faults the content calls `bad` by definition (full-scale clipping, an incoming
//! downbeat off the bar grid) escalate to `bad`.
//!
//! | axis | `none` from | `mild` from | anchored at (Phase 0 scorer) |
//! |---|---:|---:|---|
//! | dead air | 85 | 40 | any dropout ≤ 60; one ~2 s dropout = 40 |
//! | gain match | 93.75 | 75 | 1.5 LU step = 93.75; 3 LU fault line = 75 |
//! | clipping | 97 | 70 | limiter ≤ 0.2 % = 97; 2 % fault line = 70 |
//! | beat drift | 80 | 60 | 20 ms fault line = 80; 30 ms (content's `bad`) = 60 |
//! | phrase alignment | 95 | 60 | any deduction < 95; two faults < 60 |

use crate::report::{Axis, AxisReport, TransitionReport, clock};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

macro_rules! content_file {
    ($p:literal) => {
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../content/coach/", $p))
    };
}

const TIP_FILES: [&str; 6] = [
    content_file!("tips/dead_air.toml"),
    content_file!("tips/gain_match.toml"),
    content_file!("tips/clipping.toml"),
    content_file!("tips/beat_drift.toml"),
    content_file!("tips/phrase_alignment.toml"),
    content_file!("tips/key_clash.toml"),
];
const SCALE: &str = content_file!("scale.toml");
const AXES: &str = content_file!("axes.toml");
const ONBOARDING: &str = content_file!("onboarding.toml");
const CURRICULUM: [&str; 8] = [
    content_file!("curriculum/01_beatmatching.toml"),
    content_file!("curriculum/02_phrasing.toml"),
    content_file!("curriculum/03_eq_mixing.toml"),
    content_file!("curriculum/04_harmonic_mixing.toml"),
    content_file!("curriculum/05_fx_integration.toml"),
    content_file!("curriculum/06_scratching_basics.toml"),
    content_file!("curriculum/07_genre_playbooks.toml"),
    content_file!("curriculum/08_first_gig_prep.toml"),
];

/// The content schema this loader understands.
pub const CONTENT_SCHEMA: u32 = 1;

// ------------------------------------------------------------------ data model

/// A tip severity band (`scale.toml` ids).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// `none`: nothing worth fixing.
    Clean,
    Mild,
    Bad,
}

impl Severity {
    pub const ALL: [Severity; 3] = [Severity::Clean, Severity::Mild, Severity::Bad];

    pub fn key(self) -> &'static str {
        match self {
            Severity::Clean => "none",
            Severity::Mild => "mild",
            Severity::Bad => "bad",
        }
    }

    pub fn from_key(k: &str) -> Option<Severity> {
        Severity::ALL.into_iter().find(|s| s.key() == k)
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Tip {
    pub id: String,
    pub severity: String,
    pub context: String,
    pub title: String,
    pub what_happened: String,
    pub fix: String,
    #[serde(default)]
    pub drill: Option<String>,
    #[serde(default)]
    pub vars: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct TipFile {
    schema_version: u32,
    axis: String,
    tip: Vec<Tip>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SeverityBand {
    pub id: String,
    pub label: String,
    pub min_score: u8,
    pub max_score: u8,
    pub summary: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SetBand {
    pub id: String,
    pub min_score: u8,
    pub max_score: u8,
    pub headline: String,
    pub body: String,
}

#[derive(Debug, Deserialize)]
struct Scale {
    schema_version: u32,
    scoring_version: u32,
    severity: Vec<SeverityBand>,
    set_band: Vec<SetBand>,
    metric_hints: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct AxisInfo {
    pub id: String,
    pub name: String,
    pub scored: bool,
    pub measures: String,
    pub explainer: String,
    pub limits: String,
}

#[derive(Debug, Deserialize)]
struct AxesFile {
    schema_version: u32,
    axis: Vec<AxisInfo>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Pack {
    pub id: String,
    pub order: u32,
    pub name: String,
    pub blurb: String,
    pub skills: Vec<String>,
    pub scored_by: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Lesson {
    pub id: String,
    pub title: String,
    pub objective: String,
    pub skill: String,
    pub intro: String,
    pub body: String,
    #[serde(default)]
    pub scored_by: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Curriculum {
    pub pack: Pack,
    pub lesson: Vec<Lesson>,
}

#[derive(Debug, Deserialize)]
struct CurriculumFile {
    schema_version: u32,
    pack: Pack,
    lesson: Vec<Lesson>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Lines {
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Onboarding {
    pub first_mix: Lines,
    pub first_mix_short: Lines,
    pub record_prompt: Lines,
}

#[derive(Debug, Deserialize)]
struct OnboardingFile {
    schema_version: u32,
    #[serde(flatten)]
    o: Onboarding,
}

/// The whole library, parsed.
#[derive(Debug)]
pub struct Content {
    /// Tips per axis id (`dead_air`, …, `key_clash`), file order.
    pub tips: BTreeMap<String, Vec<Tip>>,
    pub severity: Vec<SeverityBand>,
    pub set_bands: Vec<SetBand>,
    pub scoring_version: u32,
    /// `metric_hints.gain_match.practice_target_lufs`.
    pub practice_target_lufs: (f32, f32),
    pub axes: Vec<AxisInfo>,
    pub packs: Vec<Curriculum>,
    pub onboarding: Onboarding,
}

#[derive(Debug, thiserror::Error)]
pub enum ContentError {
    #[error("content TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("content: {0}")]
    Invalid(String),
}

fn check_schema(v: u32, what: &str) -> Result<(), ContentError> {
    if v == CONTENT_SCHEMA {
        Ok(())
    } else {
        Err(ContentError::Invalid(format!(
            "{what}: schema_version {v}, expected {CONTENT_SCHEMA}"
        )))
    }
}

impl Content {
    /// Parse the embedded library.
    pub fn embedded() -> Result<Content, ContentError> {
        let mut tips = BTreeMap::new();
        for src in TIP_FILES {
            let f: TipFile = toml::from_str(src)?;
            check_schema(f.schema_version, &f.axis)?;
            for t in &f.tip {
                if Severity::from_key(&t.severity).is_none() {
                    return Err(ContentError::Invalid(format!("{}: bad severity", t.id)));
                }
            }
            tips.insert(f.axis, f.tip);
        }
        let scale: Scale = toml::from_str(SCALE)?;
        check_schema(scale.schema_version, "scale")?;
        let target = scale
            .metric_hints
            .get("gain_match")
            .and_then(|g| g.get("practice_target_lufs"))
            .and_then(|v| v.as_array())
            .and_then(|a| Some((a.first()?.as_float()?, a.get(1)?.as_float()?)))
            .ok_or_else(|| ContentError::Invalid("practice_target_lufs missing".into()))?;
        let axes: AxesFile = toml::from_str(AXES)?;
        check_schema(axes.schema_version, "axes")?;
        let mut packs = Vec::new();
        for src in CURRICULUM {
            let f: CurriculumFile = toml::from_str(src)?;
            check_schema(f.schema_version, &f.pack.id)?;
            packs.push(Curriculum {
                pack: f.pack,
                lesson: f.lesson,
            });
        }
        packs.sort_by_key(|c| c.pack.order);
        let ob: OnboardingFile = toml::from_str(ONBOARDING)?;
        check_schema(ob.schema_version, "onboarding")?;
        Ok(Content {
            tips,
            severity: scale.severity,
            set_bands: scale.set_band,
            scoring_version: scale.scoring_version,
            practice_target_lufs: (target.0 as f32, target.1 as f32),
            axes: axes.axis,
            packs,
            onboarding: ob.o,
        })
    }

    /// The severity band's display copy (`label`, `summary`).
    pub fn band(&self, s: Severity) -> Option<&SeverityBand> {
        self.severity.iter().find(|b| b.id == s.key())
    }

    /// The overall set-score band for `score` (0..=100).
    pub fn set_band(&self, score: f32) -> Option<&SetBand> {
        let s = score.clamp(0.0, 100.0).floor() as u8;
        self.set_bands
            .iter()
            .find(|b| (b.min_score..=b.max_score).contains(&s))
    }

    pub fn axis_info(&self, axis: &str) -> Option<&AxisInfo> {
        self.axes.iter().find(|a| a.id == axis)
    }

    pub fn pack(&self, id: &str) -> Option<&Curriculum> {
        self.packs.iter().find(|c| c.pack.id == id)
    }

    /// A lesson by full id (`<pack>.<slug>`).
    pub fn lesson(&self, id: &str) -> Option<&Lesson> {
        let pack = id.split('.').next()?;
        self.pack(pack)?.lesson.iter().find(|l| l.id == id)
    }

    /// The best tip for `axis` at `severity` in `context`, whose vars are all in `vars`:
    /// a context match first, then `general`, then any tip of the band. `seed` rotates
    /// between equally good tips so the learner doesn't read the same sentence every time.
    pub fn pick(
        &self,
        axis: &str,
        severity: Severity,
        context: &str,
        vars: &BTreeMap<&str, String>,
        seed: usize,
    ) -> Option<RenderedTip> {
        let eligible: Vec<&Tip> = self
            .tips
            .get(axis)?
            .iter()
            .filter(|t| t.severity == severity.key())
            .filter(|t| t.vars.iter().all(|v| vars.contains_key(v.as_str())))
            .collect();
        for pass in [Some(context), Some("general"), None] {
            let group: Vec<&&Tip> = eligible
                .iter()
                .filter(|t| pass.is_none_or(|c| t.context == c))
                .collect();
            if !group.is_empty() {
                let t = group[seed % group.len()];
                return Some(RenderedTip::render(axis, severity, t, vars));
            }
        }
        None
    }
}

/// The parsed embedded library (parsed once; the content is validated by tests, so a
/// parse failure here is a build defect).
pub fn content() -> &'static Content {
    static C: OnceLock<Content> = OnceLock::new();
    C.get_or_init(|| Content::embedded().expect("embedded coach content is valid"))
}

/// A tip with its template vars filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedTip {
    pub id: String,
    pub axis: String,
    pub severity: Severity,
    pub context: String,
    pub title: String,
    pub what_happened: String,
    pub fix: String,
    pub drill: Option<String>,
}

fn fill(s: &str, vars: &BTreeMap<&str, String>) -> String {
    let mut out = s.to_owned();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

impl RenderedTip {
    fn render(axis: &str, severity: Severity, t: &Tip, vars: &BTreeMap<&str, String>) -> Self {
        RenderedTip {
            id: t.id.clone(),
            axis: axis.to_owned(),
            severity,
            context: t.context.clone(),
            title: fill(&t.title, vars),
            what_happened: fill(&t.what_happened, vars),
            fix: fill(&t.fix, vars),
            drill: t.drill.as_deref().map(|d| fill(d, vars)),
        }
    }
}

// ------------------------------------------------------------------ calibration

/// `(mild_from, none_from)`: score ≥ `none_from` is `none`, ≥ `mild_from` is `mild`, else
/// `bad`. See the module table for what each anchor measures.
pub fn calibrated_band(axis: Axis) -> (f32, f32) {
    match axis {
        Axis::DeadAir => (40.0, 85.0),
        Axis::GainMatch => (75.0, 93.75),
        Axis::Clipping => (70.0, 97.0),
        Axis::BeatDrift => (60.0, 80.0),
        Axis::PhraseAlignment => (60.0, 95.0),
    }
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

/// The severity of a scored axis (`None` when the axis didn't apply).
pub fn severity_of(a: &AxisReport) -> Option<Severity> {
    let score = a.score?;
    let (mild, none) = calibrated_band(a.axis);
    let mut s = if score >= none {
        Severity::Clean
    } else if score >= mild {
        Severity::Mild
    } else {
        Severity::Bad
    };
    if a.fault {
        s = s.max(Severity::Mild);
    }
    let m = &a.metrics;
    let escalate = match a.axis {
        // Content: "consecutive full-scale samples" is `bad` by definition.
        Axis::Clipping => num(m, "hard_clips").is_some_and(|n| n > 0.0),
        // Content: "incoming not on the bar grid (lands on beat 2, 3 or 4)" is `bad`.
        Axis::PhraseAlignment => {
            num(m, "bar_offset_beats").is_some_and(|b| b > 0.5)
                || num(m, "incoming_off_bar_beats").is_some_and(|b| b > 0.5)
        }
        _ => false,
    };
    if escalate {
        s = Severity::Bad;
    }
    Some(s)
}

/// The tip context (`content/coach/README.md`, "Contexts") that best describes what was
/// measured on this axis.
pub fn context_of(a: &AxisReport, t: &TransitionReport, sev: Severity) -> &'static str {
    let m = &a.metrics;
    match a.axis {
        Axis::DeadAir => {
            let n = m["dropouts"].as_array().map_or(0, Vec::len);
            if n > 1 {
                "multiple"
            } else if n == 1 && !t.blend {
                "incoming_late"
            } else if n == 1 {
                "during_blend"
            } else if !t.blend || t.end_s - t.start_s < 8.0 {
                "short_overlap"
            } else {
                "general"
            }
        }
        Axis::GainMatch => {
            let step = num(m, "step_lu").unwrap_or(0.0);
            let bump = num(m, "blend_bump_lu").unwrap_or(0.0);
            let trim = num(m, "incoming_trim_db").unwrap_or(0.0);
            let fader = num(m, "incoming_gain_db").unwrap_or(0.0);
            let (lo, hi) = content().practice_target_lufs;
            let level = num(m, "blend_lufs").or_else(|| num(m, "incoming_lufs"));
            if sev == Severity::Clean {
                if level.is_some_and(|l| l < lo as f64 || l > hi as f64) {
                    "set_level"
                } else {
                    "general"
                }
            } else if step.abs() <= 1.5 && bump > 3.0 {
                "blend_bump"
            } else if step < 0.0 && fader < -1.0 {
                "fader_position"
            } else if trim.abs() < 0.05 && step.abs() > 3.0 && sev == Severity::Bad {
                "loudness_mismatch_tracks"
            } else if step > 0.0 {
                "incoming_louder"
            } else if step < 0.0 {
                "incoming_quieter"
            } else if level.is_some_and(|l| l < lo as f64 || l > hi as f64) {
                "set_level"
            } else {
                "general"
            }
        }
        Axis::Clipping => {
            let clips = num(m, "hard_clips").unwrap_or(0.0);
            let tp = num(m, "true_peak_dbtp").unwrap_or(-99.0);
            let lim = num(m, "limiter_fraction").unwrap_or(0.0);
            if clips > 0.0 {
                "full_scale"
            } else if tp > 0.0 && lim <= 0.0 {
                "true_peak"
            } else if lim > 0.0 && t.blend {
                "during_blend"
            } else if lim > 0.0 {
                "limiter"
            } else if tp > -1.0 {
                "near_limit"
            } else {
                "general"
            }
        }
        Axis::BeatDrift => {
            let hedged = m["notes"].as_array().is_some_and(|n| !n.is_empty());
            let acc = num(m, "accumulated_ms").unwrap_or(0.0).abs();
            let start = num(m, "start_offset_ms").unwrap_or(0.0).abs();
            let end = num(m, "end_offset_ms").unwrap_or(0.0).abs();
            if sev == Severity::Clean {
                if num(m, "jog_nudges").unwrap_or(0.0) > 0.0 {
                    "corrected"
                } else {
                    "general"
                }
            } else if m["matched"].as_bool() == Some(false) || acc >= 15.0 {
                "steady_growth"
            } else if hedged && sev == Severity::Mild {
                "low_confidence"
            } else if start >= 15.0 {
                "start"
            } else if end >= 15.0 {
                "end"
            } else {
                "general"
            }
        }
        Axis::PhraseAlignment => {
            let bar = num(m, "bar_offset_beats")
                .or_else(|| num(m, "incoming_off_bar_beats"))
                .unwrap_or(0.0);
            let phrase = num(m, "phrase_offset_bars").unwrap_or(0.0);
            let exit = num(m, "outgoing_off_phrase_beats_at_exit").unwrap_or(0.0);
            let overlap = num(m, "overlap_bars").unwrap_or(0.0);
            let overlap_off = {
                let r = overlap.rem_euclid(8.0);
                r.min(8.0 - r)
            };
            if bar > 0.5 || phrase > 0.5 {
                "incoming_start"
            } else if exit > 4.0 {
                "outgoing_cut"
            } else if overlap >= 4.0 && (overlap_off > 1.0 || sev == Severity::Clean) {
                "overlap_length"
            } else {
                "general"
            }
        }
    }
}

/// The template vars this axis's measurements can fill (`content/coach/README.md`,
/// "Template vars"). Only measured values: a var that wasn't measured is left out, so
/// tips needing it are skipped.
pub fn vars_of<'a>(a: &AxisReport, t: &TransitionReport, ctx: &str) -> BTreeMap<&'a str, String> {
    let m = &a.metrics;
    let mut v = BTreeMap::new();
    let at = a.findings.first().map_or(t.start_s, |f| f.at_s);
    v.insert("at", clock(at));
    match a.axis {
        Axis::DeadAir => {
            if let Some(d) = m["dropouts"].as_array().filter(|d| !d.is_empty()) {
                let longest = d
                    .iter()
                    .filter_map(|x| num(x, "len_s"))
                    .fold(0.0f64, f64::max);
                v.insert("gap_s", format!("{longest:.1}"));
                v.insert("count", d.len().to_string());
            }
        }
        Axis::GainMatch => {
            let step = if ctx == "blend_bump" {
                num(m, "blend_bump_lu")
            } else {
                num(m, "step_lu")
            };
            if let Some(s) = step {
                v.insert("lu_step", format!("{:.1}", s.abs()));
            }
            if let Some(l) = num(m, "blend_lufs").or_else(|| num(m, "incoming_lufs")) {
                v.insert("mix_lufs", format!("{l:.1}"));
            }
        }
        Axis::Clipping => {
            if let Some(s) = num(m, "limiter_s") {
                v.insert("limiter_s", format!("{s:.1}"));
            }
            if let Some(p) = num(m, "true_peak_dbtp") {
                v.insert("peak_dbtp", format!("{p:.1}"));
            }
        }
        Axis::BeatDrift => {
            if let Some(ms) = num(m, "max_ms") {
                v.insert("drift_ms", format!("{ms:.0}"));
            }
            if let Some(w) = num(m, "worst_at_s") {
                v.insert("at", clock(w));
            }
            // Drift is measured as the incoming deck against the outgoing one, and the
            // correction (pitch/jog) belongs on the incoming deck.
            v.insert("deck", "incoming track".into());
        }
        Axis::PhraseAlignment => {
            if let Some(b) =
                num(m, "bar_offset_beats").or_else(|| num(m, "incoming_off_bar_beats"))
            {
                v.insert("offset_beats", format!("{:.0}", b.round().max(1.0)));
            }
            if let Some(o) = num(m, "overlap_bars") {
                v.insert("overlap_bars", format!("{o:.0}"));
            }
            if let Some(c) = num(m, "outgoing_bar_at_exit") {
                v.insert("cut_bar", format!("{c:.0}"));
            }
        }
    }
    v
}

/// The content-library tip for one axis of a transition (`None` when the axis didn't
/// apply). `seed` rotates between equally specific tips.
pub fn card_tip(a: &AxisReport, t: &TransitionReport, seed: usize) -> Option<RenderedTip> {
    let sev = severity_of(a)?;
    let ctx = context_of(a, t, sev);
    let vars = vars_of(a, t, ctx);
    content().pick(a.axis.key(), sev, ctx, &vars, seed)
}

/// A stable per-transition seed (so a report reads the same every time it is opened).
pub fn seed_of(t: &TransitionReport) -> usize {
    t.index + (t.start_s.max(0.0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Finding, MixedBy, TrackLabel};
    use crate::score::{DRIFT_FAULT_MS, GAIN_STEP_FAULT_LU, LIMITER_FAULT_FRACTION};
    use serde_json::json;
    use wheelsync_core::DeckId;

    fn contexts(axis: &str) -> Vec<String> {
        let mut c: Vec<String> = content().tips[axis]
            .iter()
            .map(|t| t.context.clone())
            .collect();
        c.sort();
        c.dedup();
        c.push("general".into());
        c.push("no_such_context".into());
        c
    }

    fn full_vars() -> BTreeMap<&'static str, String> {
        [
            "at",
            "gap_s",
            "count",
            "lu_step",
            "mix_lufs",
            "limiter_s",
            "peak_dbtp",
            "drift_ms",
            "deck",
            "offset_beats",
            "overlap_bars",
            "cut_bar",
            "key_out",
            "key_in",
        ]
        .into_iter()
        .map(|k| (k, "7".to_owned()))
        .collect()
    }

    #[test]
    fn embedded_content_parses_and_matches_the_engine() {
        let c = Content::embedded().unwrap();
        assert_eq!(c.scoring_version, crate::SCORING_VERSION);
        for a in Axis::ALL {
            assert!(c.tips.contains_key(a.key()), "{}", a.key());
            let info = c.axis_info(a.key()).unwrap();
            assert!(info.scored && !info.limits.is_empty());
        }
        assert!(!c.axis_info("key_clash").unwrap().scored);
        assert_eq!(c.packs.len(), 8);
        assert_eq!(c.packs[0].pack.id, "beatmatching");
        assert!(c.lesson("beatmatching.tempo_ladder").is_some());
        assert!(c.lesson("phrasing.start_on_the_phrase").is_some());
        assert!(c.onboarding.first_mix.lines.len() >= 3);
        assert_eq!(c.practice_target_lufs, (-14.0, -10.0));
        // Tip ids are `<axis>.<severity>.<slug>` and unique.
        let mut ids = std::collections::HashSet::new();
        for (axis, tips) in &c.tips {
            for t in tips {
                assert!(t.id.starts_with(&format!("{axis}.{}.", t.severity)), "{}", t.id);
                assert!(ids.insert(t.id.clone()), "duplicate {}", t.id);
            }
        }
    }

    #[test]
    fn every_axis_and_severity_resolves_to_a_tip_in_every_context() {
        let c = content();
        let vars = full_vars();
        for a in Axis::ALL {
            for s in Severity::ALL {
                for ctx in contexts(a.key()) {
                    for seed in 0..4 {
                        let t = c
                            .pick(a.key(), s, &ctx, &vars, seed)
                            .unwrap_or_else(|| panic!("{} {} {ctx}", a.key(), s.key()));
                        assert_eq!(t.severity, s);
                        for text in [&t.title, &t.what_happened, &t.fix] {
                            assert!(!text.contains('{'), "unfilled var in {}: {text}", t.id);
                        }
                    }
                }
            }
        }
        // Context wins over general; general over the rest of the band.
        let t = c
            .pick("dead_air", Severity::Bad, "multiple", &vars, 0)
            .unwrap();
        assert_eq!(t.id, "dead_air.bad.multiple_gaps");
        assert!(t.what_happened.contains("had 7 separate"), "{}", t.what_happened);
        let g = c
            .pick("dead_air", Severity::Bad, "no_such_context", &vars, 0)
            .unwrap();
        assert_eq!(g.context, "general");
        // Tips whose vars weren't measured are skipped.
        let only_count: BTreeMap<&str, String> = [("count", "2".to_owned())].into();
        let t = c
            .pick("dead_air", Severity::Bad, "general", &only_count, 0)
            .unwrap();
        assert_eq!(t.id, "dead_air.bad.multiple_gaps");
        // Rotation covers more than one tip where the band has several.
        let picks: std::collections::HashSet<String> = (0..6)
            .map(|s| c.pick("key_clash", Severity::Bad, "distant", &vars, s).unwrap().id)
            .collect();
        assert!(picks.len() > 1);
    }

    #[test]
    fn set_bands_tile_the_score_range() {
        let c = content();
        for s in 0..=100 {
            assert!(c.set_band(s as f32).is_some(), "{s}");
        }
        assert_eq!(c.set_band(39.9).unwrap().id, "rough");
        assert_eq!(c.set_band(40.0).unwrap().id, "developing");
        assert_eq!(c.set_band(100.0).unwrap().id, "polished");
        assert_eq!(c.band(Severity::Bad).unwrap().label, "Fix this first");
    }

    fn axis(a: Axis, score: f32, fault: bool, metrics: Value) -> AxisReport {
        AxisReport {
            axis: a,
            score: Some(score),
            fault,
            headline: String::new(),
            findings: vec![],
            tips: vec![],
            metrics,
        }
    }

    // Phase 0 scorer formulas (score.rs), evaluated at the thresholds the content's bands
    // were written for.
    fn gain_score(step: f64) -> f32 {
        (100.0 - 12.5 * (step.abs() - 1.0).max(0.0)) as f32
    }
    fn drift_score(p90: f64) -> f32 {
        (100.0 * (60.0 - p90) / 50.0).clamp(0.0, 100.0) as f32
    }

    #[test]
    fn severity_is_calibrated_to_phase0_thresholds() {
        let sev = |a: Axis, s: f32, fault: bool| severity_of(&axis(a, s, fault, json!({})));
        // Gain: 1.5 LU clean, the 3 LU fault line mild, over it bad.
        assert_eq!(sev(Axis::GainMatch, gain_score(1.5), false), Some(Severity::Clean));
        assert_eq!(
            sev(Axis::GainMatch, gain_score(GAIN_STEP_FAULT_LU as f64), false),
            Some(Severity::Mild)
        );
        assert_eq!(
            sev(Axis::GainMatch, gain_score(GAIN_STEP_FAULT_LU as f64 + 0.2), true),
            Some(Severity::Bad)
        );
        // Drift: at the 20 ms fault line clean, 30 ms mild, beyond bad.
        assert_eq!(sev(Axis::BeatDrift, drift_score(DRIFT_FAULT_MS), false), Some(Severity::Clean));
        assert_eq!(sev(Axis::BeatDrift, drift_score(25.0), true), Some(Severity::Mild));
        assert_eq!(sev(Axis::BeatDrift, drift_score(30.0), true), Some(Severity::Mild));
        assert_eq!(sev(Axis::BeatDrift, drift_score(31.0), true), Some(Severity::Bad));
        // Clipping: the 2 % limiter fault line is mild.
        let lim = (100.0 - 1500.0 * LIMITER_FAULT_FRACTION as f64) as f32;
        assert_eq!(sev(Axis::Clipping, lim, false), Some(Severity::Mild));
        assert_eq!(sev(Axis::Clipping, 100.0, false), Some(Severity::Clean));
        // Dead air: any dropout (≥ 1 s → ≤ 60) mild; a ~2 s one is the mild floor.
        assert_eq!(sev(Axis::DeadAir, 60.0, true), Some(Severity::Mild));
        assert_eq!(sev(Axis::DeadAir, 40.0, true), Some(Severity::Mild));
        assert_eq!(sev(Axis::DeadAir, 39.0, true), Some(Severity::Bad));
        // A Phase 0 fault is never shown a "none" tip.
        assert_eq!(sev(Axis::GainMatch, 95.0, true), Some(Severity::Mild));
        // Content-defined escalations.
        let clip = axis(Axis::Clipping, 97.0, true, json!({"hard_clips": 1}));
        assert_eq!(severity_of(&clip), Some(Severity::Bad));
        let bar = axis(Axis::PhraseAlignment, 65.0, true, json!({"bar_offset_beats": 2.0}));
        assert_eq!(severity_of(&bar), Some(Severity::Bad));
        let phrase = axis(Axis::PhraseAlignment, 65.0, true, json!({"phrase_offset_bars": 2.0}));
        assert_eq!(severity_of(&phrase), Some(Severity::Mild));
        // Not applicable: no tip.
        assert_eq!(severity_of(&AxisReport::not_applicable(Axis::BeatDrift, "cut")), None);
    }

    fn transition(blend: bool, axes: Vec<AxisReport>) -> TransitionReport {
        TransitionReport {
            index: 0,
            start_s: 70.0,
            end_s: 90.0,
            crossover_s: 80.0,
            from_deck: DeckId::A,
            to_deck: DeckId::B,
            from_track: TrackLabel { id: Some(1), label: "One".into() },
            to_track: TrackLabel { id: Some(2), label: "Two".into() },
            blend,
            mixed_by: MixedBy::Human,
            axes,
            overall: None,
            key_warning: None,
            drift_point_s: None,
            from_position_s: None,
            to_position_s: None,
        }
    }

    #[test]
    fn card_tips_use_measured_values_and_context() {
        let mut da = axis(
            Axis::DeadAir,
            20.0,
            true,
            json!({"dropouts": [{"start_s": 75.0, "len_s": 3.04, "floor_lufs": -60.0}]}),
        );
        da.findings.push(Finding { at_s: 75.0, text: String::new() });
        let t = transition(false, vec![]);
        let tip = card_tip(&da, &t, 0).unwrap();
        assert_eq!(tip.id, "dead_air.bad.track_ran_out");
        assert!(tip.what_happened.contains("about 3.0 seconds"), "{}", tip.what_happened);

        let drift = axis(
            Axis::BeatDrift,
            30.0,
            true,
            json!({"max_ms": 44.6, "worst_at_s": 81.0, "accumulated_ms": 40.0, "notes": []}),
        );
        let tip = card_tip(&drift, &transition(true, vec![]), 0).unwrap();
        assert_eq!(tip.context, "steady_growth");
        let text = format!("{} {}", tip.what_happened, tip.fix);
        assert!(text.contains("45") && !text.contains('{'), "{tip:?}");

        let gain = axis(
            Axis::GainMatch,
            60.0,
            true,
            json!({"step_lu": 4.2, "blend_bump_lu": 0.5, "incoming_trim_db": 0.0, "incoming_gain_db": 0.0, "incoming_lufs": -9.0}),
        );
        let tip = card_tip(&gain, &transition(true, vec![]), 0).unwrap();
        assert_eq!(tip.context, "loudness_mismatch_tracks");
        assert!(tip.what_happened.contains("4.2 LU"));

        let clean = axis(Axis::Clipping, 100.0, false, json!({"true_peak_dbtp": -3.0}));
        let tip = card_tip(&clean, &transition(true, vec![]), 0).unwrap();
        assert_eq!((tip.severity, tip.context.as_str()), (Severity::Clean, "general"));
    }
}
