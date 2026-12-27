//! The report model: per-transition cards with five measured axes, the session summary,
//! Markdown export and the mapping to the library's v7 rows.

use crate::SCORING_VERSION;
use serde_json::{Value, json};
use wheelsync_core::DeckId;
use wheelsync_library::{AxisScoreRow, TransitionRow};

/// A scoring axis. Order = [`wheelsync_library::settings::CoachSettings::weights`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Axis {
    DeadAir,
    GainMatch,
    Clipping,
    BeatDrift,
    PhraseAlignment,
}

impl Axis {
    pub const ALL: [Axis; 5] = [
        Axis::DeadAir,
        Axis::GainMatch,
        Axis::Clipping,
        Axis::BeatDrift,
        Axis::PhraseAlignment,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Axis::DeadAir => "dead_air",
            Axis::GainMatch => "gain_match",
            Axis::Clipping => "clipping",
            Axis::BeatDrift => "beat_drift",
            Axis::PhraseAlignment => "phrase_alignment",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Axis::DeadAir => "Dead air",
            Axis::GainMatch => "Gain match",
            Axis::Clipping => "Clipping",
            Axis::BeatDrift => "Beat drift",
            Axis::PhraseAlignment => "Phrase alignment",
        }
    }

    pub fn from_key(k: &str) -> Option<Axis> {
        Axis::ALL.into_iter().find(|a| a.key() == k)
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// A specific measured fault at a moment of the recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub at_s: f64,
    pub text: String,
}

/// One axis of one transition.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisReport {
    pub axis: Axis,
    /// 0..=100; `None` = not applicable (e.g. no beat grids, or a cut has no blend).
    pub score: Option<f32>,
    /// The axis flagged a fault.
    pub fault: bool,
    /// One line: what was measured.
    pub headline: String,
    pub findings: Vec<Finding>,
    /// 1–3 specific fix tips (empty when nothing to fix).
    pub tips: Vec<String>,
    /// The raw measurements (stored in `details_json`).
    pub metrics: Value,
}

impl AxisReport {
    pub fn not_applicable(axis: Axis, why: &str) -> AxisReport {
        AxisReport {
            axis,
            score: None,
            fault: false,
            headline: why.to_owned(),
            findings: vec![],
            tips: vec![],
            metrics: json!({"not_applicable": why}),
        }
    }
}

/// Who moved the controls around a transition (from the event log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedBy {
    Human,
    AutoDj,
    Both,
    Unknown,
    /// An imported recording from another DJ app: no control log exists.
    Imported,
}

impl MixedBy {
    pub fn key(self) -> &'static str {
        match self {
            MixedBy::Human => "human",
            MixedBy::AutoDj => "autodj",
            MixedBy::Both => "both",
            MixedBy::Unknown => "unknown",
            MixedBy::Imported => "imported",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MixedBy::Human => "mixed by you",
            MixedBy::AutoDj => "mixed by Auto-DJ",
            MixedBy::Both => "you and Auto-DJ",
            MixedBy::Unknown => "no control moves logged",
            MixedBy::Imported => "imported recording",
        }
    }

    fn from_key(k: &str) -> MixedBy {
        match k {
            "human" => MixedBy::Human,
            "autodj" => MixedBy::AutoDj,
            "both" => MixedBy::Both,
            "imported" => MixedBy::Imported,
            _ => MixedBy::Unknown,
        }
    }
}

/// What the coach knows about which track (deck) made which sound in a transition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Attribution {
    /// Recorded in Wheelsync: the engine logged each deck, so per-deck figures are exact.
    Engine,
    /// Imported, with the source tracks aligned to the recording: each track's position
    /// and level were recovered from the audio. `confidence` 0..=1 is the weaker of the
    /// two tracks' alignment confidence (see `import::align`).
    Aligned { confidence: f32 },
    /// Imported, audio only (Tier 1): which track made which sound is unknown. Axes that
    /// need it are estimates or not scored, and say so.
    AudioOnly,
}

impl Attribution {
    pub fn key(self) -> &'static str {
        match self {
            Attribution::Engine => "engine",
            Attribution::Aligned { .. } => "aligned",
            Attribution::AudioOnly => "audio_only",
        }
    }

    /// Per-track figures (drift of the incoming track, its level) are attributable.
    pub fn per_deck(self) -> bool {
        !matches!(self, Attribution::AudioOnly)
    }

    /// The recording came from outside Wheelsync (no control log, no deck state).
    pub fn imported(self) -> bool {
        !matches!(self, Attribution::Engine)
    }

    pub fn label(self) -> String {
        match self {
            Attribution::Engine => "recorded in Wheelsync".into(),
            Attribution::Aligned { confidence } => format!(
                "tracks aligned to the recording ({:.0}% confidence)",
                100.0 * confidence
            ),
            Attribution::AudioOnly => "audio only: which track did what is not attributable".into(),
        }
    }

    fn from_json(d: &Value) -> Attribution {
        match d["attribution"].as_str() {
            Some("aligned") => Attribution::Aligned {
                confidence: d["alignment_confidence"].as_f64().unwrap_or(0.0) as f32,
            },
            Some("audio_only") => Attribution::AudioOnly,
            _ => Attribution::Engine,
        }
    }
}

/// How well one selected source track was found in an imported recording.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceAlignment {
    pub label: String,
    /// 0..=1 (see `import::align` for the policy).
    pub confidence: f32,
    /// Confident enough to attribute transitions to it.
    pub used: bool,
    /// Where it was heard in the recording, seconds.
    pub span_s: Option<(f64, f64)>,
    /// Playback speed relative to the file (1.02 = pitched up 2%).
    pub tempo_ratio: Option<f64>,
    /// Why it wasn't used (not found, file missing, …).
    pub reason: Option<String>,
}

/// An imported recording ("score any mix"): where it came from and how much of it could
/// be attributed to tracks.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportSummary {
    /// The imported file's name (not its path: the report may be shared).
    pub file_name: String,
    /// 1 = audio only; 2 = at least one transition attributed by alignment.
    pub tier: u8,
    /// One per source track the user selected (empty: none selected).
    pub sources: Vec<SourceAlignment>,
}

impl ImportSummary {
    fn to_json(&self) -> Value {
        json!({
            "file_name": self.file_name,
            "tier": self.tier,
            "sources": self.sources.iter().map(|s| json!({
                "label": s.label, "confidence": s.confidence, "used": s.used,
                "span_s": s.span_s.map(|(a, b)| json!([a, b])),
                "tempo_ratio": s.tempo_ratio, "reason": s.reason,
            })).collect::<Vec<_>>(),
        })
    }

    fn from_json(v: &Value) -> Option<ImportSummary> {
        Some(ImportSummary {
            file_name: v["file_name"].as_str()?.to_owned(),
            tier: v["tier"].as_u64().unwrap_or(1) as u8,
            sources: v["sources"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| SourceAlignment {
                            label: s["label"].as_str().unwrap_or("").to_owned(),
                            confidence: s["confidence"].as_f64().unwrap_or(0.0) as f32,
                            used: s["used"].as_bool().unwrap_or(false),
                            span_s: s["span_s"]
                                .as_array()
                                .and_then(|p| Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?))),
                            tempo_ratio: s["tempo_ratio"].as_f64(),
                            reason: s["reason"].as_str().map(str::to_owned),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    /// One line for the report header.
    /// What this import's scores can and can't claim.
    pub fn hedge(&self) -> &'static str {
        if self.tier >= 2 {
            IMPORT_HEDGE_ALIGNED
        } else {
            IMPORT_HEDGE
        }
    }

    pub fn tier_label(&self) -> String {
        match self.tier {
            2 => {
                let used = self.sources.iter().filter(|s| s.used).count();
                format!(
                    "Tier 2: {used} of {} source track{} aligned",
                    self.sources.len(),
                    if self.sources.len() == 1 { "" } else { "s" }
                )
            }
            _ => "Tier 1: audio only".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackLabel {
    pub id: Option<u64>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionReport {
    pub index: usize,
    pub start_s: f64,
    pub end_s: f64,
    pub crossover_s: f64,
    pub from_deck: DeckId,
    pub to_deck: DeckId,
    pub from_track: TrackLabel,
    pub to_track: TrackLabel,
    /// Both decks audible together (false: a cut).
    pub blend: bool,
    pub mixed_by: MixedBy,
    /// One entry per [`Axis::ALL`], in order.
    pub axes: Vec<AxisReport>,
    /// Weighted mean of the applicable axes.
    pub overall: Option<f32>,
    /// Passive pre-transition warning ("likely key clash …"); not scored.
    pub key_warning: Option<String>,
    /// The coach actually compared the two tracks' keys for this transition (both keys
    /// detected and framed). A missing key means the check never ran, so a `None`
    /// `key_warning` alone proves nothing — the curriculum gate treats the unit as
    /// unmeasured (see `curriculum::unit_passes`). `false` for reports stored before
    /// this field existed.
    pub key_check: bool,
    /// Worst beat-drift moment, for "jump to drift point".
    pub drift_point_s: Option<f64>,
    /// Track positions at the window start (for "solo outgoing/incoming" playback).
    pub from_position_s: Option<f64>,
    pub to_position_s: Option<f64>,
    /// Whether per-deck figures are known (engine), recovered (aligned) or not (audio).
    pub attribution: Attribution,
}

impl TransitionReport {
    pub fn axis(&self, a: Axis) -> Option<&AxisReport> {
        self.axes.iter().find(|r| r.axis == a)
    }

    pub fn faults(&self) -> usize {
        self.axes.iter().filter(|a| a.fault).count()
    }

    /// "Deck A → Deck B" for an engine recording; imported recordings have no decks.
    pub fn route(&self) -> String {
        if self.attribution.imported() {
            "track change".into()
        } else {
            format!("Deck {} → Deck {}", self.from_deck, self.to_deck)
        }
    }
}

/// The standing caveat on every imported report.
pub const IMPORT_HEDGE: &str = "Scored from the mixed audio: transitions, gaps, levels, \
    clipping and bar structure are measured; beat drift and which track did what are \
    estimates unless the source tracks were aligned to the recording.";

/// The hedge on a Tier 2 import (at least two source tracks aligned).
pub const IMPORT_HEDGE_ALIGNED: &str = "Scored from the mixed audio with the source tracks \
    aligned to it: transitions between aligned tracks are attributed and scored like a \
    Wheelsync recording, except that trims, faders and EQ are unknown. Anything outside \
    the aligned spans is scored from the audio alone.";

impl SourceAlignment {
    /// "found 1:02–6:40 at +1.6%, 82% confidence" / why it wasn't used.
    pub fn describe(&self) -> String {
        let conf = format!("{:.0}% confidence", 100.0 * self.confidence);
        match (self.used, self.span_s) {
            (true, Some((a, b))) => format!(
                "found {}–{}{}, {conf}",
                clock(a),
                clock(b),
                self.tempo_ratio.map_or(String::new(), |r| format!(
                    " at {:+.1}% speed",
                    100.0 * (r - 1.0)
                ))
            ),
            _ => format!(
                "not attributed ({}{conf})",
                self.reason
                    .as_deref()
                    .map_or(String::new(), |r| format!("{r}, "))
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionReport {
    pub scoring_version: u32,
    pub duration_s: f64,
    pub transitions: Vec<TransitionReport>,
    pub overall: Option<f32>,
    /// Descriptive set energy: (time s, short-term loudness LUFS) every 30 s.
    pub energy: Vec<(f64, f32)>,
    /// Descriptive notes on the energy curve (dips), no judgement.
    pub energy_notes: Vec<String>,
    /// Anything that limits the analysis (recorder dropouts, too short, …).
    pub notes: Vec<String>,
    /// Set for an imported recording ("score any mix").
    pub import: Option<ImportSummary>,
}

/// `m:ss` (or `h:mm:ss`).
pub fn clock(t_s: f64) -> String {
    let t = t_s.max(0.0).round() as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

/// Weighted mean of the applicable scores; `weights` in [`Axis::ALL`] order.
pub fn weighted_overall(axes: &[AxisReport], weights: &[u8; 5]) -> Option<f32> {
    let (mut sum, mut wsum) = (0.0f32, 0.0f32);
    for a in axes {
        if let Some(s) = a.score {
            let w = weights[a.axis.index()] as f32;
            sum += s * w;
            wsum += w;
        }
    }
    (wsum > 0.0).then(|| (sum / wsum * 10.0).round() / 10.0)
}

/// The content-library tips for a transition's axes that need work (mild or bad), worst
/// first.
pub fn coach_tips(t: &TransitionReport) -> Vec<crate::content::RenderedTip> {
    use crate::content::{Severity, card_tip, seed_of};
    let mut v: Vec<_> = t
        .axes
        .iter()
        .filter_map(|a| card_tip(a, t, seed_of(t) + a.axis.index()))
        .filter(|c| c.severity != Severity::Clean)
        .collect();
    v.sort_by_key(|c| std::cmp::Reverse(c.severity));
    v
}

// ------------------------------------------------------------------ JSON / rows

fn findings_json(f: &[Finding]) -> Value {
    Value::Array(
        f.iter()
            .map(|f| json!({"at_s": f.at_s, "text": f.text}))
            .collect(),
    )
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl AxisReport {
    pub fn to_row(&self) -> AxisScoreRow {
        AxisScoreRow {
            axis: self.axis.key().to_owned(),
            score: self.score,
            details_json: json!({
                "fault": self.fault,
                "headline": self.headline,
                "findings": findings_json(&self.findings),
                "tips": self.tips,
                "metrics": self.metrics,
            })
            .to_string(),
        }
    }

    pub fn from_row(r: &AxisScoreRow) -> Option<AxisReport> {
        let d: Value = serde_json::from_str(&r.details_json).ok()?;
        Some(AxisReport {
            axis: Axis::from_key(&r.axis)?,
            score: r.score,
            fault: d["fault"].as_bool().unwrap_or(false),
            headline: d["headline"].as_str().unwrap_or("").to_owned(),
            findings: d["findings"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|f| {
                            Some(Finding {
                                at_s: f["at_s"].as_f64()?,
                                text: f["text"].as_str()?.to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            tips: strings(&d["tips"]),
            metrics: d["metrics"].clone(),
        })
    }
}

impl TransitionReport {
    pub fn to_row(&self) -> TransitionRow {
        TransitionRow {
            idx: self.index as u32,
            start_s: self.start_s,
            end_s: self.end_s,
            crossover_s: self.crossover_s,
            from_deck: self.from_deck.index() as u8,
            to_deck: self.to_deck.index() as u8,
            from_track_id: self.from_track.id.map(|i| i as i64),
            to_track_id: self.to_track.id.map(|i| i as i64),
            overall_score: self.overall,
            details_json: json!({
                "from_label": self.from_track.label,
                "to_label": self.to_track.label,
                "blend": self.blend,
                "mixed_by": self.mixed_by.key(),
                "key_warning": self.key_warning,
                "key_check": self.key_check,
                "drift_point_s": self.drift_point_s,
                "from_position_s": self.from_position_s,
                "to_position_s": self.to_position_s,
                "attribution": self.attribution.key(),
                "alignment_confidence": match self.attribution {
                    Attribution::Aligned { confidence } => Some(confidence),
                    _ => None,
                },
            })
            .to_string(),
            scores: self.axes.iter().map(AxisReport::to_row).collect(),
        }
    }

    pub fn from_row(r: &TransitionRow) -> Option<TransitionReport> {
        let d: Value = serde_json::from_str(&r.details_json).ok()?;
        Some(TransitionReport {
            index: r.idx as usize,
            start_s: r.start_s,
            end_s: r.end_s,
            crossover_s: r.crossover_s,
            from_deck: DeckId::from_index(r.from_deck)?,
            to_deck: DeckId::from_index(r.to_deck)?,
            from_track: TrackLabel {
                id: r.from_track_id.map(|i| i as u64),
                label: d["from_label"].as_str().unwrap_or("").to_owned(),
            },
            to_track: TrackLabel {
                id: r.to_track_id.map(|i| i as u64),
                label: d["to_label"].as_str().unwrap_or("").to_owned(),
            },
            blend: d["blend"].as_bool().unwrap_or(false),
            mixed_by: MixedBy::from_key(d["mixed_by"].as_str().unwrap_or("")),
            axes: r.scores.iter().filter_map(AxisReport::from_row).collect(),
            overall: r.overall_score,
            key_warning: d["key_warning"].as_str().map(str::to_owned),
            key_check: d["key_check"].as_bool().unwrap_or(false),
            drift_point_s: d["drift_point_s"].as_f64(),
            from_position_s: d["from_position_s"].as_f64(),
            to_position_s: d["to_position_s"].as_f64(),
            attribution: Attribution::from_json(&d),
        })
    }
}

impl SessionReport {
    /// The session-level part, stored in `sessions.summary_json`.
    pub fn summary_json(&self) -> String {
        json!({
            "scoring_version": self.scoring_version,
            "duration_s": self.duration_s,
            "energy": self.energy.iter().map(|(t, l)| json!([t, l])).collect::<Vec<_>>(),
            "energy_notes": self.energy_notes,
            "notes": self.notes,
            "import": self.import.as_ref().map(ImportSummary::to_json),
        })
        .to_string()
    }

    pub fn to_rows(&self) -> Vec<TransitionRow> {
        self.transitions
            .iter()
            .map(TransitionReport::to_row)
            .collect()
    }

    /// Rebuild from what the library stored.
    pub fn from_stored(
        scoring_version: Option<u32>,
        overall: Option<f32>,
        summary_json: Option<&str>,
        rows: &[TransitionRow],
    ) -> SessionReport {
        let s: Value = summary_json
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or(Value::Null);
        SessionReport {
            scoring_version: scoring_version.unwrap_or(SCORING_VERSION),
            duration_s: s["duration_s"].as_f64().unwrap_or(0.0),
            transitions: rows.iter().filter_map(TransitionReport::from_row).collect(),
            overall,
            energy: s["energy"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()? as f32)))
                        .collect()
                })
                .unwrap_or_default(),
            energy_notes: strings(&s["energy_notes"]),
            notes: strings(&s["notes"]),
            import: ImportSummary::from_json(&s["import"]),
        }
    }

    // -------------------------------------------------------------- Markdown

    /// The report as Markdown (the export format; readable anywhere).
    pub fn to_markdown(&self, title: &str) -> String {
        let mut md = String::new();
        let score = |s: Option<f32>| s.map_or("–".to_owned(), |s| format!("{s:.0}"));
        md.push_str(&format!("# {title}\n\n"));
        md.push_str(&format!(
            "Length {} · {} transition{} · overall **{}**/100 · scoring v{}\n\n",
            clock(self.duration_s),
            self.transitions.len(),
            if self.transitions.len() == 1 { "" } else { "s" },
            score(self.overall),
            self.scoring_version
        ));
        if let Some(b) = self
            .overall
            .and_then(|o| crate::content::content().set_band(o))
        {
            md.push_str(&format!("**{}** {}\n\n", b.headline, b.body));
        }
        md.push_str(
            "Scores are measurements of mechanical faults (gaps, levels, clipping, beat \
             alignment, bar/phrase placement). They say nothing about track choice or taste.\n\n",
        );
        if let Some(imp) = &self.import {
            md.push_str(&format!(
                "Imported recording `{}` · {}. {}\n\n",
                imp.file_name.replace('`', "'"),
                imp.tier_label(),
                imp.hedge()
            ));
            for s in &imp.sources {
                md.push_str(&format!("- Source **{}**: {}\n", s.label, s.describe()));
            }
            if !imp.sources.is_empty() {
                md.push('\n');
            }
        }
        for n in &self.notes {
            md.push_str(&format!("> Note: {n}\n\n"));
        }
        if self.transitions.is_empty() {
            md.push_str("No transitions were detected in this recording.\n\n");
        }
        for t in &self.transitions {
            md.push_str(&format!(
                "## Transition {} · {}–{} · {}\n\n",
                t.index + 1,
                clock(t.start_s),
                clock(t.end_s),
                t.route()
            ));
            if t.attribution.imported() {
                md.push_str(&format!("*{}*\n\n", t.attribution.label()));
            }
            md.push_str(&format!(
                "**{}** → **{}** · {} · {} · overall **{}**\n\n",
                t.from_track.label,
                t.to_track.label,
                if t.blend { "blend" } else { "cut" },
                t.mixed_by.label(),
                score(t.overall)
            ));
            if let Some(w) = &t.key_warning {
                md.push_str(&format!("> ⚠ {w}\n\n"));
            }
            md.push_str("| Axis | Score | Measured |\n|---|---:|---|\n");
            for a in &t.axes {
                md.push_str(&format!(
                    "| {} | {} | {} |\n",
                    a.axis.label(),
                    score(a.score),
                    a.headline.replace('|', "/")
                ));
            }
            md.push('\n');
            let findings: Vec<&Finding> = t.axes.iter().flat_map(|a| &a.findings).collect();
            if !findings.is_empty() {
                md.push_str("**What happened**\n\n");
                for f in findings {
                    md.push_str(&format!("- {} · {}\n", clock(f.at_s), f.text));
                }
                md.push('\n');
            }
            let tips: Vec<(Axis, &String)> = t
                .axes
                .iter()
                .flat_map(|a| a.tips.iter().map(move |tip| (a.axis, tip)))
                .collect();
            if !tips.is_empty() {
                md.push_str("**Tips**\n\n");
                for (axis, tip) in tips {
                    md.push_str(&format!("- *{}:* {tip}\n", axis.label()));
                }
                md.push('\n');
            }
            let coach = coach_tips(t);
            if !coach.is_empty() {
                md.push_str("**Coach tips**\n\n");
                for c in coach {
                    md.push_str(&format!(
                        "- **{}** ({}, {}). {} {}",
                        c.title,
                        Axis::from_key(&c.axis).map_or("", Axis::label),
                        crate::content::content()
                            .band(c.severity)
                            .map_or("", |b| b.label.as_str()),
                        c.what_happened,
                        c.fix
                    ));
                    if let Some(d) = &c.drill {
                        md.push_str(&format!(" Drill: {d}"));
                    }
                    md.push('\n');
                }
                md.push('\n');
            }
        }
        if !self.energy.is_empty() {
            md.push_str("## Energy (descriptive)\n\n");
            md.push_str(
                "Short-term loudness every 30 s. This describes the set's shape; it is not \
                 scored.\n\n",
            );
            let line: Vec<String> = self
                .energy
                .iter()
                .map(|(t, l)| format!("{} {:.0}", clock(*t), l))
                .collect();
            md.push_str(&format!("`{}` (LUFS)\n\n", line.join(" · ")));
            for n in &self.energy_notes {
                md.push_str(&format!("- {n}\n"));
            }
            md.push('\n');
        }
        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> SessionReport {
        let axis = |a: Axis, s: Option<f32>, fault: bool| AxisReport {
            axis: a,
            score: s,
            fault,
            headline: format!("{} | measured", a.label()),
            findings: if fault {
                vec![Finding {
                    at_s: 75.0,
                    text: "4.0 s of near-silence".into(),
                }]
            } else {
                vec![]
            },
            tips: if fault {
                vec!["Start the incoming track earlier.".into()]
            } else {
                vec![]
            },
            metrics: json!({"x": 1.5}),
        };
        let axes = vec![
            axis(Axis::DeadAir, Some(0.0), true),
            axis(Axis::GainMatch, Some(100.0), false),
            axis(Axis::Clipping, Some(100.0), false),
            axis(Axis::BeatDrift, None, false),
            axis(Axis::PhraseAlignment, Some(70.0), false),
        ];
        let t = TransitionReport {
            index: 0,
            start_s: 70.0,
            end_s: 74.0,
            crossover_s: 74.0,
            from_deck: DeckId::A,
            to_deck: DeckId::B,
            from_track: TrackLabel {
                id: Some(1),
                label: "One".into(),
            },
            to_track: TrackLabel {
                id: None,
                label: "Two".into(),
            },
            blend: false,
            mixed_by: MixedBy::Human,
            overall: weighted_overall(&axes, &[1; 5]),
            axes,
            key_warning: Some("Likely key clash: 8A → 2B".into()),
            key_check: true,
            drift_point_s: None,
            from_position_s: Some(120.0),
            to_position_s: Some(0.5),
            attribution: crate::report::Attribution::Engine,
        };
        SessionReport {
            scoring_version: SCORING_VERSION,
            duration_s: 150.0,
            overall: t.overall,
            transitions: vec![t],
            energy: vec![(0.0, -12.0), (30.0, -11.5)],
            energy_notes: vec!["Energy dipped at 1:10".into()],
            notes: vec![],
            import: None,
        }
    }

    #[test]
    fn overall_is_the_weighted_mean_of_applicable_axes() {
        let r = sample();
        // (0 + 100 + 100 + 70) / 4, beat drift not applicable.
        assert_eq!(r.overall, Some(67.5));
        let axes = &r.transitions[0].axes;
        assert_eq!(weighted_overall(axes, &[0, 1, 1, 1, 1]), Some(90.0));
        assert_eq!(weighted_overall(axes, &[0; 5]), None);
        assert_eq!(clock(75.4), "1:15");
        assert_eq!(clock(3725.0), "1:02:05");
    }

    #[test]
    fn report_round_trips_through_library_rows() {
        let r = sample();
        let back = SessionReport::from_stored(
            Some(r.scoring_version),
            r.overall,
            Some(&r.summary_json()),
            &r.to_rows(),
        );
        assert_eq!(back, r);
    }

    #[test]
    fn markdown_has_scores_findings_tips_and_warnings() {
        let md = sample().to_markdown("Practice mix");
        assert!(md.starts_with("# Practice mix\n"));
        assert!(
            md.contains("overall **68**/100") || md.contains("overall **67**/100"),
            "{md}"
        );
        assert!(md.contains("| Dead air | 0 |"));
        assert!(md.contains("| Beat drift | – |"));
        assert!(md.contains("Dead air / measured"), "pipes are escaped");
        assert!(md.contains("- 1:15 · 4.0 s of near-silence"));
        assert!(md.contains("- *Dead air:* Start the incoming track earlier."));
        assert!(md.contains("> ⚠ Likely key clash: 8A → 2B"));
        assert!(md.contains("## Energy (descriptive)"));
    }
}
