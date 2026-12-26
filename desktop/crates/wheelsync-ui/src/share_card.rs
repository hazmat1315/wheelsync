//! Share cards as PNG (spec §3.5): the session's scores, one headline tip and the date,
//! laid out with the app's own fonts and colours and rasterised offscreen (the same
//! CPU renderer the screenshots and tests use, so no GPU or window is needed). The card
//! is written next to the recording for the learner to share by hand; nothing is
//! uploaded. What goes on the card is decided in `wheelsync_coach::share`.

use crate::coach_view::score_color;
use crate::offscreen::{Image, Offscreen};
use crate::theme::{Theme, radius, space};
use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, RichText, Sense, vec2};
use std::path::Path;
use wheelsync_coach::content::Severity;
use wheelsync_coach::share::ShareCard;

/// Card size in points; rendered at [`CARD_SCALE`] pixels per point (1200 × 675 px, a
/// 16:9 image most chat apps preview whole).
pub const CARD_W: f32 = 600.0;
pub const CARD_H: f32 = 337.5;
pub const CARD_SCALE: f32 = 2.0;

/// Lay the card out in `ui`.
pub fn paint(ui: &mut egui::Ui, card: &ShareCard, theme: &Theme) {
    let p = theme.p;
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::same(space::L as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(ui.available_height());
            ui.spacing_mut().item_spacing.y = space::XS;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("MIX COACH")
                        .font(Theme::strong(11.0))
                        .color(theme.deck_a),
                );
                ui.label(
                    RichText::new(&card.kind)
                        .font(Theme::strong(11.0))
                        .color(p.text_dim),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(&card.date)
                            .font(Theme::mono(11.0))
                            .color(p.text_dim),
                    );
                });
            });
            if let Some((title, passed)) = &card.lesson {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Lesson: {title}"))
                            .font(Theme::strong(12.5))
                            .color(p.text),
                    );
                    let (t, c) = if *passed {
                        ("PASSED", p.success)
                    } else {
                        ("IN PROGRESS", p.warning)
                    };
                    ui.label(RichText::new(t).font(Theme::strong(10.0)).color(c));
                });
            }
            ui.add_space(space::XS);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = space::L;
                // Big score.
                ui.allocate_ui_with_layout(
                    vec2(150.0, 150.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        let (text, color) = match card.overall {
                            Some(o) => (format!("{o:.0}"), score_color(theme, o)),
                            None => ("–".to_owned(), p.text_faint),
                        };
                        ui.label(RichText::new(text).font(Theme::mono(64.0)).color(color));
                        ui.label(
                            RichText::new(card.band.as_deref().unwrap_or("Not scored"))
                                .font(Theme::strong(13.0))
                                .color(p.text),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} transition{}",
                                card.transitions,
                                if card.transitions == 1 { "" } else { "s" }
                            ))
                            .size(11.5)
                            .color(p.text_dim),
                        );
                    },
                );
                // Axis bars.
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 7.0;
                    for (axis, score) in &card.axes {
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                vec2(112.0, 16.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_min_width(112.0);
                                    ui.label(
                                        RichText::new(axis.label()).size(12.0).color(p.text_dim),
                                    );
                                },
                            );
                            let (r, _) = ui.allocate_exact_size(vec2(190.0, 8.0), Sense::hover());
                            ui.painter()
                                .rect_filled(r, CornerRadius::same(radius::SMALL), p.well);
                            if let Some(s) = score {
                                let mut fill = r;
                                fill.set_width(r.width() * (s / 100.0).clamp(0.0, 1.0));
                                ui.painter().rect_filled(
                                    fill,
                                    CornerRadius::same(radius::SMALL),
                                    score_color(theme, *s),
                                );
                            }
                            ui.label(
                                RichText::new(score.map_or("n/a".into(), |s| format!("{s:.0}")))
                                    .font(Theme::mono(12.0))
                                    .color(score.map_or(p.text_faint, |s| score_color(theme, s))),
                            );
                        });
                    }
                });
            });
            ui.add_space(space::XS);
            if let Some(t) = &card.tip {
                Frame::new()
                    .fill(p.well)
                    .corner_radius(CornerRadius::same(radius::MEDIUM))
                    .inner_margin(Margin::same(space::S as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let (label, color) = match t.severity {
                            Severity::Clean => ("KEEP DOING", p.success),
                            Severity::Mild => ("NEXT", p.warning),
                            Severity::Bad => ("NEXT", p.danger),
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label).font(Theme::strong(10.5)).color(color));
                            ui.label(
                                RichText::new(&t.title)
                                    .font(Theme::strong(13.0))
                                    .color(p.text),
                            );
                        });
                        ui.label(RichText::new(&t.fix).size(12.0).color(p.text));
                    });
            }
            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.label(RichText::new(card.footer).size(10.5).color(p.text_faint));
            });
        });
}

/// Rasterise the card (RGBA, [`CARD_W`] × [`CARD_H`] at [`CARD_SCALE`]).
pub fn render(card: &ShareCard, theme: &Theme) -> Image {
    let mut off = Offscreen::new(CARD_W, CARD_H, CARD_SCALE);
    theme.apply(&off.ctx);
    let mut draw = |ui: &mut egui::Ui| paint(ui, card, theme);
    // Fonts settle over the first frames (atlas upload, then layout with real metrics).
    for _ in 0..2 {
        off.frame(vec![], &mut draw);
    }
    let out = off.frame(vec![], &mut draw);
    off.rasterize(out, theme.p.panel)
}

/// PNG bytes of an image.
pub fn encode_png(img: &Image) -> Result<Vec<u8>, png::EncodingError> {
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, img.width as u32, img.height as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header()?;
        w.write_image_data(&img.rgba)?;
    }
    Ok(bytes)
}

/// Render the card and write it to `path` as PNG.
pub fn save(card: &ShareCard, theme: &Theme, path: &Path) -> std::io::Result<()> {
    let png = encode_png(&render(card, theme)).map_err(std::io::Error::other)?;
    std::fs::write(path, png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wheelsync_coach::Axis;
    use wheelsync_coach::share::{FOOTER, ShareTip};

    fn card(tip: bool, lesson: bool) -> ShareCard {
        ShareCard {
            kind: "Loop drill".into(),
            lesson: lesson.then(|| ("Starting a track on the beat".into(), true)),
            date: "2026-12-27".into(),
            overall: Some(78.0),
            band: Some("Strong".into()),
            axes: Axis::ALL
                .into_iter()
                .enumerate()
                .map(|(i, a)| (a, (i != 3).then_some(50.0 + 10.0 * i as f32)))
                .collect(),
            transitions: 4,
            tip: tip.then(|| ShareTip {
                axis: "beat_drift".into(),
                severity: Severity::Bad,
                title: "Ride the pitch fader".into(),
                fix: "Keep a hand on the pitch fader through the whole blend and correct early."
                    .into(),
            }),
            footer: FOOTER,
        }
    }

    fn non_bg(img: &Image, bg: eframe::egui::Color32) -> usize {
        img.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] != bg.r() || p[1] != bg.g() || p[2] != bg.b())
            .count()
    }

    #[test]
    fn card_renders_to_a_valid_png() {
        let theme = Theme::default();
        let dir = tempfile::tempdir().unwrap();
        for (tip, lesson) in [(true, true), (false, false)] {
            let img = render(&card(tip, lesson), &theme);
            assert_eq!((img.width, img.height), (1200, 675));
            assert!(
                non_bg(&img, theme.p.panel) > img.width * img.height / 50,
                "card is mostly blank"
            );
            let path = dir.path().join("card.png");
            save(&card(tip, lesson), &theme, &path).unwrap();
            let dec =
                png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
            let r = dec.read_info().unwrap();
            assert_eq!((r.info().width, r.info().height), (1200, 675));
        }
    }

    #[test]
    fn a_tip_adds_ink() {
        let theme = Theme::default();
        let with = non_bg(&render(&card(true, false), &theme), theme.p.panel);
        let without = non_bg(&render(&card(false, false), &theme), theme.p.panel);
        assert!(with > without, "{with} vs {without}");
    }
}
