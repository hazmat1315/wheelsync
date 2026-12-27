//! Recording-library search and filters: date range, session kind (free, guided, each
//! drill), score band (the content library's set-score bands) and track pair.

use super::CoachView;
use crate::theme::{Theme, space};
use eframe::egui::{self, RichText, Ui};
use wheelsync_coach::content::content;
use wheelsync_coach::drill::DrillKind;
use wheelsync_library::{KIND_FREE, KIND_GUIDED, KIND_IMPORTED, SessionFilter};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Range {
    #[default]
    Any,
    Today,
    Week,
    Month,
    Quarter,
}

impl Range {
    const ALL: [Range; 5] = [
        Range::Any,
        Range::Today,
        Range::Week,
        Range::Month,
        Range::Quarter,
    ];

    fn label(self) -> &'static str {
        match self {
            Range::Any => "Any time",
            Range::Today => "Today",
            Range::Week => "Last 7 days",
            Range::Month => "Last 30 days",
            Range::Quarter => "Last 90 days",
        }
    }

    /// `started_at >=` bound.
    fn from(self, now: i64) -> Option<i64> {
        let day = 86_400;
        match self {
            Range::Any => None,
            Range::Today => Some(now.div_euclid(day) * day),
            Range::Week => Some(now - 7 * day),
            Range::Month => Some(now - 30 * day),
            Range::Quarter => Some(now - 90 * day),
        }
    }
}

/// Session kinds the library can filter on, with labels.
pub(crate) fn kinds() -> Vec<(&'static str, &'static str)> {
    let mut v = vec![
        (KIND_FREE, "Free practice"),
        (KIND_GUIDED, "Guided first mix"),
        (KIND_IMPORTED, "Imported mix"),
    ];
    v.extend(DrillKind::ALL.iter().map(|k| (k.key(), k.label())));
    v
}

/// Short label shown before a session's length in the list ("" for free practice).
pub(crate) fn kind_prefix(kind: &str) -> String {
    match kind {
        KIND_FREE => String::new(),
        KIND_GUIDED => "Guided · ".into(),
        KIND_IMPORTED => "Imported · ".into(),
        k => DrillKind::from_key(k).map_or(String::new(), |d| format!("{} · ", d.label())),
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct FilterState {
    pub range: Range,
    pub kind: Option<&'static str>,
    /// Index into the content library's set bands.
    pub band: Option<usize>,
    /// Track pair (lower id first) and its label.
    pub pair: Option<(i64, i64, String)>,
}

impl FilterState {
    pub fn is_default(&self) -> bool {
        *self == FilterState::default()
    }

    pub fn to_filter(&self, now: i64) -> SessionFilter {
        SessionFilter {
            from: self.range.from(now),
            to: None,
            track_pair: self.pair.as_ref().map(|(a, b, _)| (*a, *b)),
            track: None,
            score: self.band.and_then(|i| content().set_bands.get(i)).map(|b| {
                // Inclusive integer bands → half-open float ranges.
                (b.min_score as f32, b.max_score as f32 + 1.0)
            }),
            kinds: self.kind.map(|k| vec![k.to_owned()]).unwrap_or_default(),
        }
    }
}

impl CoachView {
    /// The filter row above the session list. True when a filter changed.
    pub(super) fn filter_bar(&mut self, ui: &mut Ui, theme: &Theme) -> bool {
        let p = theme.p;
        let before = self.filter.clone();
        let pairs = self.progress.pairs(&self.library);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
            egui::ComboBox::from_id_salt("coach-range")
                .width(104.0)
                .selected_text(self.filter.range.label())
                .show_ui(ui, |ui| {
                    for r in Range::ALL {
                        ui.selectable_value(&mut self.filter.range, r, r.label());
                    }
                });
            let kind_label = self
                .filter
                .kind
                .and_then(|k| kinds().into_iter().find(|(id, _)| *id == k))
                .map_or("All kinds", |(_, l)| l);
            egui::ComboBox::from_id_salt("coach-kind")
                .width(110.0)
                .selected_text(kind_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter.kind, None, "All kinds");
                    for (id, label) in kinds() {
                        ui.selectable_value(&mut self.filter.kind, Some(id), label);
                    }
                });
            let bands = &content().set_bands;
            let band_label = self
                .filter
                .band
                .and_then(|i| bands.get(i))
                .map_or("Any score".to_owned(), |b| {
                    format!("{} {}–{}", capital(&b.id), b.min_score, b.max_score)
                });
            egui::ComboBox::from_id_salt("coach-band")
                .width(110.0)
                .selected_text(band_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter.band, None, "Any score");
                    for (i, b) in bands.iter().enumerate().rev() {
                        ui.selectable_value(
                            &mut self.filter.band,
                            Some(i),
                            format!("{} {}–{}", capital(&b.id), b.min_score, b.max_score),
                        );
                    }
                });
            let pair_label = self
                .filter
                .pair
                .as_ref()
                .map_or("Any track pair".to_owned(), |(_, _, l)| l.clone());
            egui::ComboBox::from_id_salt("coach-pair")
                .width(190.0)
                .selected_text(RichText::new(pair_label).size(12.0))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter.pair, None, "Any track pair");
                    for pr in &pairs {
                        let label = format!("{} ↔ {}", pr.label_a, pr.label_b);
                        let v = Some((pr.a, pr.b, label.clone()));
                        ui.selectable_value(
                            &mut self.filter.pair,
                            v,
                            format!("{label} ({})", pr.transitions),
                        );
                    }
                });
            if !self.filter.is_default()
                && ui
                    .small_button(RichText::new("Clear").color(p.text_dim))
                    .clicked()
            {
                self.filter = FilterState::default();
            }
        });
        self.filter != before
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_state_maps_to_library_filters() {
        let now = 100 * 86_400 + 5_000;
        assert_eq!(
            FilterState::default().to_filter(now),
            SessionFilter::default()
        );
        let f = FilterState {
            range: Range::Week,
            kind: Some("blind"),
            band: Some(
                content()
                    .set_bands
                    .iter()
                    .position(|b| b.id == "solid")
                    .unwrap(),
            ),
            pair: Some((3, 9, "a ↔ b".into())),
        };
        let sf = f.to_filter(now);
        assert_eq!(sf.from, Some(now - 7 * 86_400));
        assert_eq!(sf.kinds, vec!["blind".to_owned()]);
        assert_eq!(sf.score, Some((60.0, 75.0)));
        assert_eq!(sf.track_pair, Some((3, 9)));
        assert_eq!(Range::Today.from(now), Some(100 * 86_400));
        assert_eq!(kind_prefix("tempo_ladder"), "Tempo ladder · ");
        assert_eq!(kind_prefix(KIND_FREE), "");
        assert_eq!(kinds().len(), 6);
        assert_eq!(kind_prefix(KIND_IMPORTED), "Imported · ");
    }
}
