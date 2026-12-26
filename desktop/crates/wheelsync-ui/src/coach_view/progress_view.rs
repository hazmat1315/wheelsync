//! The progress dashboard: streak and score tiles, one trend row per axis (small
//! multiples: a sparkline per axis in one ink, each labelled in text, so no series is
//! told apart by colour alone), the weakest-axis spotlight, the per-skill mastery radar
//! (Phase 2) and a per-track-pair deep dive: every session on the pair with its change
//! against the first attempt.

use super::{CoachView, now_unix, score_color};
use crate::theme::{Theme, radius, space};
use crate::widgets::{caption, format_date};
use eframe::egui::{
    self, Align2, CornerRadius, Frame, Margin, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wheelsync_coach::Axis;
use wheelsync_coach::curriculum::{self, Course, skill_label};
use wheelsync_coach::progress::{self, PairDeepDive, PairStats, Progress};
use wheelsync_library::{Library, ScoredTransition};

const REFRESH: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct ProgressState {
    read: Option<Instant>,
    data: Progress,
    trans: Vec<ScoredTransition>,
    /// The pair being looked at (lower id first).
    pair: Option<(i64, i64)>,
    course: Course,
    error: Option<String>,
}

impl ProgressState {
    /// Re-read on next use.
    pub fn stale(&mut self) {
        self.read = None;
    }

    fn ensure(&mut self, library: &Arc<Mutex<Library>>) {
        if self.read.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.read = Some(Instant::now());
        let lib = library.lock().unwrap();
        match (
            lib.scored_transitions(),
            lib.list_sessions(),
            lib.lesson_results(),
        ) {
            (Ok(t), Ok(s), Ok(r)) => {
                self.data = progress::progress(&t, &s, now_unix(), 0);
                self.trans = t;
                self.course = curriculum::course(&r);
                self.error = None;
            }
            (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => self.error = Some(e.to_string()),
        }
    }

    /// Track pairs mixed so far (for the library's pair filter).
    pub fn pairs(&mut self, library: &Arc<Mutex<Library>>) -> Vec<PairStats> {
        self.ensure(library);
        self.data.pairs.clone()
    }
}

impl CoachView {
    pub(super) fn progress_panel(&mut self, ui: &mut Ui, theme: &Theme) {
        self.progress.ensure(&self.library);
        let p = theme.p;
        if let Some(e) = &self.progress.error {
            ui.label(RichText::new(format!("Library error: {e}")).color(p.danger));
        }
        egui::ScrollArea::vertical()
            .id_salt("coach-progress")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let d = self.progress.data.clone();
                if d.points.is_empty() {
                    ui.label(
                        RichText::new(
                            "No analysed sessions yet. Record a practice mix or run a drill, and your trends show up here.",
                        )
                        .color(p.text_dim),
                    );
                    tiles(ui, theme, &d);
                    ui.add_space(space::M);
                    self.mastery_section(ui, theme);
                    return;
                }
                tiles(ui, theme, &d);
                ui.add_space(space::M);
                if let Some(w) = d.weakest {
                    let explainer = wheelsync_coach::content::content()
                        .axis_info(w.key())
                        .map_or(String::new(), |a| a.explainer.clone());
                    ui.label(
                        RichText::new(format!(
                            "Your weakest axis lately is {}.",
                            w.label().to_lowercase()
                        ))
                        .font(Theme::strong(13.0))
                        .color(p.text),
                    )
                    .on_hover_text(explainer);
                }
                caption(
                    ui,
                    theme,
                    &format!("TRENDS · {} ANALYSED SESSIONS, OLDEST TO NEWEST", d.points.len()),
                );
                for a in Axis::ALL {
                    let series: Vec<(i64, Option<f32>)> = d
                        .points
                        .iter()
                        .map(|pt| (pt.started_at, pt.axes[a.index()]))
                        .collect();
                    trend_row(ui, theme, a.label(), &series, d.best_axes[a.index()].map(|b| b.1), d.recent_axes[a.index()]);
                }
                let overall: Vec<(i64, Option<f32>)> =
                    d.points.iter().map(|pt| (pt.started_at, pt.overall)).collect();
                trend_row(ui, theme, "Overall", &overall, d.best.map(|b| b.1), d.recent);
                ui.add_space(space::M);
                self.mastery_section(ui, theme);
                ui.add_space(space::M);
                caption(ui, theme, "TRACK PAIRS");
                for pr in d.pairs.iter().take(12) {
                    let sel = self.progress.pair == Some((pr.a, pr.b));
                    let text = format!(
                        "{} ↔ {}   ·   {} transition{} in {} session{}   ·   best {}   ·   last {}",
                        pr.label_a,
                        pr.label_b,
                        pr.transitions,
                        if pr.transitions == 1 { "" } else { "s" },
                        pr.sessions,
                        if pr.sessions == 1 { "" } else { "s" },
                        fmt(pr.best),
                        fmt(pr.last),
                    );
                    if ui
                        .selectable_label(sel, RichText::new(text).size(12.5))
                        .clicked()
                    {
                        self.progress.pair = if sel { None } else { Some((pr.a, pr.b)) };
                    }
                }
                if let Some((a, b)) = self.progress.pair
                    && let Some(pr) = d.pairs.iter().find(|x| (x.a, x.b) == (a, b))
                {
                    let hist = progress::pair_history(&self.progress.trans, a, b);
                    let dd = progress::pair_deep_dive(&self.progress.trans, a, b);
                    if let Some(id) = pair_dive(ui, theme, pr, &hist, &dd) {
                        // Open that session's report.
                        self.mode = super::Mode::Sessions;
                        self.filter = Default::default();
                        self.selected = Some(id);
                        self.list_read = None;
                    }
                }
            });
    }
}

impl CoachView {
    /// Per-skill mastery radar with a text list beside it (the list carries the same
    /// information, so the chart is never the only way to read it).
    fn mastery_section(&mut self, ui: &mut Ui, theme: &Theme) {
        let p = theme.p;
        let c = &self.progress.course;
        caption(
            ui,
            theme,
            &format!("SKILL MASTERY · {}/{} LESSONS PASSED", c.done(), c.total()),
        );
        let skills = c.skills.clone();
        ui.horizontal_top(|ui| {
            let size = ui.available_width().clamp(300.0, 460.0);
            ui.vertical(|ui| {
                super::radar::radar(ui, theme, &skills, size);
                super::radar::legend(ui, theme);
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for pack in &wheelsync_coach::content::content().packs {
                    ui.label(
                        RichText::new(&pack.pack.name)
                            .font(Theme::strong(11.5))
                            .color(p.text_dim),
                    );
                    for s in skills.iter().filter(|s| s.pack_id == pack.pack.id) {
                        ui.label(
                            RichText::new(format!(
                                "   {} · {}{}",
                                skill_label(&s.skill),
                                s.level.label(),
                                s.recent
                                    .map_or(String::new(), |r| format!(" · recent {r:.0}"))
                            ))
                            .size(11.5)
                            .color(
                                if s.level == curriculum::Mastery::None {
                                    p.text_faint
                                } else {
                                    p.text
                                },
                            ),
                        );
                    }
                }
            });
        });
        ui.label(
            RichText::new(format!(
                "Bronze: a lesson of the skill passed. Silver: {}+ scored attempts averaging {:.0}+ over your last {}, half the skill's lessons passed. Gold: {}+ attempts averaging {:.0}+ with none under {:.0}, every lesson passed.",
                curriculum::SILVER_MIN_ATTEMPTS,
                curriculum::SILVER_MEAN,
                curriculum::MASTERY_WINDOW,
                curriculum::GOLD_MIN_ATTEMPTS,
                curriculum::GOLD_MEAN,
                curriculum::GOLD_FLOOR,
            ))
            .size(11.0)
            .color(p.text_faint),
        );
    }
}

fn fmt(s: Option<f32>) -> String {
    s.map_or("–".into(), |v| format!("{v:.0}"))
}

fn tiles(ui: &mut Ui, theme: &Theme, d: &Progress) {
    let p = theme.p;
    let s = d.streak;
    let tiles: [(&str, String, String); 5] = [
        (
            "STREAK",
            format!("{} day{}", s.current, if s.current == 1 { "" } else { "s" }),
            format!("longest {}", s.longest),
        ),
        (
            "DAYS PRACTISED",
            s.days_practised.to_string(),
            "with a kept session".into(),
        ),
        ("BEST", fmt(d.best.map(|b| b.1)), "session average".into()),
        (
            "RECENT",
            fmt(d.recent),
            format!("last {} sessions", progress::RECENT_SESSIONS),
        ),
        (
            "WEAKEST",
            d.weakest.map_or("–".into(), |a| a.label().to_owned()),
            "lowest recent axis".into(),
        ),
    ];
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(space::S, space::S);
        for (label, value, sub) in tiles {
            Frame::new()
                .fill(p.raised)
                .corner_radius(CornerRadius::same(radius::MEDIUM))
                .inner_margin(Margin::same(space::M as i8))
                .show(ui, |ui| {
                    ui.set_width(130.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(label)
                                .font(Theme::strong(10.5))
                                .color(p.text_faint),
                        );
                        let size = if value.chars().count() > 8 {
                            14.0
                        } else {
                            20.0
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(value).font(Theme::mono(size)).color(p.text),
                            )
                            .truncate(),
                        );
                        ui.label(RichText::new(sub).size(11.0).color(p.text_dim));
                    });
                });
        }
    });
}

/// One small-multiple row: label, sparkline (0–100, gaps where the axis didn't apply),
/// latest/best/recent as text.
fn trend_row(
    ui: &mut Ui,
    theme: &Theme,
    label: &str,
    series: &[(i64, Option<f32>)],
    best: Option<f32>,
    recent: Option<f32>,
) {
    let p = theme.p;
    ui.horizontal(|ui| {
        ui.add_sized(
            vec2(118.0, 34.0),
            egui::Label::new(RichText::new(label).size(12.5).color(p.text_dim)),
        );
        let w = (ui.available_width() - 260.0).clamp(160.0, 560.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::hover());
        let hover = sparkline(ui, theme, rect, series, resp.hover_pos());
        if let Some((t, v)) = hover {
            resp.on_hover_text(format!("{}: {v:.0}", format_date(t)));
        }
        let last = series.iter().rev().find_map(|(_, v)| *v);
        ui.label(
            RichText::new(format!("latest {}", fmt(last)))
                .font(Theme::mono(12.0))
                .color(last.map_or(p.text_faint, |v| score_color(theme, v))),
        );
        ui.label(
            RichText::new(format!("best {} · recent {}", fmt(best), fmt(recent)))
                .size(11.5)
                .color(p.text_faint),
        );
    });
}

/// Draws a 0–100 line in `rect`; returns the point nearest the pointer.
fn sparkline(
    ui: &Ui,
    theme: &Theme,
    rect: Rect,
    series: &[(i64, Option<f32>)],
    pointer: Option<egui::Pos2>,
) -> Option<(i64, f32)> {
    let p = theme.p;
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius::SMALL), p.well);
    // Recessive guide at the 80 line ("clean" territory).
    let y_of = |v: f32| rect.bottom() - 3.0 - v.clamp(0.0, 100.0) / 100.0 * (rect.height() - 6.0);
    painter.hline(rect.x_range(), y_of(80.0), Stroke::new(1.0, p.border));
    let n = series.len().max(1);
    let x_of = |i: usize| {
        if n == 1 {
            rect.center().x
        } else {
            rect.left() + 6.0 + i as f32 / (n - 1) as f32 * (rect.width() - 12.0)
        }
    };
    let ink = p.text_dim;
    let mut run: Vec<egui::Pos2> = Vec::new();
    let mut nearest: Option<(f32, i64, f32, egui::Pos2)> = None;
    for (i, (t, v)) in series.iter().enumerate() {
        match v {
            Some(v) => {
                let pt = pos2(x_of(i), y_of(*v));
                run.push(pt);
                if let Some(ptr) = pointer {
                    let dx = (ptr.x - pt.x).abs();
                    if nearest.is_none_or(|(d, ..)| dx < d) {
                        nearest = Some((dx, *t, *v, pt));
                    }
                }
            }
            None => {
                if run.len() > 1 {
                    painter.add(egui::Shape::line(
                        std::mem::take(&mut run),
                        Stroke::new(2.0, ink),
                    ));
                }
                run.clear();
            }
        }
    }
    if run.len() > 1 {
        painter.add(egui::Shape::line(run.clone(), Stroke::new(2.0, ink)));
    }
    // Latest point marked.
    if let Some(&pt) = run.last() {
        painter.circle_filled(pt, 4.0, p.text);
        painter.circle_stroke(pt, 4.0, Stroke::new(2.0, p.well));
    } else if series.iter().all(|(_, v)| v.is_none()) {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "not scored yet",
            Theme::strong(10.5),
            p.text_faint,
        );
    }
    nearest.map(|(_, t, v, pt)| {
        painter.vline(pt.x, rect.y_range(), Stroke::new(1.0, p.text_faint));
        painter.circle_filled(pt, 4.0, p.text);
        (t, v)
    })
}

fn fmt_delta(d: Option<f32>) -> String {
    d.map_or("–".into(), |v| format!("{v:+.0}"))
}

/// The pair page. Returns a session to open, if one was clicked.
fn pair_dive(
    ui: &mut Ui,
    theme: &Theme,
    pr: &PairStats,
    hist: &[progress::PairPoint],
    dd: &PairDeepDive,
) -> Option<i64> {
    let p = theme.p;
    let mut open = None;
    ui.add_space(space::S);
    Frame::new()
        .fill(p.raised)
        .corner_radius(CornerRadius::same(radius::MEDIUM))
        .inner_margin(Margin::same(space::M as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!("{} ↔ {}", pr.label_a, pr.label_b))
                    .font(Theme::strong(14.0))
                    .color(p.text),
            );
            ui.label(
                RichText::new(format!(
                    "{} transitions · average {} · best {}",
                    pr.transitions,
                    fmt(pr.mean),
                    fmt(pr.best)
                ))
                .size(12.0)
                .color(p.text_dim),
            );
            let series: Vec<(i64, Option<f32>)> =
                hist.iter().map(|h| (h.started_at, h.overall)).collect();
            trend_row(ui, theme, "Overall", &series, pr.best, pr.mean);
            for a in Axis::ALL {
                let s: Vec<(i64, Option<f32>)> = hist
                    .iter()
                    .map(|h| (h.started_at, h.axes[a.index()]))
                    .collect();
                trend_row(ui, theme, a.label(), &s, None, None);
            }
            caption(
                ui,
                theme,
                &format!(
                    "EVERY SESSION ON THIS PAIR · CHANGE SINCE YOUR FIRST ATTEMPT ({})",
                    fmt(dd.first)
                ),
            );
            egui::Grid::new(("pair-sessions", dd.a, dd.b))
                .striped(true)
                .spacing(vec2(space::M, 4.0))
                .show(ui, |ui| {
                    for h in ["Date", "Session", "Mixes", "Score", "vs first"] {
                        ui.label(
                            RichText::new(h)
                                .font(Theme::strong(10.5))
                                .color(p.text_faint),
                        );
                    }
                    for a in Axis::ALL {
                        ui.label(
                            RichText::new(a.label())
                                .font(Theme::strong(10.5))
                                .color(p.text_faint),
                        );
                    }
                    ui.end_row();
                    for (i, s) in dd.sessions.iter().enumerate().rev() {
                        if ui
                            .link(RichText::new(format_date(s.started_at)).size(12.0))
                            .on_hover_text("Open this session's report")
                            .clicked()
                        {
                            open = Some(s.session_id);
                        }
                        let mut what = super::filters::kind_prefix(&s.kind)
                            .trim_end_matches([' ', '·'])
                            .to_owned();
                        if what.is_empty() {
                            what = "practice".into();
                        }
                        if i == 0 {
                            what.push_str(" · first");
                        }
                        if s.personal_best {
                            what.push_str(" · best");
                        }
                        ui.label(RichText::new(what).size(11.5).color(p.text_dim));
                        ui.label(
                            RichText::new(format!("{} ({}→)", s.transitions, s.forward))
                                .font(Theme::mono(11.5))
                                .color(p.text_dim),
                        )
                        .on_hover_text(format!(
                            "{} transitions, {} of them {} → {}",
                            s.transitions, s.forward, dd.label_a, dd.label_b
                        ));
                        ui.label(
                            RichText::new(fmt(s.overall))
                                .font(Theme::mono(12.0))
                                .color(s.overall.map_or(p.text_faint, |v| score_color(theme, v))),
                        );
                        delta_cell(ui, theme, s.delta);
                        for a in Axis::ALL {
                            let i = a.index();
                            ui.label(
                                RichText::new(format!(
                                    "{} {}",
                                    fmt(s.axes[i]),
                                    fmt_delta(s.delta_axes[i])
                                ))
                                .font(Theme::mono(11.0))
                                .color(p.text_dim),
                            );
                        }
                        ui.end_row();
                    }
                });
        });
    open
}

/// A change since the first attempt, signed, with its direction also in words.
fn delta_cell(ui: &mut Ui, theme: &Theme, d: Option<f32>) {
    let p = theme.p;
    let (text, color) = match d {
        None => ("–".to_owned(), p.text_faint),
        Some(v) if v >= 0.5 => (format!("{v:+.0} up"), p.success),
        Some(v) if v <= -0.5 => (format!("{v:+.0} down"), p.danger),
        Some(_) => ("same".to_owned(), p.text_dim),
    };
    ui.label(RichText::new(text).font(Theme::mono(12.0)).color(color));
}
