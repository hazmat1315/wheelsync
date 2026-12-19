//! The one place that defines how the app looks: palette, deck accents, spacing scale,
//! fonts and text styles, and egui's widget visuals (rounding, hover/active states).
//!
//! Views never hard-code colours; they ask the [`Theme`] (`theme.deck(DeckId::A)`,
//! `theme.p.text_dim`, …).
//!
//! Font: Inter (SIL Open Font License 1.1, see `assets/fonts/Inter-OFL.txt`), with egui's
//! bundled fonts as fallback for symbols; numeric readouts use egui's monospace font so
//! digits don't jitter.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke,
    TextStyle, Vec2,
};
use std::sync::Arc;
use wheelsync_core::DeckId;

/// Spacing scale (points). Every gap and padding in the UI is one of these.
pub mod space {
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
}

/// Corner radii.
pub mod radius {
    pub const SMALL: u8 = 4;
    pub const MEDIUM: u8 = 6;
    pub const LARGE: u8 = 10;
}

/// Default deck accents: cool blue for A, warm orange-red for B.
pub const DEFAULT_DECK_A: [u8; 3] = [0x1F, 0xB8, 0xF2];
pub const DEFAULT_DECK_B: [u8; 3] = [0xFF, 0x6B, 0x3D];

/// Accent choices offered in Settings (calm, saturated, all readable on near-black).
pub const ACCENT_CHOICES: [(&str, [u8; 3]); 8] = [
    ("Blue", DEFAULT_DECK_A),
    ("Cyan", [0x2E, 0xE6, 0xD6]),
    ("Violet", [0x9B, 0x7B, 0xFF]),
    ("Green", [0x4A, 0xE0, 0x8A]),
    ("Orange", DEFAULT_DECK_B),
    ("Red", [0xF2, 0x48, 0x5C]),
    ("Amber", [0xFF, 0xB0, 0x2E]),
    ("Pink", [0xFF, 0x5C, 0xB0]),
];

/// Deck A and B accent overrides (`None` = default colour).
pub type Accents = (Option<[u8; 3]>, Option<[u8; 3]>);

/// Named font family for the semibold weight.
pub const SEMIBOLD: &str = "inter-semibold";

/// Neutral palette. No browns: greys lean very slightly blue.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// Window background.
    pub bg: Color32,
    /// Panels (decks, mixer, library).
    pub panel: Color32,
    /// Raised surfaces inside panels (cards, table header).
    pub raised: Color32,
    /// Interactive surfaces at rest / hovered / pressed.
    pub control: Color32,
    pub control_hover: Color32,
    pub control_active: Color32,
    /// Hairlines between areas.
    pub border: Color32,
    /// Waveform and meter wells.
    pub well: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
}

impl Palette {
    pub const DARK: Palette = Palette {
        bg: Color32::from_rgb(0x0B, 0x0D, 0x10),
        panel: Color32::from_rgb(0x13, 0x16, 0x1B),
        raised: Color32::from_rgb(0x1A, 0x1E, 0x25),
        control: Color32::from_rgb(0x23, 0x28, 0x31),
        control_hover: Color32::from_rgb(0x2D, 0x33, 0x3E),
        control_active: Color32::from_rgb(0x3A, 0x42, 0x50),
        border: Color32::from_rgb(0x25, 0x2A, 0x33),
        well: Color32::from_rgb(0x07, 0x08, 0x0A),
        text: Color32::from_rgb(0xE8, 0xEB, 0xF0),
        text_dim: Color32::from_rgb(0x9A, 0xA3, 0xB2),
        text_faint: Color32::from_rgb(0x5D, 0x66, 0x75),
        success: Color32::from_rgb(0x3D, 0xDC, 0x84),
        warning: Color32::from_rgb(0xF5, 0xB8, 0x3D),
        danger: Color32::from_rgb(0xF0, 0x50, 0x6E),
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub p: Palette,
    pub deck_a: Color32,
    pub deck_b: Color32,
}

impl Default for Theme {
    fn default() -> Self {
        Theme::new(None, None)
    }
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

impl Theme {
    pub fn new(deck_a: Option<[u8; 3]>, deck_b: Option<[u8; 3]>) -> Theme {
        Theme {
            p: Palette::DARK,
            deck_a: rgb(deck_a.unwrap_or(DEFAULT_DECK_A)),
            deck_b: rgb(deck_b.unwrap_or(DEFAULT_DECK_B)),
        }
    }

    /// The deck's accent colour.
    pub fn deck(&self, d: DeckId) -> Color32 {
        match d {
            DeckId::A => self.deck_a,
            DeckId::B => self.deck_b,
        }
    }

    /// The accent dimmed for large areas (already-played waveform, fills).
    pub fn deck_dim(&self, d: DeckId) -> Color32 {
        mix(self.deck(d), self.p.well, 0.55)
    }

    /// A soft glow of the accent (alpha), for active pads.
    pub fn deck_glow(&self, d: DeckId) -> Color32 {
        self.deck(d).gamma_multiply(0.28)
    }

    /// Readable text on top of an accent fill.
    pub fn on_accent(&self) -> Color32 {
        self.p.bg
    }

    // ------------------------------------------------------------------ fonts

    pub fn body(size: f32) -> FontId {
        FontId::proportional(size)
    }

    pub fn strong(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
    }

    pub fn mono(size: f32) -> FontId {
        FontId::monospace(size)
    }

    /// Small upper-case section caption ("PITCH", "EQ").
    pub fn caption() -> FontId {
        Self::strong(10.0)
    }

    /// Install fonts and visuals on the context. Call once at startup and whenever the
    /// accent colours change.
    pub fn apply(&self, ctx: &egui::Context) {
        ctx.set_fonts(fonts());
        let theme = *self;
        ctx.all_styles_mut(move |style| theme.style(style));
        ctx.set_theme(egui::Theme::Dark);
    }

    fn style(&self, style: &mut egui::Style) {
        let p = &self.p;
        style.text_styles = [
            (TextStyle::Heading, Self::strong(16.0)),
            (TextStyle::Body, Self::body(13.0)),
            (TextStyle::Button, Self::strong(12.5)),
            (TextStyle::Small, Self::body(11.0)),
            (TextStyle::Monospace, Self::mono(12.5)),
        ]
        .into();

        let s = &mut style.spacing;
        s.item_spacing = Vec2::new(space::S, space::S);
        s.button_padding = Vec2::new(space::M, space::XS + 1.0);
        s.interact_size = Vec2::new(28.0, 26.0);
        s.window_margin = Margin::same(space::L as i8);
        s.menu_margin = Margin::same(space::S as i8);
        s.combo_height = 280.0;
        s.slider_rail_height = 4.0;
        s.scroll.bar_width = 8.0;
        s.scroll.floating = true;

        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.override_text_color = None;
        v.panel_fill = p.bg;
        v.window_fill = p.raised;
        v.window_stroke = Stroke::new(1.0, p.border);
        v.window_corner_radius = CornerRadius::same(radius::LARGE);
        v.menu_corner_radius = CornerRadius::same(radius::MEDIUM);
        v.window_shadow = egui::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(140),
        };
        v.popup_shadow = egui::Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(120),
        };
        v.extreme_bg_color = p.well;
        v.text_edit_bg_color = Some(p.well);
        v.faint_bg_color = p.raised;
        v.hyperlink_color = p.text;
        v.warn_fg_color = p.warning;
        v.error_fg_color = p.danger;
        v.selection.bg_fill = p.control_active;
        v.selection.stroke = Stroke::new(1.0, p.text);
        v.slider_trailing_fill = true;

        let r = CornerRadius::same(radius::MEDIUM);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = p.panel;
        w.noninteractive.weak_bg_fill = p.panel;
        w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
        w.noninteractive.fg_stroke = Stroke::new(1.0, p.text_dim);
        w.noninteractive.corner_radius = r;
        for (state, fill, text) in [
            (&mut w.inactive, p.control, p.text),
            (&mut w.hovered, p.control_hover, p.text),
            (&mut w.active, p.control_active, p.text),
            (&mut w.open, p.control_hover, p.text),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.0, text);
            state.corner_radius = r;
            state.expansion = 0.0;
        }
        w.hovered.bg_stroke = Stroke::new(1.0, p.control_active);
        w.active.bg_stroke = Stroke::new(1.0, p.text_faint);
    }
}

/// Linear blend: `t` = 0 gives `a`, 1 gives `b`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

/// Inter regular + semibold, egui's fonts kept as fallbacks (symbols, CJK-less emoji).
pub fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    f.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    f.font_data.insert(
        "inter-semibold".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-SemiBold.ttf"
        ))),
    );
    let fallback = f
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut regular = vec!["inter".to_owned()];
    regular.extend(fallback.iter().cloned());
    let mut semibold = vec!["inter-semibold".to_owned()];
    semibold.extend(fallback);
    f.families.insert(FontFamily::Proportional, regular);
    f.families
        .insert(FontFamily::Name(SEMIBOLD.into()), semibold);
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_accents_are_distinct_and_configurable() {
        let t = Theme::default();
        assert_ne!(t.deck(DeckId::A), t.deck(DeckId::B));
        let t = Theme::new(Some([1, 2, 3]), None);
        assert_eq!(t.deck(DeckId::A), Color32::from_rgb(1, 2, 3));
        assert_eq!(t.deck(DeckId::B), rgb(DEFAULT_DECK_B));
    }

    #[test]
    fn mixing() {
        let a = Color32::from_rgb(0, 100, 200);
        let b = Color32::from_rgb(100, 100, 0);
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), Color32::from_rgb(50, 100, 100));
    }

    #[test]
    fn no_brown_backgrounds() {
        // Every surface colour is a near-neutral grey (no warm cast): blue >= red.
        let p = Palette::DARK;
        for c in [p.bg, p.panel, p.raised, p.control, p.control_hover, p.well] {
            assert!(c.b() >= c.r(), "{c:?} leans warm");
            assert!(c.r().abs_diff(c.b()) < 24, "{c:?} is not neutral");
        }
    }

    #[test]
    fn fonts_register_both_weights() {
        let f = fonts();
        assert_eq!(f.families[&FontFamily::Proportional][0], "inter");
        assert_eq!(
            f.families[&FontFamily::Name(SEMIBOLD.into())][0],
            "inter-semibold"
        );
    }
}
