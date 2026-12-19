//! Auto-DJ: the panel (a tab of the library card) and the status chip in the top bar.
//!
//! Status comes from the Auto-DJ service as a snapshot with a generation number, so a frame
//! with nothing new costs an atomic load; settings edits are sent back as one command (on
//! release for sliders, on change for everything else).

use crate::icons::{self, Icon};
use crate::theme::{Theme, mix, radius, space};
use crate::widgets::{Pad, caption, progress_bar, segmented};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Id, Layout, Rect, RichText, Sense,
    Stroke, Ui, pos2, vec2,
};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use wheelsync_autodj::settings::{PHRASE_CHOICES, TRANSITION_CHOICES, format_curve, parse_curve};
use wheelsync_autodj::{
    AutoDj, AutoDjSettings, AutoDjStatus, Command, KeyStrictness, Phase, QueueItem, QueueSource,
    SetArc, StyleChoice,
};
use wheelsync_library::Library;

const CRATES_REFRESH: Duration = Duration::from_secs(5);
const QUEUE_ROW: f32 = 44.0;

pub(crate) struct AutoDjView {
    handle: Option<AutoDj>,
    seen: u64,
    status: Option<AutoDjStatus>,
    /// Settings as edited in the panel (follows the service while nothing is being dragged).
    draft: AutoDjSettings,
    custom_text: String,
    crates: Vec<(i64, String)>,
    crates_read: Option<Instant>,
    /// The panel was drawn since the last [`Self::refresh`].
    drawn: bool,
    /// Panel visibility last reported to the service.
    open_sent: Option<bool>,
}

impl AutoDjView {
    pub fn new(handle: Option<AutoDj>) -> Self {
        let draft = handle
            .as_ref()
            .map(|h| h.status().settings)
            .unwrap_or_default();
        AutoDjView {
            handle,
            seen: 0,
            status: None,
            custom_text: format_curve(&draft.custom_arc),
            draft,
            crates: vec![],
            crates_read: None,
            drawn: false,
            open_sent: None,
        }
    }

    /// Show a fixed status (screenshots, tests).
    pub fn preview(&mut self, status: AutoDjStatus) {
        self.draft = status.settings.clone();
        self.custom_text = format_curve(&self.draft.custom_arc);
        self.status = Some(status);
    }

    pub fn status(&self) -> Option<&AutoDjStatus> {
        self.status.as_ref()
    }

    /// Pick up a new status, if any. `editing`: a pointer is down, keep the draft.
    pub fn refresh(&mut self, editing: bool) {
        // Was the panel on screen last frame? The service measures tracks in the
        // background only while it is (or Auto-DJ is on).
        let open = std::mem::take(&mut self.drawn);
        if self.open_sent != Some(open)
            && let Some(h) = &self.handle
        {
            h.set_panel_open(open);
            self.open_sent = Some(open);
        }
        let Some(h) = &self.handle else { return };
        if let Some(s) = h.status_if_changed(&mut self.seen) {
            if !editing && s.settings != self.draft {
                self.draft = s.settings.clone();
                self.custom_text = format_curve(&self.draft.custom_arc);
            }
            self.status = Some(s);
        }
    }

    fn send(&self, cmd: Command) {
        if let Some(h) = &self.handle {
            h.send(cmd);
        }
    }

    fn apply_settings(&self) {
        self.send(Command::SetSettings(self.draft.clone()));
    }

    /// Compact status in the top bar while Auto-DJ is on. Returns true when clicked
    /// (open the panel).
    pub fn top_bar_chip(&mut self, ui: &mut Ui, theme: &Theme) -> bool {
        let Some(s) = &self.status else { return false };
        if !s.enabled() {
            return false;
        }
        let p = theme.p;
        let paused = s.phase == Phase::Paused;
        let color = if paused { p.warning } else { p.success };
        let headline = s.headline();
        let mut open = false;
        let resp = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                ui.painter()
                    .circle_filled(r.center(), 6.0, color.gamma_multiply(0.18));
                ui.painter().circle_filled(r.center(), 3.5, color);
                ui.label(
                    RichText::new("AUTO-DJ")
                        .font(Theme::strong(11.5))
                        .color(color)
                        .extra_letter_spacing(1.0),
                );
                ui.add(
                    egui::Label::new(RichText::new(&headline).size(12.0).color(p.text_dim))
                        .truncate(),
                );
                if paused
                    && ui
                        .add(
                            Pad::new(theme, "Resume")
                                .with_icon(Icon::Play)
                                .accent(p.warning)
                                .on(true)
                                .size(92.0, 26.0),
                        )
                        .clicked()
                {
                    self.send(Command::Resume);
                }
            })
            .response
            .interact(Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("Open the Auto-DJ panel");
        if resp.clicked() {
            open = true;
        }
        open
    }

    // ------------------------------------------------------------------ panel

    pub fn panel(&mut self, ui: &mut Ui, theme: &Theme, library: &Mutex<Library>) {
        self.drawn = true;
        let p = theme.p;
        if self.handle.is_none() && self.status.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space(space::XL);
                ui.label(RichText::new("Auto-DJ isn't running").color(p.text_dim));
            });
            return;
        }
        if self
            .crates_read
            .is_none_or(|t| t.elapsed() >= CRATES_REFRESH)
        {
            self.crates_read = Some(Instant::now());
            if let Ok(list) = library.lock().unwrap().list_playlists() {
                self.crates = list.into_iter().map(|c| (c.id, c.name)).collect();
            }
        }
        let status = self.status.clone();
        let avail = ui.available_size();
        let left_w = (avail.x * 0.48).clamp(420.0, 620.0);
        let gap = space::L;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(vec2(left_w, avail.y), Layout::top_down(Align::Min), |ui| {
                ui.set_min_height(avail.y);
                self.header(ui, theme, status.as_ref());
                ui.add_space(space::S);
                egui::ScrollArea::vertical()
                    .id_salt("autodj-settings")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.settings_grid(ui, theme));
            });
            let (r, _) = ui.allocate_exact_size(vec2(1.0, avail.y), Sense::hover());
            ui.painter()
                .vline(r.center().x, r.y_range(), Stroke::new(1.0, p.border));
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), avail.y),
                Layout::top_down(Align::Min),
                |ui| self.queue_list(ui, theme, status.as_ref()),
            );
        });
    }

    fn header(&mut self, ui: &mut Ui, theme: &Theme, s: Option<&AutoDjStatus>) {
        let p = theme.p;
        let enabled = s.is_some_and(|s| s.enabled());
        let paused = s.is_some_and(|s| s.phase == Phase::Paused);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let toggle = Pad::new(theme, if enabled { "AUTO-DJ ON" } else { "AUTO-DJ OFF" })
                .with_icon(if enabled { Icon::Pause } else { Icon::Play })
                .accent(p.success)
                .on(enabled)
                .solid(enabled)
                .size(130.0, 32.0);
            if ui
                .add(toggle)
                .on_hover_text(if enabled {
                    "Stop mixing automatically (the music keeps playing)"
                } else {
                    "Mix automatically from what's playing, or start a set"
                })
                .clicked()
            {
                self.send(if enabled {
                    Command::Disable
                } else {
                    Command::Enable
                });
            }
            if paused
                && ui
                    .add(
                        Pad::new(theme, "Resume")
                            .with_icon(Icon::Play)
                            .accent(p.warning)
                            .on(true)
                            .size(100.0, 32.0),
                    )
                    .on_hover_text("Take over again from what's audible now")
                    .clicked()
            {
                self.send(Command::Resume);
            }
            let headline = s.map_or_else(|| "Auto-DJ off".to_owned(), |s| s.headline());
            ui.label(
                RichText::new(headline)
                    .font(Theme::strong(14.0))
                    .color(if paused { p.warning } else { p.text }),
            );
        });
        if let Some(m) = s.and_then(|s| s.mix.as_ref()) {
            ui.add_space(space::XS);
            let color = if s.is_some_and(|s| s.phase == Phase::Armed) {
                p.text_faint
            } else {
                p.success
            };
            progress_bar(
                ui,
                theme,
                m.progress_pct as f32 / 100.0,
                vec2(ui.available_width(), 6.0),
                color,
            );
            let style = m.style.map_or("Settle", |st| st.label());
            let mut line = format!("{style} · {} bars", m.total_bars);
            if !m.title.is_empty() {
                line = format!("{} → {line}", m.title);
            }
            if !m.on_phrase {
                line.push_str(" · on a bar (less than a phrase left)");
            }
            ui.label(RichText::new(line).size(12.0).color(p.text_dim));
        }
        if let Some(msg) = s.and_then(|s| s.message.as_deref()) {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Warning, p.warning);
                ui.label(RichText::new(msg).size(12.0).color(p.text_dim));
            });
        }
    }

    fn settings_grid(&mut self, ui: &mut Ui, theme: &Theme) {
        let p = theme.p;
        let mut changed = false;
        let row = |ui: &mut Ui, label: &str, hint: &str| {
            caption(ui, theme, label).on_hover_text(hint);
        };
        egui::Grid::new("autodj-settings-grid")
            .num_columns(2)
            .spacing(vec2(space::M, space::S))
            .show(ui, |ui| {
                row(ui, "SET ARC", "How the energy should develop over the set");
                let arcs: Vec<(SetArc, &str)> =
                    SetArc::ALL.iter().map(|a| (*a, a.label())).collect();
                changed |= ui
                    .push_id("arc", |ui| {
                        segmented(ui, theme, &mut self.draft.arc, &arcs, 70.0)
                    })
                    .inner;
                ui.end_row();

                if self.draft.arc == SetArc::Custom {
                    row(
                        ui,
                        "CURVE",
                        "Energy targets 0–1 spread evenly over the set, e.g. 0.3, 0.6, 0.9, 0.5",
                    );
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.custom_text)
                            .desired_width(260.0)
                            .hint_text("0.3, 0.6, 0.9, 0.5"),
                    );
                    if r.lost_focus() {
                        let pts = parse_curve(&self.custom_text);
                        if !pts.is_empty() {
                            self.draft.custom_arc = pts;
                            changed = true;
                        }
                        self.custom_text = format_curve(&self.draft.custom_arc);
                    }
                    ui.end_row();
                }

                row(ui, "SET LENGTH", "The arc is stretched over this long");
                let r = ui.add(
                    egui::Slider::new(&mut self.draft.set_minutes, 15..=240)
                        .suffix(" min")
                        .step_by(5.0),
                );
                changed |= slider_done(&r);
                ui.end_row();

                row(ui, "STYLE", "How tracks are mixed together");
                let styles: Vec<(StyleChoice, &str)> = StyleChoice::all()
                    .into_iter()
                    .map(|c| {
                        (
                            c,
                            match c {
                                StyleChoice::Surprise => "Surprise",
                                c => c.label(),
                            },
                        )
                    })
                    .collect();
                changed |= ui
                    .push_id("style", |ui| {
                        segmented(ui, theme, &mut self.draft.style, &styles, 78.0)
                    })
                    .inner;
                ui.end_row();

                row(ui, "MIX LENGTH", "Length of a blend in bars");
                let lens: Vec<(u32, String)> = TRANSITION_CHOICES
                    .iter()
                    .map(|b| (*b, format!("{b}")))
                    .collect();
                let lens: Vec<(u32, &str)> = lens.iter().map(|(b, s)| (*b, s.as_str())).collect();
                ui.horizontal(|ui| {
                    changed |= ui
                        .push_id("mix-len", |ui| {
                            segmented(ui, theme, &mut self.draft.transition_bars, &lens, 40.0)
                        })
                        .inner;
                    ui.label(RichText::new("bars").size(12.0).color(p.text_faint));
                });
                ui.end_row();

                row(
                    ui,
                    "PHRASE",
                    "Mixes start only on multiples of this many bars of the playing track",
                );
                let phrases: Vec<(u32, String)> = PHRASE_CHOICES
                    .iter()
                    .map(|b| (*b, format!("{b}")))
                    .collect();
                let phrases: Vec<(u32, &str)> =
                    phrases.iter().map(|(b, s)| (*b, s.as_str())).collect();
                ui.horizontal(|ui| {
                    changed |= ui
                        .push_id("phrase", |ui| {
                            segmented(ui, theme, &mut self.draft.phrase_bars, &phrases, 40.0)
                        })
                        .inner;
                    ui.label(RichText::new("bars").size(12.0).color(p.text_faint));
                });
                ui.end_row();

                row(
                    ui,
                    "KEY",
                    "Exact: same key or relative major/minor. Normal: also a fifth up or down. \
                     Loose: also two steps and the energy-boost diagonal.",
                );
                let keys: Vec<(KeyStrictness, &str)> =
                    KeyStrictness::ALL.iter().map(|k| (*k, k.label())).collect();
                changed |= ui
                    .push_id("key", |ui| {
                        segmented(ui, theme, &mut self.draft.key_strictness, &keys, 70.0)
                    })
                    .inner;
                ui.end_row();

                row(ui, "TEMPO WINDOW", "Largest tempo change sync may make");
                let r = ui.add(
                    egui::Slider::new(&mut self.draft.bpm_window_pct, 1.0..=12.0)
                        .suffix(" %")
                        .step_by(0.5),
                );
                changed |= slider_done(&r);
                ui.end_row();

                row(
                    ui,
                    "TEMPO JUMPS",
                    "Go past the tempo window when nothing fits (else the queue runs dry)",
                );
                changed |= ui
                    .checkbox(&mut self.draft.allow_tempo_jumps, "Allow")
                    .changed();
                ui.end_row();

                row(ui, "SOURCE", "Where Auto-DJ picks tracks from");
                let current = match self.draft.source {
                    QueueSource::Library => "Whole library".to_owned(),
                    QueueSource::Crate(id) => self
                        .crates
                        .iter()
                        .find(|(c, _)| *c == id)
                        .map_or_else(|| format!("Crate #{id}"), |(_, n)| n.clone()),
                };
                let mut source = self.draft.source;
                egui::ComboBox::from_id_salt("autodj-source")
                    .width(240.0)
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut source, QueueSource::Library, "Whole library");
                        for (id, name) in &self.crates {
                            ui.selectable_value(&mut source, QueueSource::Crate(*id), name);
                        }
                    });
                if source != self.draft.source {
                    self.draft.source = source;
                    changed = true;
                }
                ui.end_row();
            });

        ui.add_space(space::XS);
        ui.collapsing(
            RichText::new("Fine tuning").size(12.0).color(p.text_dim),
            |ui| {
                egui::Grid::new("autodj-advanced")
                    .num_columns(2)
                    .spacing(vec2(space::M, space::S))
                    .show(ui, |ui| {
                        let slider = |ui: &mut Ui, label: &str, hint: &str, v: &mut f32| {
                            caption(ui, theme, label).on_hover_text(hint);
                            let r = ui.add(egui::Slider::new(v, 0.0..=3.0).step_by(0.1));
                            ui.end_row();
                            slider_done(&r)
                        };
                        changed |= slider(
                            ui,
                            "KEY WEIGHT",
                            "How much harmonic fit counts",
                            &mut self.draft.weight_key,
                        );
                        changed |= slider(
                            ui,
                            "TEMPO WEIGHT",
                            "How much a small tempo change counts",
                            &mut self.draft.weight_bpm,
                        );
                        changed |= slider(
                            ui,
                            "ENERGY WEIGHT",
                            "How much following the set arc counts",
                            &mut self.draft.weight_energy,
                        );
                        let int = |ui: &mut Ui,
                                   label: &str,
                                   hint: &str,
                                   v: &mut u32,
                                   range: std::ops::RangeInclusive<u32>,
                                   suffix: &str| {
                            caption(ui, theme, label).on_hover_text(hint);
                            let r = ui.add(egui::Slider::new(v, range).suffix(suffix));
                            ui.end_row();
                            slider_done(&r)
                        };
                        changed |= int(
                            ui,
                            "NO REPEATS",
                            "Never pick one of the last this-many tracks played",
                            &mut self.draft.recent_tracks,
                            0..=200,
                            " tracks",
                        );
                        changed |= int(
                            ui,
                            "PLAN AHEAD",
                            "Upcoming tracks kept planned",
                            &mut self.draft.queue_len,
                            1..=12,
                            " tracks",
                        );
                        changed |= int(
                            ui,
                            "TEMPO RETURN",
                            "After a blend, glide back to the new track's own tempo over this \
                             many bars (0 = stay at the synced tempo)",
                            &mut self.draft.tempo_return_bars,
                            0..=64,
                            " bars",
                        );
                    });
            },
        );
        if changed {
            self.apply_settings();
        }
    }

    fn queue_list(&mut self, ui: &mut Ui, theme: &Theme, s: Option<&AutoDjStatus>) {
        let p = theme.p;
        let queue: &[QueueItem] = s.map_or(&[], |s| &s.queue);
        ui.horizontal(|ui| {
            caption(ui, theme, "UP NEXT");
            ui.label(
                RichText::new(format!("{} planned", queue.len()))
                    .size(12.0)
                    .color(p.text_faint),
            );
            if s.is_some_and(|s| s.phase == Phase::Paused) {
                ui.label(
                    RichText::new("· following what you play")
                        .size(12.0)
                        .color(p.text_faint),
                );
            }
        });
        if let Some(m) = s
            .and_then(|s| s.mix.as_ref())
            .filter(|m| !m.title.is_empty())
        {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Music, p.success);
                let what = if m.bars_left.is_some() {
                    "Mixing in"
                } else {
                    "Cued"
                };
                ui.label(
                    RichText::new(format!("{what}: {}", m.title))
                        .size(12.5)
                        .color(p.text),
                );
            });
        }
        if queue.is_empty() {
            ui.add_space(space::L);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(if s.is_some_and(|s| s.enabled()) {
                        "Planning…"
                    } else {
                        "Turn Auto-DJ on to plan a set from your library."
                    })
                    .color(p.text_dim),
                );
            });
            return;
        }
        let mut command = None;
        egui::ScrollArea::vertical()
            .id_salt("autodj-queue")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, q) in queue.iter().enumerate() {
                    if let Some(c) = queue_row(ui, theme, i, q) {
                        command = Some(c);
                    }
                }
            });
        if let Some(c) = command {
            self.send(c);
        }
    }
}

/// Slider edits are sent once the drag ends (or right away for clicks and typing).
fn slider_done(r: &egui::Response) -> bool {
    r.drag_stopped() || (r.changed() && !r.dragged())
}

/// One queue entry: drag handle, title and reason, key/tempo/energy, play-next and skip.
fn queue_row(ui: &mut Ui, theme: &Theme, index: usize, q: &QueueItem) -> Option<Command> {
    let p = theme.p;
    let w = ui.available_width();
    let (rect, row) = ui.allocate_exact_size(vec2(w, QUEUE_ROW), Sense::hover());
    let mut command = None;
    let hovering_drop = row
        .dnd_hover_payload::<usize>()
        .is_some_and(|from| *from != index);
    let fill = if hovering_drop {
        mix(p.panel, theme.deck_a, 0.12)
    } else if row.hovered() {
        p.raised
    } else {
        Color32::TRANSPARENT
    };
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::same(radius::MEDIUM), fill);
    if hovering_drop {
        painter.hline(rect.x_range(), rect.top(), Stroke::new(2.0, theme.deck_a));
    }
    if let Some(from) = row.dnd_release_payload::<usize>()
        && *from != index
    {
        command = Some(Command::Move {
            from: *from,
            to: index,
        });
    }

    // Drag handle.
    let handle = Rect::from_min_size(rect.min, vec2(22.0, QUEUE_ROW));
    let h = ui
        .interact(handle, Id::unique(("autodj-drag", q.id)), Sense::drag())
        .on_hover_cursor(CursorIcon::Grab)
        .on_hover_text("Drag to reorder");
    if h.drag_started() {
        h.dnd_set_drag_payload(index);
    }
    for k in 0..3 {
        let y = handle.center().y - 4.0 + k as f32 * 4.0;
        painter.hline(
            handle.center().x - 5.0..=handle.center().x + 5.0,
            y,
            Stroke::new(
                1.5,
                if h.hovered() {
                    p.text_dim
                } else {
                    p.text_faint
                },
            ),
        );
    }

    // Number, pinned marker.
    let x0 = handle.right() + 2.0;
    painter.text(
        pos2(x0 + 8.0, rect.center().y),
        Align2::CENTER_CENTER,
        format!("{}", index + 1),
        Theme::mono(12.0),
        p.text_faint,
    );
    if q.pinned {
        painter.circle_filled(pos2(x0 + 18.0, rect.top() + 10.0), 2.5, theme.deck_a);
    }

    // Right side: key, BPM, energy, buttons.
    let right = rect.right();
    let skip = Rect::from_center_size(pos2(right - 16.0, rect.center().y), vec2(24.0, 24.0));
    let next = Rect::from_center_size(pos2(right - 44.0, rect.center().y), vec2(24.0, 24.0));
    let energy = Rect::from_min_size(pos2(right - 120.0, rect.center().y - 3.0), vec2(52.0, 6.0));
    let bpm_x = right - 150.0;
    let key_x = right - 196.0;
    for (r, icon, tip, cmd) in [
        (
            skip,
            Icon::Close,
            "Skip (not suggested again this session)",
            Command::Skip(index),
        ),
        (
            next,
            Icon::ChevronUp,
            "Play next",
            Command::Move { from: index, to: 0 },
        ),
    ] {
        if icon == Icon::ChevronUp && index == 0 {
            continue;
        }
        let resp = ui
            .interact(r, Id::unique(("autodj-btn", q.id, tip)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tip);
        if resp.hovered() {
            painter.rect_filled(r, CornerRadius::same(radius::MEDIUM), p.control_hover);
        }
        icons::paint(
            &painter,
            r.shrink(6.0),
            icon,
            if resp.hovered() { p.text } else { p.text_dim },
        );
        if resp.clicked() {
            command = Some(cmd);
        }
    }
    painter.rect_filled(energy, CornerRadius::same(3), p.well);
    if let Some(e) = q.energy {
        let fill = Rect::from_min_size(energy.min, vec2(energy.width() * e.clamp(0.0, 1.0), 6.0));
        painter.rect_filled(fill, CornerRadius::same(3), mix(p.success, p.warning, e));
    }
    painter.text(
        pos2(bpm_x, rect.center().y),
        Align2::CENTER_CENTER,
        q.bpm.map_or_else(|| "—".into(), |b| format!("{b:.1}")),
        Theme::mono(12.0),
        p.text_dim,
    );
    painter.text(
        pos2(key_x, rect.center().y),
        Align2::CENTER_CENTER,
        q.key.map_or_else(|| "—".into(), |k| k.camelot()),
        Theme::mono(12.0),
        p.text,
    );

    // Title and why.
    let text_left = x0 + 26.0;
    let text_w = (key_x - 24.0 - text_left).max(40.0);
    let title_rect = Rect::from_min_size(pos2(text_left, rect.top() + 5.0), vec2(text_w, 18.0));
    let why_rect = Rect::from_min_size(pos2(text_left, rect.top() + 24.0), vec2(text_w, 16.0));
    clipped(
        &painter,
        title_rect,
        &q.label(),
        Theme::strong(13.0),
        p.text,
    );
    clipped(&painter, why_rect, &q.why, Theme::body(11.5), p.text_faint);
    if row.hovered() && !q.why.is_empty() {
        row.on_hover_text(&q.why);
    }
    command
}

fn clipped(painter: &egui::Painter, rect: Rect, text: &str, font: egui::FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width().max(8.0));
    let galley = painter.layout_job(job);
    painter.galley(rect.left_top(), galley, color);
}
