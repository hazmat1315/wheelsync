//! Share cards (spec §3.5): a one-glance summary of a session report for the learner to
//! share by hand: the session's scores per axis, one headline tip and the date. This
//! module builds the card's *content* (pure, tested); the UI rasterises it to a PNG
//! saved next to the recording. Nothing is uploaded: no accounts, no social APIs.
//!
//! The headline tip is the most useful single thing to work on, chosen the way the
//! report card chooses: a lesson session leads with its lesson's top tip; otherwise the
//! worst-severity content tip of the session (ties: the lower axis score, then the
//! earlier transition). A session with nothing to fix gets the clean-band tip of its
//! lowest axis (what to keep doing). Only measured faults are named.

use crate::content::{RenderedTip, Severity, card_tip, content, seed_of};
use crate::curriculum;
use crate::drill::DrillKind;
use crate::report::{Axis, SessionReport};
use wheelsync_library::{KIND_GUIDED, SessionRow};

/// File name of the card in the session directory.
pub const SHARE_CARD_FILE: &str = "share-card.png";
/// The card's footer (keeps the claim honest wherever the image ends up).
pub const FOOTER: &str = "Wheelsync Mix Coach · measured mechanics, not taste";

#[derive(Debug, Clone, PartialEq)]
pub struct ShareTip {
    pub axis: String,
    pub severity: Severity,
    pub title: String,
    pub fix: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShareCard {
    /// "Practice mix", "Loop drill", "Guided first mix".
    pub kind: String,
    /// Lesson title and whether this session passed it.
    pub lesson: Option<(String, bool)>,
    /// `YYYY-MM-DD` (UTC, like the rest of the app).
    pub date: String,
    pub overall: Option<f32>,
    /// Set-score band headline (`scale.toml`).
    pub band: Option<String>,
    /// Session mean per axis, [`Axis::ALL`] order (`None`: never applied).
    pub axes: Vec<(Axis, Option<f32>)>,
    pub transitions: usize,
    pub tip: Option<ShareTip>,
    pub footer: &'static str,
}

fn share_tip(t: &RenderedTip) -> ShareTip {
    ShareTip {
        axis: t.axis.clone(),
        severity: t.severity,
        title: t.title.clone(),
        fix: t.fix.clone(),
    }
}

fn mean(v: impl Iterator<Item = f32>) -> Option<f32> {
    let (mut s, mut n) = (0.0f32, 0u32);
    for x in v {
        s += x;
        n += 1;
    }
    (n > 0).then(|| s / n as f32)
}

/// The single most useful tip of a report (see the module docs).
pub fn headline_tip(report: &SessionReport) -> Option<RenderedTip> {
    let mut best: Option<(Severity, f32, usize, RenderedTip)> = None;
    for t in &report.transitions {
        for a in &t.axes {
            let Some(score) = a.score else { continue };
            let Some(tip) = card_tip(a, t, seed_of(t) + a.axis.index()) else {
                continue;
            };
            if tip.severity == Severity::Clean {
                continue;
            }
            let better = match &best {
                None => true,
                Some((s, sc, ix, _)) => {
                    (tip.severity, -score, std::cmp::Reverse(t.index))
                        > (*s, -*sc, std::cmp::Reverse(*ix))
                }
            };
            if better {
                best = Some((tip.severity, score, t.index, tip));
            }
        }
    }
    if let Some((.., tip)) = best {
        return Some(tip);
    }
    // Nothing to fix: the clean tip of the lowest-scoring axis.
    let (t, a) = report
        .transitions
        .iter()
        .flat_map(|t| t.axes.iter().map(move |a| (t, a)))
        .filter(|(_, a)| a.score.is_some())
        .min_by(|x, y| x.1.score.unwrap().total_cmp(&y.1.score.unwrap()))?;
    card_tip(a, t, seed_of(t) + a.axis.index())
}

/// Build the card for an analysed session.
pub fn share_card(row: &SessionRow, report: &SessionReport) -> ShareCard {
    let kind = match row.kind.as_str() {
        KIND_GUIDED => "Guided first mix",
        wheelsync_library::KIND_IMPORTED => "Imported mix",
        k => DrillKind::from_key(k).map_or("Practice mix", DrillKind::label),
    }
    .to_owned();
    let focus = curriculum::focus(row, report);
    let tip = focus
        .as_ref()
        .and_then(|f| f.tips.first().cloned())
        .or_else(|| headline_tip(report));
    let axes = Axis::ALL
        .into_iter()
        .map(|a| {
            (
                a,
                mean(
                    report
                        .transitions
                        .iter()
                        .filter_map(|t| t.axis(a).and_then(|r| r.score)),
                ),
            )
        })
        .collect();
    ShareCard {
        kind,
        lesson: focus.map(|f| (f.title, f.attempt.passed)),
        date: crate::practice::date(row.started_at)
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_owned(),
        overall: report.overall,
        band: report
            .overall
            .and_then(|o| content().set_band(o))
            .map(|b| b.headline.clone()),
        axes,
        transitions: report.transitions.len(),
        tip: tip.as_ref().map(share_tip),
        footer: FOOTER,
    }
}

impl ShareCard {
    /// The card as plain text (alt text for the image, and the clipboard).
    pub fn alt_text(&self) -> String {
        let mut s = format!("Mix Coach · {} · {}", self.kind, self.date);
        if let Some((l, passed)) = &self.lesson {
            s.push_str(&format!(
                "\nLesson: {l} ({})",
                if *passed { "passed" } else { "in progress" }
            ));
        }
        match self.overall {
            Some(o) => s.push_str(&format!("\nSet score {o:.0}/100")),
            None => s.push_str("\nNot scored"),
        }
        if let Some(b) = &self.band {
            s.push_str(&format!(" · {b}"));
        }
        for (a, sc) in &self.axes {
            if let Some(sc) = sc {
                s.push_str(&format!("\n{}: {sc:.0}", a.label()));
            }
        }
        if let Some(t) = &self.tip {
            s.push_str(&format!("\nNext: {} {}", t.title, t.fix));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{AxisReport, MixedBy, TrackLabel, TransitionReport};
    use serde_json::json;
    use std::path::PathBuf;
    use wheelsync_core::DeckId;
    use wheelsync_library::SessionStatus;

    fn tr(index: usize, scores: [Option<f32>; 5]) -> TransitionReport {
        TransitionReport {
            index,
            start_s: 30.0 * (index + 1) as f64,
            end_s: 30.0 * (index + 1) as f64 + 20.0,
            crossover_s: 30.0 * (index + 1) as f64 + 10.0,
            from_deck: DeckId::A,
            to_deck: DeckId::B,
            from_track: TrackLabel {
                id: Some(1),
                label: "One".into(),
            },
            to_track: TrackLabel {
                id: Some(2),
                label: "Two".into(),
            },
            blend: true,
            mixed_by: MixedBy::Human,
            axes: Axis::ALL
                .into_iter()
                .map(|a| AxisReport {
                    axis: a,
                    score: scores[a.index()],
                    fault: false,
                    headline: String::new(),
                    findings: vec![],
                    tips: vec![],
                    metrics: match a {
                        Axis::BeatDrift => json!({"max_ms": 30.0}),
                        Axis::GainMatch => json!({"step_lu": 6.0, "incoming_lufs": -9.0}),
                        _ => json!({}),
                    },
                })
                .collect(),
            overall: Some(70.0),
            key_warning: None,
            key_check: true,
            drift_point_s: None,
            from_position_s: None,
            to_position_s: None,
            attribution: crate::report::Attribution::Engine,
        }
    }

    fn report(ts: Vec<TransitionReport>, overall: Option<f32>) -> SessionReport {
        SessionReport {
            scoring_version: 1,
            duration_s: 200.0,
            transitions: ts,
            overall,
            energy: vec![],
            energy_notes: vec![],
            notes: vec![],
            import: None,
        }
    }

    fn row(kind: &str, lesson: Option<&str>) -> SessionRow {
        SessionRow {
            id: 1,
            started_at: 1_798_329_600, // 2026-12-27
            dir: PathBuf::new(),
            duration_s: 200.0,
            sample_rate: 48_000,
            bit_depth: 16,
            status: SessionStatus::Analysed,
            scoring_version: Some(1),
            overall_score: Some(70.0),
            transition_count: 1,
            analysed_at: None,
            summary_json: None,
            kind: kind.into(),
            drill_json: None,
            lesson_id: lesson.map(str::to_owned),
        }
    }

    fn scores(drift: f32, gain: f32) -> [Option<f32>; 5] {
        let mut s = [Some(100.0); 5];
        s[Axis::BeatDrift.index()] = Some(drift);
        s[Axis::GainMatch.index()] = Some(gain);
        s
    }

    #[test]
    fn card_has_scores_date_and_one_headline_tip() {
        let r = report(
            vec![tr(0, scores(70.0, 100.0)), tr(1, scores(30.0, 100.0))],
            Some(72.0),
        );
        let c = share_card(&row("free", None), &r);
        assert_eq!(c.kind, "Practice mix");
        assert_eq!(c.date, "2026-12-27");
        assert_eq!(c.overall, Some(72.0));
        assert!(c.band.is_some());
        assert_eq!(c.transitions, 2);
        assert_eq!(c.axes.len(), 5);
        assert_eq!(
            c.axes[Axis::BeatDrift.index()],
            (Axis::BeatDrift, Some(50.0))
        );
        let tip = c.tip.clone().unwrap();
        assert_eq!(
            (tip.axis.as_str(), tip.severity),
            ("beat_drift", Severity::Bad)
        );
        assert_eq!(c.lesson, None);
        let alt = c.alt_text();
        assert!(alt.starts_with("Mix Coach · Practice mix · 2026-12-27"));
        assert!(alt.contains("Set score 72/100") && alt.contains("Beat drift: 50"));
        assert!(alt.contains(&format!("Next: {}", tip.title)));
    }

    #[test]
    fn headline_prefers_severity_then_lower_score() {
        // Gain bad (score 40) beats drift mild (70); between two bad ones the lower wins.
        let r = report(vec![tr(0, scores(70.0, 40.0))], Some(60.0));
        assert_eq!(headline_tip(&r).unwrap().axis, "gain_match");
        let r = report(vec![tr(0, scores(55.0, 10.0))], Some(60.0));
        assert_eq!(headline_tip(&r).unwrap().axis, "gain_match");
    }

    #[test]
    fn clean_session_gets_a_keep_doing_tip_and_empty_one_none() {
        let r = report(vec![tr(0, scores(95.0, 99.0))], Some(97.0));
        let t = headline_tip(&r).unwrap();
        assert_eq!(
            (t.axis.as_str(), t.severity),
            ("beat_drift", Severity::Clean)
        );
        let empty = report(vec![], None);
        assert_eq!(headline_tip(&empty), None);
        let c = share_card(&row("loop", None), &empty);
        assert_eq!(
            (c.kind.as_str(), c.overall, c.tip.as_ref()),
            ("Loop drill", None, None)
        );
        assert!(c.alt_text().contains("Not scored"));
        assert!(c.axes.iter().all(|(_, s)| s.is_none()));
    }

    #[test]
    fn lesson_sessions_lead_with_the_lessons_tip() {
        // Gain is worse, but the lesson is about phrase alignment.
        let mut s = scores(100.0, 10.0);
        s[Axis::PhraseAlignment.index()] = Some(50.0);
        let r = report(vec![tr(0, s)], Some(60.0));
        let c = share_card(&row("free", Some("phrasing.clean_exit")), &r);
        assert_eq!(c.tip.unwrap().axis, "phrase_alignment");
        let (title, passed) = c.lesson.unwrap();
        assert_eq!(title, "Leaving on the phrase");
        assert!(!passed);
        let g = share_card(&row(KIND_GUIDED, Some("beatmatching.first_mix")), &r);
        assert_eq!(g.kind, "Guided first mix");
        assert!(
            g.lesson.unwrap().1,
            "any transition passes the guided lesson"
        );
    }
}
