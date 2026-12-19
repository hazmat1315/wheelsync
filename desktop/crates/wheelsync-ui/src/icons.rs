//! One consistent icon set, drawn with the painter (1.6 pt strokes, round geometry) so it
//! scales crisply and needs no image assets or emoji fonts.

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};
use std::f32::consts::{PI, TAU};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Search,
    Download,
    Close,
    Settings,
    Headphones,
    Link,
    Loop,
    Music,
    Check,
    Warning,
    Speaker,
    ChevronUp,
    ChevronDown,
    Plus,
    Folder,
}

const W: f32 = 1.6;

/// Draw `icon` centred in `rect` (uses the shorter side).
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let at = |x: f32, y: f32| pos2(c.x + x * s, c.y + y * s);
    let stroke = Stroke::new(W.max(s * 0.09), color);
    match icon {
        Icon::Play => {
            p.add(Shape::convex_polygon(
                vec![at(-0.28, -0.36), at(0.38, 0.0), at(-0.28, 0.36)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            for x in [-0.2, 0.2] {
                p.rect_filled(
                    Rect::from_center_size(at(x, 0.0), vec2(0.18 * s, 0.68 * s)),
                    1.5,
                    color,
                );
            }
        }
        Icon::Search => {
            p.circle_stroke(at(-0.08, -0.08), 0.26 * s, stroke);
            p.line_segment([at(0.12, 0.12), at(0.36, 0.36)], stroke);
        }
        Icon::Download => {
            p.line_segment([at(0.0, -0.38), at(0.0, 0.14)], stroke);
            p.line_segment([at(-0.2, -0.06), at(0.0, 0.14)], stroke);
            p.line_segment([at(0.2, -0.06), at(0.0, 0.14)], stroke);
            p.line_segment([at(-0.34, 0.36), at(0.34, 0.36)], stroke);
        }
        Icon::Close => {
            p.line_segment([at(-0.26, -0.26), at(0.26, 0.26)], stroke);
            p.line_segment([at(0.26, -0.26), at(-0.26, 0.26)], stroke);
        }
        Icon::Settings => {
            // Gear: ring + 8 teeth.
            p.circle_stroke(c, 0.22 * s, stroke);
            for i in 0..8 {
                let a = i as f32 * TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                p.line_segment([c + d * 0.3 * s, c + d * 0.42 * s], stroke);
            }
            p.circle_filled(c, 0.07 * s, color);
        }
        Icon::Headphones => {
            arc(p, c + vec2(0.0, 0.06 * s), 0.32 * s, PI, TAU, stroke);
            for x in [-0.32, 0.32] {
                p.rect_filled(
                    Rect::from_center_size(at(x, 0.18), vec2(0.16 * s, 0.32 * s)),
                    2.0,
                    color,
                );
            }
        }
        Icon::Link => {
            // Two dots joined: a connection.
            p.circle_stroke(at(-0.24, 0.0), 0.13 * s, stroke);
            p.circle_stroke(at(0.24, 0.0), 0.13 * s, stroke);
            p.line_segment([at(-0.1, 0.0), at(0.1, 0.0)], stroke);
        }
        Icon::Loop => {
            arc(p, c, 0.3 * s, -PI * 0.35, PI * 1.45, stroke);
            let tip = c + vec2((-PI * 0.35).cos(), (-PI * 0.35).sin()) * 0.3 * s;
            p.line_segment([tip, tip + vec2(-0.16 * s, -0.04 * s)], stroke);
            p.line_segment([tip, tip + vec2(0.0, 0.16 * s)], stroke);
        }
        Icon::Music => {
            p.line_segment([at(-0.1, 0.24), at(-0.1, -0.34)], stroke);
            p.line_segment([at(-0.1, -0.34), at(0.28, -0.22)], stroke);
            p.line_segment([at(0.28, -0.22), at(0.28, 0.16)], stroke);
            p.circle_filled(at(-0.2, 0.26), 0.12 * s, color);
            p.circle_filled(at(0.18, 0.18), 0.12 * s, color);
        }
        Icon::Check => {
            p.line_segment([at(-0.3, 0.02), at(-0.08, 0.24)], stroke);
            p.line_segment([at(-0.08, 0.24), at(0.32, -0.24)], stroke);
        }
        Icon::Warning => {
            let tri = [at(0.0, -0.36), at(0.38, 0.32), at(-0.38, 0.32)];
            p.add(Shape::closed_line(tri.to_vec(), stroke));
            p.line_segment([at(0.0, -0.1), at(0.0, 0.1)], stroke);
            p.circle_filled(at(0.0, 0.21), 0.04 * s, color);
        }
        Icon::Speaker => {
            p.add(Shape::convex_polygon(
                vec![
                    at(-0.34, -0.12),
                    at(-0.16, -0.12),
                    at(0.06, -0.32),
                    at(0.06, 0.32),
                    at(-0.16, 0.12),
                    at(-0.34, 0.12),
                ],
                color,
                Stroke::NONE,
            ));
            arc(p, at(0.06, 0.0), 0.2 * s, -0.8, 0.8, stroke);
            arc(p, at(0.06, 0.0), 0.34 * s, -0.8, 0.8, stroke);
        }
        Icon::ChevronUp => {
            p.line_segment([at(-0.24, 0.12), at(0.0, -0.12)], stroke);
            p.line_segment([at(0.0, -0.12), at(0.24, 0.12)], stroke);
        }
        Icon::ChevronDown => {
            p.line_segment([at(-0.24, -0.12), at(0.0, 0.12)], stroke);
            p.line_segment([at(0.0, 0.12), at(0.24, -0.12)], stroke);
        }
        Icon::Plus => {
            p.line_segment([at(0.0, -0.3), at(0.0, 0.3)], stroke);
            p.line_segment([at(-0.3, 0.0), at(0.3, 0.0)], stroke);
        }
        Icon::Folder => {
            let pts = vec![
                at(-0.38, -0.26),
                at(-0.1, -0.26),
                at(0.0, -0.16),
                at(0.38, -0.16),
                at(0.38, 0.3),
                at(-0.38, 0.3),
            ];
            p.add(Shape::closed_line(pts, stroke));
        }
    }
}

/// Stroke an arc from angle `a0` to `a1` (radians, y down).
pub fn arc(p: &Painter, c: Pos2, r: f32, a0: f32, a1: f32, stroke: Stroke) {
    const SEGMENTS: usize = 24;
    let pts: Vec<Pos2> = (0..=SEGMENTS)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / SEGMENTS as f32;
            c + Vec2::new(a.cos(), a.sin()) * r
        })
        .collect();
    p.add(Shape::line(pts, stroke));
}
