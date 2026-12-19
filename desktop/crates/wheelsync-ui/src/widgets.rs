//! Drawn controls: pads, knobs, faders, platter, waveforms, meters, progress bars.
//! Every colour comes from the [`Theme`]; every control has disabled/hover/active states.

use crate::icons::{self, Icon};
use crate::theme::{Theme, mix, radius};
use crate::waveform::{self, Ballistics, BeatLine, Column, WaveLevels};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, Mesh, Pos2, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Ui, Vec2, Widget, pos2, vec2,
};
use std::f32::consts::{PI, TAU};
use std::ops::RangeInclusive;
use wheelsync_core::WaveBin;

// ---------------------------------------------------------------- formatting

/// `m:ss.t`
pub fn format_time(s: f64) -> String {
    let tenths = (s.max(0.0) * 10.0).floor() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// `m:ss`, or a dash when unknown.
pub fn format_duration_ms(ms: u32) -> String {
    if ms == 0 {
        return "–".into();
    }
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Unix seconds → `YYYY-MM-DD` (UTC).
pub fn format_date(unix_s: i64) -> String {
    // Howard Hinnant's days-to-civil.
    let z = unix_s.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `1.4 MB/s`, `820 KB/s`.
pub fn format_speed(bytes_per_s: f64) -> String {
    if bytes_per_s >= 1_000_000.0 {
        format!("{:.1} MB/s", bytes_per_s / 1_000_000.0)
    } else {
        format!("{:.0} KB/s", (bytes_per_s / 1000.0).max(0.0))
    }
}

// ---------------------------------------------------------------- pad button

/// A rectangular button: text and/or icon, optional "on" (latched) state in an accent
/// colour, `solid` for the primary action (filled accent when on).
pub struct Pad<'a> {
    theme: &'a Theme,
    label: Option<&'a str>,
    icon: Option<Icon>,
    size: Vec2,
    accent: Color32,
    on: bool,
    solid: bool,
    enabled: bool,
    font_size: f32,
}

impl<'a> Pad<'a> {
    pub fn new(theme: &'a Theme, label: &'a str) -> Self {
        Pad {
            theme,
            label: Some(label),
            icon: None,
            size: vec2(56.0, 30.0),
            accent: theme.p.text,
            on: false,
            solid: false,
            enabled: true,
            font_size: 12.0,
        }
    }

    pub fn icon(theme: &'a Theme, icon: Icon) -> Self {
        Pad {
            label: None,
            icon: Some(icon),
            ..Pad::new(theme, "")
        }
    }

    pub fn with_icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.size = vec2(w, h);
        self
    }
    pub fn accent(mut self, c: Color32) -> Self {
        self.accent = c;
        self
    }
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    pub fn solid(mut self, solid: bool) -> Self {
        self.solid = solid;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn font_size(mut self, s: f32) -> Self {
        self.font_size = s;
        self
    }
}

impl Widget for Pad<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = &self.theme.p;
        let sense = if self.enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, resp) = ui.allocate_exact_size(self.size, sense);
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        let pressed = self.enabled && resp.is_pointer_button_down_on();
        let hovered = self.enabled && resp.hovered();
        let (mut fill, mut fg, mut stroke) = (p.control, p.text, Stroke::NONE);
        if hovered {
            fill = p.control_hover;
        }
        if pressed {
            fill = p.control_active;
        }
        if self.on {
            if self.solid {
                fill = if pressed {
                    mix(self.accent, p.bg, 0.25)
                } else if hovered {
                    mix(self.accent, Color32::WHITE, 0.12)
                } else {
                    self.accent
                };
                fg = self.theme.on_accent();
            } else {
                fill = mix(fill, self.accent, 0.18);
                fg = self.accent;
                stroke = Stroke::new(1.0, self.accent.gamma_multiply(0.8));
            }
        }
        if !self.enabled {
            fill = mix(p.control, p.panel, 0.55);
            fg = p.text_faint;
            stroke = Stroke::NONE;
        }
        let painter = ui.painter();
        let r = CornerRadius::same(radius::MEDIUM);
        if self.on && !self.solid && self.enabled {
            // Soft glow behind a latched pad.
            painter.rect_filled(rect.expand(2.0), r, self.accent.gamma_multiply(0.12));
        }
        painter.rect_filled(rect, r, fill);
        if stroke.width > 0.0 {
            painter.rect_stroke(rect, r, stroke, StrokeKind::Inside);
        }
        let font = Theme::strong(self.font_size);
        match (self.icon, self.label.filter(|l| !l.is_empty())) {
            (Some(icon), None) => {
                let s = (rect.height() * 0.5).min(18.0);
                icons::paint(
                    painter,
                    Rect::from_center_size(rect.center(), vec2(s, s)),
                    icon,
                    fg,
                );
            }
            (Some(icon), Some(label)) => {
                let galley = painter.layout_no_wrap(label.to_owned(), font, fg);
                let s = (rect.height() * 0.45).min(16.0);
                let total = s + 6.0 + galley.size().x;
                let left = rect.center().x - total / 2.0;
                icons::paint(
                    painter,
                    Rect::from_center_size(pos2(left + s / 2.0, rect.center().y), vec2(s, s)),
                    icon,
                    fg,
                );
                painter.galley(
                    pos2(left + s + 6.0, rect.center().y - galley.size().y / 2.0),
                    galley,
                    fg,
                );
            }
            (None, Some(label)) => {
                painter.text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
            }
            (None, None) => {}
        }
        if self.enabled {
            resp.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            resp
        }
    }
}

/// Small borderless icon button (toolbar style).
pub fn icon_button(ui: &mut Ui, theme: &Theme, icon: Icon, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let p = &theme.p;
    let fg = if resp.hovered() { p.text } else { p.text_dim };
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius::MEDIUM), p.control_hover);
    }
    let s = size * 0.55;
    icons::paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), vec2(s, s)),
        icon,
        fg,
    );
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Upper-case section caption in the faint text colour.
pub fn caption(ui: &mut Ui, theme: &Theme, text: &str) -> Response {
    ui.label(
        egui::RichText::new(text)
            .font(Theme::caption())
            .color(theme.p.text_faint)
            .extra_letter_spacing(0.8),
    )
}

/// Rounded pill with a tinted background, e.g. `✓ found`.
pub fn badge(
    ui: &mut Ui,
    theme: &Theme,
    icon: Option<Icon>,
    text: &str,
    color: Color32,
) -> Response {
    let font = Theme::strong(11.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let icon_w = if icon.is_some() { 14.0 } else { 0.0 };
    let size = vec2(galley.size().x + icon_w + 16.0, 20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(10),
        mix(theme.p.panel, color, 0.16),
    );
    let mut x = rect.left() + 8.0;
    if let Some(i) = icon {
        icons::paint(
            painter,
            Rect::from_center_size(pos2(x + 5.0, rect.center().y), vec2(11.0, 11.0)),
            i,
            color,
        );
        x += icon_w;
    }
    painter.galley(
        pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    resp
}

/// Thin progress bar.
pub fn progress_bar(ui: &mut Ui, theme: &Theme, fraction: f32, size: Vec2, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    let r = CornerRadius::same((size.y / 2.0) as u8);
    painter.rect_filled(rect, r, theme.p.well);
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        let fill = Rect::from_min_size(rect.min, vec2(rect.width() * f, rect.height()));
        painter.rect_filled(fill, r, color);
    }
}

/// Segmented control: one of `options`, returns true when the selection changed.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    theme: &Theme,
    value: &mut T,
    options: &[(T, &str)],
    item_width: f32,
) -> bool {
    let p = &theme.p;
    let h = 24.0;
    let (rect, _) = ui.allocate_exact_size(
        vec2(item_width * options.len() as f32 + 4.0, h + 4.0),
        Sense::hover(),
    );
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius::MEDIUM + 1), p.well);
    let mut changed = false;
    for (i, (opt, label)) in options.iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(rect.left() + 2.0 + i as f32 * item_width, rect.top() + 2.0),
            vec2(item_width, h),
        );
        let resp = ui
            .interact(r, ui.scope_id().with(("seg", *label)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let selected = *value == *opt;
        let fill = if selected {
            p.control_active
        } else if resp.hovered() {
            p.control
        } else {
            Color32::TRANSPARENT
        };
        ui.painter()
            .rect_filled(r, CornerRadius::same(radius::SMALL + 1), fill);
        let fg = if selected { p.text } else { p.text_dim };
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *label,
            Theme::strong(11.5),
            fg,
        );
        if resp.clicked() && !selected {
            *value = *opt;
            changed = true;
        }
    }
    changed
}

// ---------------------------------------------------------------- knob

/// Rotary knob: drag up/down to turn, double-click to reset to `default`. The arc is drawn
/// from the default (centre for bipolar controls) to the value.
pub struct Knob<'a> {
    theme: &'a Theme,
    value: &'a mut f32,
    range: RangeInclusive<f32>,
    default: f32,
    label: &'a str,
    value_text: String,
    accent: Color32,
    diameter: f32,
}

impl<'a> Knob<'a> {
    pub fn new(
        theme: &'a Theme,
        value: &'a mut f32,
        range: RangeInclusive<f32>,
        default: f32,
        label: &'a str,
    ) -> Self {
        Knob {
            theme,
            value,
            range,
            default,
            label,
            value_text: String::new(),
            accent: theme.p.text,
            diameter: 34.0,
        }
    }
    pub fn value_text(mut self, t: String) -> Self {
        self.value_text = t;
        self
    }
    pub fn accent(mut self, c: Color32) -> Self {
        self.accent = c;
        self
    }
    pub fn diameter(mut self, d: f32) -> Self {
        self.diameter = d;
        self
    }
}

/// Knob sweep: 270°, from 135° (lower left) clockwise to 405° (lower right).
const KNOB_START: f32 = PI * 0.75;
const KNOB_SWEEP: f32 = PI * 1.5;

impl Widget for Knob<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = &self.theme.p;
        let d = self.diameter;
        let w = (d + 18.0).max(48.0);
        let (rect, mut resp) = ui.allocate_exact_size(vec2(w, d + 30.0), Sense::click_and_drag());
        let (lo, hi) = (*self.range.start(), *self.range.end());
        let span = hi - lo;
        if resp.dragged() {
            let fine = if ui.input(|i| i.modifiers.shift) {
                0.2
            } else {
                1.0
            };
            let delta = -resp.drag_delta().y / 160.0 * span * fine;
            *self.value = (*self.value + delta).clamp(lo, hi);
            resp.mark_changed();
        }
        if resp.double_clicked() {
            *self.value = self.default;
            resp.mark_changed();
        }
        let painter = ui.painter();
        painter.text(
            pos2(rect.center().x, rect.top()),
            Align2::CENTER_TOP,
            self.label,
            Theme::caption(),
            p.text_faint,
        );
        let c = pos2(rect.center().x, rect.top() + 13.0 + d / 2.0);
        let r = d / 2.0;
        let t = |v: f32| ((v - lo) / span).clamp(0.0, 1.0);
        let angle = |v: f32| KNOB_START + KNOB_SWEEP * t(v);
        let active = resp.hovered() || resp.dragged();
        // Body.
        painter.circle_filled(c, r - 4.0, if active { p.control_hover } else { p.control });
        // Track and value arc.
        icons::arc(
            painter,
            c,
            r,
            KNOB_START,
            KNOB_START + KNOB_SWEEP,
            Stroke::new(3.0, p.well),
        );
        let (a0, a1) = (angle(self.default), angle(*self.value));
        if (a1 - a0).abs() > 0.01 {
            icons::arc(
                painter,
                c,
                r,
                a0.min(a1),
                a0.max(a1),
                Stroke::new(3.0, self.accent),
            );
        }
        // Pointer.
        let dir = vec2(a1.cos(), a1.sin());
        painter.line_segment(
            [c + dir * (r * 0.2), c + dir * (r - 6.0)],
            Stroke::new(2.0, p.text),
        );
        let value_color = if (*self.value - self.default).abs() > span * 0.004 {
            p.text_dim
        } else {
            p.text_faint
        };
        painter.text(
            pos2(rect.center().x, rect.bottom()),
            Align2::CENTER_BOTTOM,
            &self.value_text,
            Theme::mono(10.5),
            value_color,
        );
        resp.on_hover_cursor(CursorIcon::ResizeVertical)
            .on_hover_text("drag to turn · shift for fine · double-click to reset")
    }
}

// ---------------------------------------------------------------- faders

/// Vertical fader with tick marks. `reversed`: the top is the low end (pitch faders: up =
/// slower). Drag the handle (relative, never jumps); double-click resets to `default`.
pub struct VFader<'a> {
    theme: &'a Theme,
    value: &'a mut f32,
    range: RangeInclusive<f32>,
    default: f32,
    ticks: usize,
    reversed: bool,
    centre_detent: bool,
    accent: Color32,
    size: Vec2,
}

impl<'a> VFader<'a> {
    pub fn new(
        theme: &'a Theme,
        value: &'a mut f32,
        range: RangeInclusive<f32>,
        default: f32,
    ) -> Self {
        VFader {
            theme,
            value,
            range,
            default,
            ticks: 11,
            reversed: false,
            centre_detent: false,
            accent: theme.p.text,
            size: vec2(44.0, 160.0),
        }
    }
    pub fn ticks(mut self, n: usize) -> Self {
        self.ticks = n;
        self
    }
    pub fn reversed(mut self, r: bool) -> Self {
        self.reversed = r;
        self
    }
    pub fn centre_detent(mut self, c: bool) -> Self {
        self.centre_detent = c;
        self
    }
    pub fn accent(mut self, c: Color32) -> Self {
        self.accent = c;
        self
    }
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.size = vec2(w, h);
        self
    }
}

const HANDLE_H: f32 = 16.0;

impl Widget for VFader<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let p = &self.theme.p;
        let (rect, mut resp) = ui.allocate_exact_size(self.size, Sense::click_and_drag());
        let (lo, hi) = (*self.range.start(), *self.range.end());
        let span = hi - lo;
        let travel = (rect.height() - HANDLE_H).max(1.0);
        let sign = if self.reversed { 1.0 } else { -1.0 };
        if resp.dragged() {
            let fine = if ui.input(|i| i.modifiers.shift) {
                0.2
            } else {
                1.0
            };
            *self.value =
                (*self.value + sign * resp.drag_delta().y / travel * span * fine).clamp(lo, hi);
            resp.mark_changed();
        }
        if resp.double_clicked() {
            *self.value = self.default;
            resp.mark_changed();
        }
        let painter = ui.painter();
        let x = rect.center().x;
        let top = rect.top() + HANDLE_H / 2.0;
        let t = ((*self.value - lo) / span).clamp(0.0, 1.0);
        let t_screen = if self.reversed { t } else { 1.0 - t };
        let y_of = |ts: f32| top + ts * travel;
        // Ticks.
        for i in 0..self.ticks.max(2) {
            let f = i as f32 / (self.ticks.max(2) - 1) as f32;
            let y = y_of(f);
            let major =
                i == 0 || i + 1 == self.ticks || (self.centre_detent && (f - 0.5).abs() < 1e-3);
            let len = if major { 9.0 } else { 5.0 };
            let col = if major { p.text_faint } else { p.border };
            painter.hline(rect.left()..=rect.left() + len, y, Stroke::new(1.0, col));
            painter.hline(rect.right() - len..=rect.right(), y, Stroke::new(1.0, col));
        }
        // Slot.
        let slot = Rect::from_center_size(pos2(x, rect.center().y), vec2(4.0, travel));
        painter.rect_filled(slot, CornerRadius::same(2), p.well);
        // Filled part: from the bottom, or from the centre for bipolar faders.
        let anchor = if self.centre_detent {
            0.5
        } else if self.reversed {
            0.0
        } else {
            1.0
        };
        let (ya, yb) = (y_of(anchor), y_of(t_screen));
        if (ya - yb).abs() > 0.5 {
            let fill = Rect::from_x_y_ranges(x - 2.0..=x + 2.0, ya.min(yb)..=ya.max(yb));
            painter.rect_filled(fill, CornerRadius::same(2), self.accent.gamma_multiply(0.7));
        }
        // Handle.
        let active = resp.hovered() || resp.dragged();
        let handle =
            Rect::from_center_size(pos2(x, y_of(t_screen)), vec2(rect.width() - 14.0, HANDLE_H));
        painter.rect_filled(
            handle.translate(vec2(0.0, 2.0)),
            CornerRadius::same(3),
            Color32::from_black_alpha(90),
        );
        painter.rect_filled(
            handle,
            CornerRadius::same(3),
            if active {
                p.control_active
            } else {
                p.control_hover
            },
        );
        painter.hline(
            handle.left() + 4.0..=handle.right() - 4.0,
            handle.center().y,
            Stroke::new(2.0, self.accent),
        );
        resp.on_hover_cursor(CursorIcon::ResizeVertical)
    }
}

#[allow(clippy::too_many_arguments)]
/// Horizontal fader (crossfader): `value` in `range`, centre tick, double-click resets.
pub fn hfader(
    ui: &mut Ui,
    theme: &Theme,
    value: &mut f32,
    range: RangeInclusive<f32>,
    default: f32,
    size: Vec2,
    left_accent: Color32,
    right_accent: Color32,
) -> Response {
    let p = &theme.p;
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let (lo, hi) = (*range.start(), *range.end());
    let span = hi - lo;
    let handle_w = 22.0;
    let travel = (rect.width() - handle_w).max(1.0);
    if resp.dragged() {
        *value = (*value + resp.drag_delta().x / travel * span).clamp(lo, hi);
        resp.mark_changed();
    }
    if resp.double_clicked() {
        *value = default;
        resp.mark_changed();
    }
    let painter = ui.painter();
    let left = rect.left() + handle_w / 2.0;
    let x_of = |v: f32| left + ((v - lo) / span).clamp(0.0, 1.0) * travel;
    let y = rect.center().y;
    for i in 0..=10 {
        let x = left + travel * i as f32 / 10.0;
        let major = i == 0 || i == 5 || i == 10;
        let len = if major { 8.0 } else { 4.0 };
        let col = if major { p.text_faint } else { p.border };
        painter.vline(x, rect.top()..=rect.top() + len, Stroke::new(1.0, col));
        painter.vline(
            x,
            rect.bottom() - len..=rect.bottom(),
            Stroke::new(1.0, col),
        );
    }
    let slot = Rect::from_center_size(pos2(rect.center().x, y), vec2(travel, 4.0));
    painter.rect_filled(slot, CornerRadius::same(2), p.well);
    // Tint each half with its deck colour, so the direction reads at a glance.
    painter.hline(
        left..=left + travel * 0.12,
        y,
        Stroke::new(2.0, left_accent.gamma_multiply(0.6)),
    );
    painter.hline(
        left + travel * 0.88..=left + travel,
        y,
        Stroke::new(2.0, right_accent.gamma_multiply(0.6)),
    );
    let active = resp.hovered() || resp.dragged();
    let handle = Rect::from_center_size(pos2(x_of(*value), y), vec2(handle_w, rect.height() - 8.0));
    painter.rect_filled(
        handle.translate(vec2(0.0, 2.0)),
        CornerRadius::same(3),
        Color32::from_black_alpha(90),
    );
    painter.rect_filled(
        handle,
        CornerRadius::same(3),
        if active {
            p.control_active
        } else {
            p.control_hover
        },
    );
    painter.vline(
        handle.center().x,
        handle.top() + 4.0..=handle.bottom() - 4.0,
        Stroke::new(2.0, p.text),
    );
    resp.on_hover_cursor(CursorIcon::ResizeHorizontal)
}

// ---------------------------------------------------------------- meters

/// Vertical segmented level meter on a dB scale with a peak-hold segment.
pub fn vu_meter(ui: &mut Ui, theme: &Theme, m: &Ballistics, size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    paint_vu(ui.painter(), theme, m, rect);
}

pub fn paint_vu(painter: &egui::Painter, theme: &Theme, m: &Ballistics, rect: Rect) {
    const SEGMENTS: usize = 18;
    let p = &theme.p;
    painter.rect_filled(rect, CornerRadius::same(2), p.well);
    let inner = rect.shrink(2.0);
    let gap = 1.5;
    let seg_h = (inner.height() - gap * (SEGMENTS - 1) as f32) / SEGMENTS as f32;
    let lit = (waveform::meter_position(m.level) * SEGMENTS as f32).round() as usize;
    let peak = (waveform::meter_position(m.peak) * SEGMENTS as f32).ceil() as usize;
    let mut mesh = Mesh::default();
    for i in 0..SEGMENTS {
        let frac = (i + 1) as f32 / SEGMENTS as f32;
        let on_col = if frac > 0.94 {
            p.danger
        } else if frac > 0.78 {
            p.warning
        } else {
            p.success
        };
        let on = i < lit || (peak > 0 && i + 1 == peak);
        let col = if on {
            on_col
        } else {
            mix(p.well, on_col, 0.12)
        };
        let y1 = inner.bottom() - i as f32 * (seg_h + gap);
        mesh.add_colored_rect(Rect::from_x_y_ranges(inner.x_range(), y1 - seg_h..=y1), col);
    }
    painter.add(Shape::mesh(mesh));
}

// ---------------------------------------------------------------- waveforms

/// Colour of one waveform column: the deck accent, lifted towards white by high-band
/// energy for texture.
fn wave_colour(theme: &Theme, accent: Color32, b: &WaveBin) -> Color32 {
    let total = (b.low as u32 + b.mid as u32 + b.high as u32).max(1) as f32;
    let air = (b.high as f32 + 0.5 * b.mid as f32) / total;
    mix(accent, theme.p.text, 0.04 + 0.3 * air)
}

/// Markers drawn on both waveforms.
pub struct Markers<'a> {
    pub cue_s: Option<f64>,
    pub hot_cues: &'a [Option<f64>],
    pub loop_s: Option<(f64, f64)>,
}

/// Paint `cols` as vertical min→max lines, one per `col_w`, centred on `rect`'s middle.
/// Columns left of `played_x` use `played`; the rest are coloured per bin.
fn paint_columns(
    painter: &egui::Painter,
    rect: Rect,
    cols: &[Column],
    played_x: f32,
    played: Color32,
    colour: impl Fn(&WaveBin) -> Color32,
) {
    if cols.is_empty() {
        return;
    }
    let col_w = rect.width() / cols.len() as f32;
    let mid = painter.round_to_pixel_center(rect.center().y);
    let half = rect.height() * 0.5 - 1.0;
    // One physical pixel: the thinnest line that is still drawn crisply.
    let px = 1.0 / painter.pixels_per_point();
    let mut mesh = Mesh::default();
    for (c, col) in cols.iter().enumerate() {
        if col.is_silent() {
            continue;
        }
        let x = rect.left() + c as f32 * col_w;
        let top = mid - (col.max * half).max(px);
        let bottom = mid - (col.min * half).min(-px);
        let fill = if x + col_w <= played_x {
            played
        } else {
            colour(&col.bin)
        };
        mesh.add_colored_rect(Rect::from_x_y_ranges(x..=x + col_w, top..=bottom), fill);
    }
    painter.add(Shape::mesh(mesh));
}

/// Whole-track overview. Played part in the dimmed accent. Returns the clicked/dragged-to
/// position as a fraction of the track.
#[allow(clippy::too_many_arguments)]
pub fn overview(
    ui: &mut Ui,
    theme: &Theme,
    accent: Color32,
    bins: &[WaveBin],
    levels: &WaveLevels,
    scratch: &mut Vec<Column>,
    duration_s: f64,
    position_s: f64,
    markers: &Markers,
    height: f32,
) -> Option<f64> {
    let p = &theme.p;
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(radius::SMALL), p.well);
    let dur = duration_s.max(1e-9);
    let x_at = |t: f64| rect.left() + ((t / dur).clamp(0.0, 1.0) as f32) * rect.width();
    if let Some((a, b)) = markers.loop_s {
        painter.rect_filled(
            Rect::from_x_y_ranges(x_at(a)..=x_at(b).max(x_at(a) + 1.0), rect.y_range()),
            0.0,
            accent.gamma_multiply(0.18),
        );
    }
    // One column per physical pixel.
    let cols = (rect.width() * ui.pixels_per_point()).max(1.0) as usize;
    if bins.is_empty() {
        painter.hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.border));
    } else {
        waveform::columns(bins, 0.0..bins.len() as f64, cols, levels, scratch);
        paint_columns(
            &painter,
            rect.shrink2(vec2(0.0, 1.0)),
            scratch,
            x_at(position_s),
            mix(accent, p.well, 0.68),
            |b| wave_colour(theme, accent, b),
        );
    }
    // Hot cues: small numbered flags on top.
    for (n, hc) in markers.hot_cues.iter().enumerate() {
        if let Some(t) = hc {
            let x = x_at(*t);
            painter.vline(
                x,
                rect.top()..=rect.bottom(),
                Stroke::new(1.0, p.text.gamma_multiply(0.35)),
            );
            let flag = Rect::from_min_size(pos2(x, rect.top()), vec2(10.0, 10.0));
            painter.rect_filled(flag, CornerRadius::same(2), p.text_dim);
            painter.text(
                flag.center(),
                Align2::CENTER_CENTER,
                n_label(n),
                Theme::strong(8.0),
                p.bg,
            );
        }
    }
    if let Some(c) = markers.cue_s {
        let x = x_at(c);
        painter.add(Shape::convex_polygon(
            vec![
                pos2(x, rect.bottom() - 7.0),
                pos2(x + 5.0, rect.bottom()),
                pos2(x - 5.0, rect.bottom()),
            ],
            p.warning,
            Stroke::NONE,
        ));
    }
    if !bins.is_empty() {
        let x = x_at(position_s);
        painter.vline(x, rect.y_range(), Stroke::new(2.0, p.text));
    }
    let hit = (resp.clicked() || resp.dragged())
        .then(|| resp.interact_pointer_pos())
        .flatten();
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let _ = resp;
    hit.map(|pos| ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64)
}

fn n_label(n: usize) -> &'static str {
    ["1", "2", "3", "4", "5", "6", "7", "8"]
        .get(n)
        .copied()
        .unwrap_or("·")
}

/// What one lane of the main (scrolling) waveform shows.
pub struct Lane<'a> {
    pub label: &'a str,
    pub accent: Color32,
    pub bins: &'a [WaveBin],
    pub levels: &'a WaveLevels,
    pub samples_per_bin: u32,
    pub sample_rate: u32,
    pub position_s: f64,
    /// Track seconds across the lane. The main view passes `ZOOM_WINDOW_S × tempo` so
    /// that both lanes share one real-time scale and synced beat grids line up.
    pub window_s: f64,
    /// (bpm, beat offset) of the track's grid.
    pub grid: (Option<f32>, f64),
    pub markers: Markers<'a>,
}

/// One deck's lane of the main waveform, drawn into `rect`: scrolling waveform centred on
/// the playhead, beat grid, cues and loop, accent stripe and deck letter on the left.
pub fn wave_lane(
    painter: &egui::Painter,
    rect: Rect,
    theme: &Theme,
    lane: &Lane,
    scratch: &mut Vec<Column>,
) {
    let p = &theme.p;
    let accent = lane.accent;
    let painter = painter.with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, p.well);
    let window = lane.window_s.max(1e-3);
    let position_s = lane.position_s;
    let (t0, t1) = (position_s - window / 2.0, position_s + window / 2.0);
    let x_at = |t: f64| rect.left() + ((t - t0) / window) as f32 * rect.width();
    let centre_x = painter.round_to_pixel_center(rect.center().x);
    let markers = &lane.markers;
    // Accent stripe + deck letter (as on the iPad).
    let stripe = Rect::from_min_size(rect.min, vec2(3.0, rect.height()));
    if lane.bins.is_empty() {
        painter.hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.border));
        painter.text(
            rect.center() + vec2(0.0, -10.0),
            Align2::CENTER_CENTER,
            format!("Deck {} · load a track from the library", lane.label),
            Theme::body(12.0),
            p.text_faint,
        );
        painter.rect_filled(stripe, 0.0, accent.gamma_multiply(0.5));
        return;
    }
    if let Some((a, b)) = markers.loop_s {
        painter.rect_filled(
            Rect::from_x_y_ranges(x_at(a)..=x_at(b), rect.y_range()),
            0.0,
            accent.gamma_multiply(0.16),
        );
    }
    // One column per physical pixel: crisp lines, no shimmer from resampling.
    let cols = (rect.width() * painter.pixels_per_point()).max(1.0) as usize;
    let range = waveform::zoom_bins(position_s, window, lane.samples_per_bin, lane.sample_rate);
    waveform::columns(lane.bins, range, cols, lane.levels, scratch);
    paint_columns(
        &painter,
        rect.shrink2(vec2(0.0, 2.0)),
        scratch,
        centre_x,
        mix(accent, p.well, 0.62),
        |b| wave_colour(theme, accent, b),
    );
    // Beat grid over the waveform: bars bright and full height, beats as ticks + faint
    // lines so the grid reads without hiding the waveform.
    let (bpm, offset) = lane.grid;
    let tick = (rect.height() * 0.12).max(4.0);
    for BeatLine { time_s, downbeat } in waveform::beat_lines(bpm, offset, t0, t1) {
        let x = painter.round_to_pixel_center(x_at(time_s));
        if downbeat {
            painter.vline(
                x,
                rect.y_range(),
                Stroke::new(1.5, p.text.gamma_multiply(0.75)),
            );
        } else {
            painter.vline(
                x,
                rect.y_range(),
                Stroke::new(1.0, p.text.gamma_multiply(0.12)),
            );
            let s = Stroke::new(1.0, p.text.gamma_multiply(0.5));
            painter.vline(x, rect.top()..=rect.top() + tick, s);
            painter.vline(x, rect.bottom() - tick..=rect.bottom(), s);
        }
    }
    if let Some((a, b)) = markers.loop_s {
        for t in [a, b] {
            painter.vline(x_at(t), rect.y_range(), Stroke::new(1.5, accent));
        }
    }
    for (n, hc) in markers.hot_cues.iter().enumerate() {
        if let Some(t) = hc.filter(|t| (t0..t1).contains(t)) {
            let x = x_at(t);
            painter.vline(x, rect.y_range(), Stroke::new(1.5, p.text_dim));
            let flag = Rect::from_min_size(pos2(x, rect.top()), vec2(12.0, 12.0));
            painter.rect_filled(flag, CornerRadius::same(2), p.text_dim);
            painter.text(
                flag.center(),
                Align2::CENTER_CENTER,
                n_label(n),
                Theme::strong(9.0),
                p.bg,
            );
        }
    }
    if let Some(c) = markers.cue_s.filter(|t| (t0..t1).contains(t)) {
        let x = x_at(c);
        painter.vline(x, rect.y_range(), Stroke::new(1.5, p.warning));
    }
    painter.rect_filled(stripe, 0.0, accent);
    let badge = Rect::from_min_size(rect.min + vec2(7.0, 5.0), vec2(16.0, 16.0));
    painter.rect_filled(
        badge,
        CornerRadius::same(radius::SMALL),
        p.well.gamma_multiply(0.85),
    );
    painter.text(
        badge.center(),
        Align2::CENTER_CENTER,
        lane.label,
        Theme::strong(11.0),
        accent,
    );
}

// ---------------------------------------------------------------- platter

/// What the user did with the platter this frame.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct PlatterInput {
    /// Pressed (touch) this frame.
    pub touched: bool,
    /// Released this frame.
    pub released: bool,
    /// Rotation dragged this frame, in turns (positive = clockwise = forward).
    pub delta_turns: f32,
    /// The drag began on the outer ring (pitch bend) rather than the record (scratch).
    pub on_ring: bool,
}

/// Jog platter: rotates with playback, accent progress ring, draggable. The record surface
/// scratches; the outer ring bends.
#[allow(clippy::too_many_arguments)]
pub fn platter(
    ui: &mut Ui,
    theme: &Theme,
    accent: Color32,
    diameter: f32,
    position_s: f64,
    progress: f32,
    loaded: bool,
    playing: bool,
    centre_text: (&str, &str),
) -> PlatterInput {
    let p = &theme.p;
    let (rect, resp) = ui.allocate_exact_size(vec2(diameter, diameter), Sense::drag());
    let painter = ui.painter();
    let c = rect.center();
    let r = diameter / 2.0;
    let ring_w = (r * 0.12).max(8.0);
    let record_r = r - ring_w - 3.0;
    let mut out = PlatterInput::default();

    // Interaction.
    let id = resp.id;
    if resp.drag_started() {
        out.touched = true;
        let on_ring = resp
            .interact_pointer_pos()
            .is_some_and(|pos| (pos - c).length() > record_r);
        ui.data_mut(|d| d.insert_temp(id, on_ring));
    }
    if let Some(on_ring) = ui.data(|d| d.get_temp::<bool>(id)) {
        out.on_ring = on_ring;
    }
    if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let prev = pos - resp.drag_delta();
        let turn = |q: Pos2| {
            let v = q - c;
            (v.y.atan2(v.x) / TAU).rem_euclid(1.0)
        };
        if (prev - c).length() > 4.0 && (pos - c).length() > 4.0 {
            out.delta_turns = waveform::turn_delta(turn(prev), turn(pos));
        }
    }
    if resp.drag_stopped() {
        out.released = true;
    }
    let touching = resp.dragged();

    // Outer ring (bend zone) with track progress in the accent.
    painter.circle_filled(c, r, p.raised);
    painter.circle_stroke(c, r - ring_w / 2.0, Stroke::new(ring_w, p.control));
    if loaded && progress > 0.0 {
        let a0 = -PI / 2.0;
        icons::arc(
            painter,
            c,
            r - ring_w / 2.0,
            a0,
            a0 + TAU * progress.clamp(0.0, 1.0),
            Stroke::new(ring_w * 0.45, accent.gamma_multiply(0.85)),
        );
    }
    // Record.
    painter.circle_filled(c, record_r, p.well);
    for k in 1..=5 {
        let gr = record_r * (0.45 + 0.1 * k as f32);
        painter.circle_stroke(c, gr, Stroke::new(1.0, Color32::from_white_alpha(7)));
    }
    if touching && !out.on_ring {
        painter.circle_stroke(
            c,
            record_r - 1.0,
            Stroke::new(2.0, accent.gamma_multiply(0.6)),
        );
    }
    // Rotating marker.
    let angle = waveform::platter_turns(position_s) * TAU - PI / 2.0;
    let dir = vec2(angle.cos(), angle.sin());
    let marker_col = if loaded { accent } else { p.text_faint };
    painter.line_segment(
        [c + dir * record_r * 0.42, c + dir * (record_r - 3.0)],
        Stroke::new(3.0, marker_col),
    );
    // Centre label.
    let label_r = record_r * 0.38;
    painter.circle_filled(c, label_r, p.panel);
    painter.circle_stroke(
        c,
        label_r,
        Stroke::new(1.5, if playing { accent } else { p.border }),
    );
    let (big, small) = centre_text;
    painter.text(
        c - vec2(0.0, label_r * 0.12),
        Align2::CENTER_CENTER,
        big,
        Theme::mono((label_r * 0.42).clamp(12.0, 22.0)),
        if loaded { p.text } else { p.text_faint },
    );
    painter.text(
        c + vec2(0.0, label_r * 0.42),
        Align2::CENTER_CENTER,
        small,
        Theme::strong((label_r * 0.2).clamp(9.0, 11.0)),
        p.text_dim,
    );
    if loaded {
        resp.on_hover_cursor(if touching {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        })
        .on_hover_text("drag the record to scratch · drag the outer ring to nudge");
    }
    out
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
        assert_eq!(format_duration_ms(0), "–");
        assert_eq!(format_duration_ms(185_400), "3:05");
    }

    #[test]
    fn dates_and_speeds() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(951_782_400), "2000-02-29");
        assert_eq!(format_date(1_797_638_400), "2026-12-19");
        assert_eq!(format_date(-86_400), "1969-12-31");
        assert_eq!(format_speed(1_450_000.0), "1.4 MB/s");
        assert_eq!(format_speed(820_000.0), "820 KB/s");
    }
}
