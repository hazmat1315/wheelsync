//! Per-skill mastery radar (egui painter). One spoke per curriculum skill, grouped by
//! pack (clockwise from the top in course order). Two shapes: the filled one is the
//! mastery level (rings at bronze, silver, gold), the outlined one the recent lesson
//! score (0–100 on the same radius). Skills are named at the spoke ends and listed in
//! text next to the chart (see the course view), so nothing is told apart by colour
//! alone.

use crate::theme::Theme;
use eframe::egui::{self, Align2, Color32, Pos2, Sense, Shape, Stroke, Ui, pos2, vec2};
use wheelsync_coach::curriculum::{Mastery, SkillMastery, skill_label};

/// Angle of spoke `i` of `n`, radians: the first points straight up, then clockwise.
pub(crate) fn spoke_angle(i: usize, n: usize) -> f32 {
    -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * i as f32 / n.max(1) as f32
}

/// The polygon of `values` (each 0..=1, clamped) on spokes around `center`.
pub(crate) fn spoke_points(center: Pos2, radius: f32, values: &[f32]) -> Vec<Pos2> {
    let n = values.len();
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let a = spoke_angle(i, n);
            let r = radius * v.clamp(0.0, 1.0);
            pos2(center.x + r * a.cos(), center.y + r * a.sin())
        })
        .collect()
}

/// Mastery as a radius fraction: rings at 1/3 (bronze), 2/3 (silver), 1 (gold).
pub(crate) fn level_value(m: Mastery) -> f32 {
    m.rank() as f32 / 3.0
}

/// Draw the radar in a `size` square. Returns the hovered skill, if any.
pub(crate) fn radar(
    ui: &mut Ui,
    theme: &Theme,
    skills: &[SkillMastery],
    size: f32,
) -> Option<usize> {
    let p = theme.p;
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter_at(rect.expand(2.0));
    let c = rect.center();
    // Room for labels round the outside.
    let radius = size * 0.5 - 62.0;
    let n = skills.len();
    if n < 3 {
        painter.text(
            c,
            Align2::CENTER_CENTER,
            "no skills",
            Theme::strong(11.0),
            p.text_faint,
        );
        return None;
    }
    for (ring, label) in [(1.0 / 3.0, "B"), (2.0 / 3.0, "S"), (1.0, "G")] {
        let pts = spoke_points(c, radius, &vec![ring; n]);
        painter.add(Shape::closed_line(pts, Stroke::new(1.0, p.border)));
        painter.text(
            pos2(c.x + 3.0, c.y - radius * ring),
            Align2::LEFT_BOTTOM,
            label,
            Theme::strong(9.0),
            p.text_faint,
        );
    }
    let mut last_pack = "";
    for (i, s) in skills.iter().enumerate() {
        let a = spoke_angle(i, n);
        let tip = pos2(c.x + radius * a.cos(), c.y + radius * a.sin());
        // Pack boundaries get a stronger spoke.
        let stroke = if s.pack_id != last_pack {
            Stroke::new(1.0, p.text_faint)
        } else {
            Stroke::new(1.0, p.border)
        };
        last_pack = &s.pack_id;
        painter.line_segment([c, tip], stroke);
        let lp = pos2(
            c.x + (radius + 6.0) * a.cos(),
            c.y + (radius + 6.0) * a.sin(),
        );
        let align = match (a.cos(), a.sin()) {
            (x, _) if x > 0.25 => Align2::LEFT_CENTER,
            (x, _) if x < -0.25 => Align2::RIGHT_CENTER,
            (_, y) if y < 0.0 => Align2::CENTER_BOTTOM,
            _ => Align2::CENTER_TOP,
        };
        let color = if s.level == Mastery::None {
            p.text_faint
        } else {
            p.text_dim
        };
        painter.text(lp, align, skill_label(&s.skill), Theme::body(9.5), color);
    }
    let accent = theme.deck_a;
    let level: Vec<f32> = skills.iter().map(|s| level_value(s.level)).collect();
    let pts = spoke_points(c, radius, &level);
    // The shape is star-shaped round the centre, not convex: fill it as a fan.
    let fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 48);
    for i in 0..n {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        painter.add(Shape::convex_polygon(vec![c, a, b], fill, Stroke::NONE));
    }
    painter.add(Shape::closed_line(pts.clone(), Stroke::new(2.0, accent)));
    for pt in &pts {
        painter.circle_filled(*pt, 2.5, accent);
    }
    let recent: Vec<f32> = skills
        .iter()
        .map(|s| s.recent.unwrap_or(0.0) / 100.0)
        .collect();
    if skills.iter().any(|s| s.recent.is_some()) {
        let rp = spoke_points(c, radius, &recent);
        painter.add(Shape::dashed_line(
            &[rp.as_slice(), &rp[..1]].concat(),
            Stroke::new(1.5, p.text),
            4.0,
            3.0,
        ));
    }
    // Hover: nearest spoke by angle.
    let hover = resp.hover_pos().and_then(|h| {
        let d = h - c;
        if d.length() < 8.0 || d.length() > radius + 50.0 {
            return None;
        }
        let ang = d.y.atan2(d.x);
        (0..n).min_by(|&x, &y| {
            let dx = angle_diff(ang, spoke_angle(x, n));
            let dy = angle_diff(ang, spoke_angle(y, n));
            dx.total_cmp(&dy)
        })
    });
    if let Some(i) = hover {
        let s = &skills[i];
        resp.on_hover_text(format!(
            "{}: {} · {}/{} lessons · recent {}",
            skill_label(&s.skill),
            s.level.label(),
            s.lessons_done,
            s.lessons_total,
            s.recent.map_or("–".into(), |r| format!("{r:.0}"))
        ));
    }
    hover
}

fn angle_diff(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(std::f32::consts::TAU);
    d.min(std::f32::consts::TAU - d)
}

/// Legend row under the chart (what the two shapes mean).
pub(crate) fn legend(ui: &mut Ui, theme: &Theme) {
    let p = theme.p;
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(14.0, 10.0), Sense::hover());
        ui.painter().rect_filled(r, 2.0, theme.deck_a);
        ui.label(
            egui::RichText::new("mastery (rings: bronze, silver, gold)")
                .size(11.0)
                .color(p.text_dim),
        );
        let (r, _) = ui.allocate_exact_size(vec2(18.0, 10.0), Sense::hover());
        ui.painter().add(Shape::dashed_line(
            &[r.left_center(), r.right_center()],
            Stroke::new(1.5, p.text),
            4.0,
            3.0,
        ));
        ui.label(
            egui::RichText::new("recent lesson score (0 to 100)")
                .size(11.0)
                .color(p.text_dim),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Pos2, b: Pos2) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn spokes_start_at_the_top_and_go_clockwise() {
        let c = pos2(100.0, 100.0);
        let pts = spoke_points(c, 50.0, &[1.0, 1.0, 1.0, 1.0]);
        assert!(close(pts[0], pos2(100.0, 50.0)), "{pts:?}");
        assert!(close(pts[1], pos2(150.0, 100.0)));
        assert!(close(pts[2], pos2(100.0, 150.0)));
        assert!(close(pts[3], pos2(50.0, 100.0)));
    }

    #[test]
    fn values_scale_and_clamp() {
        let c = pos2(0.0, 0.0);
        let pts = spoke_points(c, 90.0, &[0.0, 0.5, 2.0, -1.0]);
        assert!(close(pts[0], c));
        assert!(close(pts[1], pos2(45.0, 0.0)));
        assert!(close(pts[2], pos2(0.0, 90.0)), "clamped to the rim");
        assert!(close(pts[3], c), "clamped to the centre");
        assert!(spoke_points(c, 10.0, &[]).is_empty());
    }

    #[test]
    fn levels_sit_on_their_rings() {
        assert_eq!(level_value(Mastery::None), 0.0);
        assert!((level_value(Mastery::Bronze) - 1.0 / 3.0).abs() < 1e-6);
        assert!((level_value(Mastery::Silver) - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(level_value(Mastery::Gold), 1.0);
    }

    #[test]
    fn angle_difference_wraps() {
        let pi = std::f32::consts::PI;
        assert!(angle_diff(pi - 0.1, -pi + 0.1) < 0.21);
        assert!((angle_diff(0.0, pi) - pi).abs() < 1e-5);
    }
}
