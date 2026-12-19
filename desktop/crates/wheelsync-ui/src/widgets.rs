//! Small drawing helpers.

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use wheelsync_core::WaveBin;

/// mm:ss.t
pub fn format_time(s: f64) -> String {
    let s = s.max(0.0);
    let m = (s / 60.0).floor() as u64;
    format!("{m}:{:04.1}", s - m as f64 * 60.0)
}

/// Waveform column colour from band energies (red = low, green = mid, blue = high).
pub fn bin_color(b: &WaveBin) -> Color32 {
    let total = (b.low as u32 + b.mid as u32 + b.high as u32).max(1) as f32;
    let lift = |v: u8| (60.0 + 195.0 * (v as f32 / total)) as u8;
    Color32::from_rgb(lift(b.low), lift(b.mid), lift(b.high))
}

/// Draw an overview waveform with playhead, cue/loop markers. Returns the clicked
/// position as a fraction 0..1 of the track, if clicked.
pub fn overview(
    ui: &mut Ui,
    bins: &[WaveBin],
    progress: f64,
    cue: Option<f64>,
    hot_cues: &[f64],
    loop_range: Option<(f64, f64)>,
    height: f32,
) -> Option<f64> {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, Color32::from_gray(18));
    let x_at = |f: f64| rect.left() + (f.clamp(0.0, 1.0) as f32) * rect.width();
    if let Some((a, b)) = loop_range {
        painter.rect_filled(
            Rect::from_x_y_ranges(x_at(a)..=x_at(b).max(x_at(a) + 1.0), rect.y_range()),
            0.0,
            Color32::from_rgba_unmultiplied(80, 200, 80, 50),
        );
    }
    if !bins.is_empty() {
        let n = bins.len();
        let cols = rect.width().max(1.0) as usize;
        let mid_y = rect.center().y;
        for c in 0..cols {
            let lo = c * n / cols;
            let hi = ((c + 1) * n / cols).max(lo + 1).min(n);
            let b = bins[lo..hi]
                .iter()
                .max_by_key(|b| b.peak)
                .copied()
                .unwrap_or_default();
            let h = b.peak as f32 / 255.0 * rect.height() * 0.5;
            let x = rect.left() + c as f32 + 0.5;
            let played = (c as f64 / cols as f64) < progress;
            let mut col = bin_color(&b);
            if played {
                col = col.gamma_multiply(0.45);
            }
            painter.line_segment(
                [Pos2::new(x, mid_y - h), Pos2::new(x, mid_y + h)],
                Stroke::new(1.0, col),
            );
        }
    }
    for hc in hot_cues {
        let x = x_at(*hc);
        painter.line_segment(
            [Pos2::new(x, rect.top()), Pos2::new(x, rect.top() + 8.0)],
            Stroke::new(2.0, Color32::LIGHT_BLUE),
        );
    }
    if let Some(c) = cue {
        let x = x_at(c);
        painter.line_segment(
            [
                Pos2::new(x, rect.bottom() - 8.0),
                Pos2::new(x, rect.bottom()),
            ],
            Stroke::new(2.0, Color32::ORANGE),
        );
    }
    let x = x_at(progress);
    painter.line_segment(
        [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
        Stroke::new(2.0, Color32::WHITE),
    );
    if bins.is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "no track loaded",
            egui::FontId::proportional(13.0),
            Color32::GRAY,
        );
    }
    resp.interact_pointer_pos()
        .filter(|_| resp.clicked())
        .map(|p| ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64)
}

/// Horizontal level meter.
pub fn meter(ui: &mut Ui, level: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 8.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 1.0, Color32::from_gray(30));
    let l = level.clamp(0.0, 1.0);
    let col = if l > 0.95 {
        Color32::RED
    } else if l > 0.7 {
        Color32::YELLOW
    } else {
        Color32::GREEN
    };
    p.rect_filled(
        Rect::from_min_size(rect.min, Vec2::new(rect.width() * l, rect.height())),
        1.0,
        col,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_formatting() {
        assert_eq!(format_time(0.0), "0:00.0");
        assert_eq!(format_time(61.25), "1:01.2");
        assert_eq!(format_time(-3.0), "0:00.0");
        assert_eq!(format_time(600.0), "10:00.0");
    }

    #[test]
    fn colours_follow_bands() {
        let bass = bin_color(&WaveBin {
            peak: 255,
            low: 255,
            mid: 0,
            high: 0,
        });
        assert!(bass.r() > bass.g() && bass.r() > bass.b());
        let air = bin_color(&WaveBin {
            peak: 255,
            low: 0,
            mid: 0,
            high: 200,
        });
        assert!(air.b() > air.r());
    }
}
