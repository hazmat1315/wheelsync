//! The progress dashboard: streak and score tiles, one trend row per axis (small
//! multiples: a sparkline per axis in one ink, each labelled in text, so no series is
//! told apart by colour alone), the weakest-axis spotlight, and a per-track-pair deep
//! dive.

use super::{CoachView, now_unix, score_color};
use crate::theme::{Theme, radius, space};
use crate::widgets::{caption, format_date};
use eframe::egui::{
    self, Align2, CornerRadius, Frame, Margin, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wheelsync_coach::Axis;
use wheelsync_coach::progress::{self, PairStats, Progress};
use wheelsync_library::{Library, ScoredTransition};

const REFRESH: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct ProgressState {
    read: Option<Instant>,
    data: Progress,
    trans: Vec<ScoredTransition>,
    /// The pair being looked at (lower id first).
    pair: Option<(i64, i64)>,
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
        match (lib.scored_transitions(), lib.list_sessions()) {
            (Ok(t), Ok(s)) => {
                self.data = progress::progress(&t, &s, now_unix(), 0);
                self.trans = t;
                self.error = None;
            }
            (Err(e), _) | (_, Err(e)) => self.error = Some(e.to_string()),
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
                    pair_dive(ui, theme, pr, &hist);
                }
            });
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

fn pair_dive(ui: &mut Ui, theme: &Theme, pr: &PairStats, hist: &[progress::PairPoint]) {
    let p = theme.p;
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
            caption(ui, theme, "EVERY TRANSITION OF THIS PAIR");
            for h in hist.iter().rev().take(20) {
                let (from, to) = if h.forward {
                    (&pr.label_a, &pr.label_b)
                } else {
                    (&pr.label_b, &pr.label_a)
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format_date(h.started_at))
                            .size(12.0)
                            .color(p.text_dim),
                    );
                    ui.label(
                        RichText::new(fmt(h.overall))
                            .font(Theme::mono(12.0))
                            .color(h.overall.map_or(p.text_faint, |v| score_color(theme, v))),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{}{from} → {to}",
                            super::filters::kind_prefix(&h.kind)
                        ))
                        .size(12.0)
                        .color(p.text_faint),
                    );
                });
            }
        });
}
