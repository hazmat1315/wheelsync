//! Settings screen: program paths with "detected" badges, audio output device and buffer,
//! deck accent colours. Persisted with [`wheelsync_library::Settings`] (the `tools.conf`
//! file in the data directory, so a hand-edited file and this screen stay interchangeable).
//!
//! Program paths and audio choices take effect at the next start (the engine and yt-dlp
//! backend are created once at startup); accent colours apply immediately.

use crate::icons::Icon;
use crate::theme::{ACCENT_CHOICES, DEFAULT_DECK_A, DEFAULT_DECK_B, Theme, space};
use crate::widgets::{Pad, badge, caption};
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Ui, vec2};
use std::path::{Path, PathBuf};
use wheelsync_audio::output::{BUFFER_FRAMES_RANGE, DEFAULT_BUFFER_FRAMES, buffer_latency_ms};
use wheelsync_core::DeckId;
use wheelsync_library::Settings;
use wheelsync_library::tools::{Resolution, Tool, is_executable};

/// Lists output device names (provided by the binary; enumerating may be slow).
pub type DeviceLister = std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Buffer sizes offered.
pub const BUFFER_CHOICES: [u32; 6] = [64, 128, 256, 512, 1024, 2048];

/// What the Settings screen knows about one program.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolStatus {
    /// No path set; found automatically at startup.
    Detected { path: PathBuf, source: String },
    /// No path set and not found.
    Missing,
    /// The path typed in is a program we can run.
    SetOk,
    /// The path typed in is not an executable file.
    SetInvalid,
}

/// Pure status logic (the executable check is injected for tests).
pub fn tool_status(
    typed: &str,
    startup: Option<&Resolution>,
    exec: &dyn Fn(&Path) -> bool,
) -> ToolStatus {
    let typed = typed.trim();
    if typed.is_empty() {
        return match startup.and_then(|r| r.found.as_ref()) {
            Some((p, src)) => ToolStatus::Detected {
                path: p.clone(),
                source: src.to_string(),
            },
            None => ToolStatus::Missing,
        };
    }
    if exec(Path::new(typed)) {
        ToolStatus::SetOk
    } else {
        ToolStatus::SetInvalid
    }
}

/// Whether saving `new` over `old` needs a restart to take effect.
pub fn needs_restart(old: &Settings, new: &Settings) -> bool {
    old.yt_dlp != new.yt_dlp
        || old.ffmpeg != new.ffmpeg
        || old.ffprobe != new.ffprobe
        || old.audio_device != new.audio_device
        || old.audio_buffer_frames != new.audio_buffer_frames
}

struct ToolField {
    tool: Tool,
    text: String,
    /// Status for `text`, recomputed only when the text changes (no per-frame disk access).
    status: ToolStatus,
    checked_text: Option<String>,
}

pub struct SettingsView {
    pub open: bool,
    file: PathBuf,
    saved: Settings,
    draft: Settings,
    fields: Vec<ToolField>,
    devices: Option<Vec<String>>,
    message: Option<(bool, String)>,
    restart_pending: bool,
}

/// What the app must do after the settings window ran this frame.
#[derive(Debug, Default, PartialEq)]
pub struct SettingsOutcome {
    /// Accent colours changed (preview or save): re-apply the theme.
    pub theme_changed: bool,
}

impl SettingsView {
    pub fn new(file: PathBuf) -> Self {
        let saved = Settings::load(&file);
        let mut v = SettingsView {
            open: false,
            file,
            draft: saved.clone(),
            saved,
            fields: vec![],
            devices: None,
            message: None,
            restart_pending: false,
        };
        v.reset_fields();
        v
    }

    #[cfg(test)]
    pub fn saved(&self) -> &Settings {
        &self.saved
    }

    /// Accent colours to draw with right now (the draft while the window is open, so
    /// choices preview live).
    pub fn accents(&self) -> crate::theme::Accents {
        let s = if self.open { &self.draft } else { &self.saved };
        (s.deck_a_color, s.deck_b_color)
    }

    /// Mix Coach settings as saved.
    pub fn coach(&self) -> &wheelsync_library::settings::CoachSettings {
        &self.saved.coach
    }

    pub fn restart_pending(&self) -> bool {
        self.restart_pending
    }

    fn reset_fields(&mut self) {
        self.fields = [Tool::YtDlp, Tool::Ffmpeg]
            .into_iter()
            .map(|tool| ToolField {
                tool,
                text: self
                    .draft
                    .tool_path(tool)
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                status: ToolStatus::Missing,
                checked_text: None,
            })
            .collect();
    }

    pub fn open(&mut self) {
        self.draft = self.saved.clone();
        self.reset_fields();
        self.message = None;
        self.open = true;
    }

    fn save(&mut self) {
        for f in &self.fields {
            let t = f.text.trim();
            self.draft
                .set_tool_path(f.tool, (!t.is_empty()).then(|| PathBuf::from(t)));
        }
        match self.draft.save(&self.file) {
            Ok(()) => {
                if needs_restart(&self.saved, &self.draft) {
                    self.restart_pending = true;
                }
                self.saved = self.draft.clone();
                self.open = false;
            }
            Err(e) => {
                self.message = Some((
                    false,
                    format!("Could not save {}: {e}", self.file.display()),
                ))
            }
        }
    }

    /// Show the window (when open).
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        theme: &Theme,
        tools: &[Resolution],
        audio: &crate::AudioInfo,
        lister: &DeviceLister,
    ) -> SettingsOutcome {
        let mut out = SettingsOutcome::default();
        if !self.open {
            return out;
        }
        let before = (self.draft.deck_a_color, self.draft.deck_b_color);
        let frame = egui::Frame::new()
            .fill(theme.p.raised)
            .stroke(Stroke::new(1.0, theme.p.border))
            .corner_radius(CornerRadius::same(crate::theme::radius::LARGE))
            .inner_margin(space::XL);
        let resp = egui::Modal::new(egui::Id::unique("settings"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(560.0);
                self.contents(ui, theme, tools, audio, lister)
            });
        let (save, cancel) = resp.inner;
        if save {
            self.save();
            out.theme_changed = true;
        } else if cancel || resp.should_close() {
            self.open = false;
            out.theme_changed = true; // drop the preview
        }
        if before != (self.draft.deck_a_color, self.draft.deck_b_color) {
            out.theme_changed = true;
        }
        out
    }

    /// Returns (save clicked, cancel clicked).
    fn contents(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        tools: &[Resolution],
        audio: &crate::AudioInfo,
        lister: &DeviceLister,
    ) -> (bool, bool) {
        let p = theme.p;
        ui.spacing_mut().item_spacing.y = space::S;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Settings")
                    .font(Theme::strong(20.0))
                    .color(p.text),
            );
        });
        ui.label(
            RichText::new(format!("Saved to {}", self.file.display()))
                .small()
                .color(p.text_faint),
        );
        ui.add_space(space::M);

        // Scrolls when the window is too short for every section.
        let max_h = (ui.ctx().content_rect().height() - 260.0).max(200.0);
        egui::ScrollArea::vertical()
            .id_salt("settings-sections")
            .max_height(max_h)
            .auto_shrink([false, true])
            .show(ui, |ui| self.sections(ui, theme, tools, audio, lister));
        if let Some((ok, msg)) = &self.message {
            ui.colored_label(if *ok { p.success } else { p.danger }, msg);
        }
        ui.add_space(space::L);
        let note = needs_restart(&self.saved, &self.draft_with_fields());
        let mut save = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            if note {
                ui.label(
                    RichText::new(
                        "Program and audio changes apply the next time Wheelsync starts.",
                    )
                    .small()
                    .color(p.warning),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                save = ui
                    .add(
                        Pad::new(theme, "Save")
                            .size(88.0, 32.0)
                            .accent(p.text)
                            .on(true)
                            .solid(true),
                    )
                    .clicked();
                cancel = ui.add(Pad::new(theme, "Cancel").size(88.0, 32.0)).clicked();
            });
        });
        (save, cancel)
    }

    fn sections(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        tools: &[Resolution],
        audio: &crate::AudioInfo,
        lister: &DeviceLister,
    ) {
        let p = theme.p;
        ui.spacing_mut().item_spacing.y = space::S;
        // ---- programs
        caption(ui, theme, "YOUTUBE DOWNLOADS");
        for f in &mut self.fields {
            if f.checked_text.as_deref() != Some(f.text.as_str()) {
                let startup = tools.iter().find(|r| r.tool == f.tool);
                f.status = tool_status(&f.text, startup, &is_executable);
                f.checked_text = Some(f.text.clone());
            }
            ui.horizontal(|ui| {
                ui.add_sized(
                    vec2(64.0, 24.0),
                    egui::Label::new(RichText::new(f.tool.name()).font(Theme::strong(13.0))),
                );
                let hint = match &f.status {
                    ToolStatus::Detected { path, .. } => path.display().to_string(),
                    _ => "path to the program".into(),
                };
                ui.add(
                    egui::TextEdit::singleline(&mut f.text)
                        .hint_text(hint)
                        .desired_width(300.0),
                );
                match &f.status {
                    ToolStatus::Detected { source, .. } => {
                        badge(ui, theme, Some(Icon::Check), "detected", p.success)
                            .on_hover_text(format!("found automatically ({source})"));
                    }
                    ToolStatus::SetOk => {
                        badge(ui, theme, Some(Icon::Check), "found", p.success);
                    }
                    ToolStatus::Missing => {
                        badge(ui, theme, Some(Icon::Warning), "not found", p.warning)
                            .on_hover_text("Install it, or type the path to it here");
                    }
                    ToolStatus::SetInvalid => {
                        badge(ui, theme, Some(Icon::Warning), "not a program", p.danger);
                    }
                }
            });
        }
        ui.label(
            RichText::new("Leave a path empty to find the program automatically.")
                .small()
                .color(p.text_faint),
        );
        ui.hyperlink_to(
            RichText::new("Help: yt-dlp or ffmpeg not found").small(),
            wheelsync_library::tools::TROUBLESHOOTING_URL,
        );
        ui.add_space(space::M);

        // ---- audio
        caption(ui, theme, "AUDIO OUTPUT");
        ui.horizontal(|ui| {
            ui.add_sized(vec2(64.0, 24.0), egui::Label::new("Device"));
            let current = self
                .draft
                .audio_device
                .clone()
                .unwrap_or_else(|| "System default".into());
            let mut choice = self.draft.audio_device.clone();
            egui::ComboBox::from_id_salt("audio-device")
                .width(300.0)
                .selected_text(current)
                .show_ui(ui, |ui| {
                    if self.devices.is_none() {
                        self.devices = Some(lister());
                    }
                    ui.selectable_value(&mut choice, None, "System default");
                    for d in self.devices.iter().flatten() {
                        ui.selectable_value(&mut choice, Some(d.clone()), d);
                    }
                });
            self.draft.audio_device = choice;
            if ui.small_button("Refresh").clicked() {
                self.devices = Some(lister());
            }
        });
        ui.label(
            RichText::new(format!("Now playing through: {}", audio.status))
                .small()
                .color(p.text_faint),
        );
        ui.horizontal(|ui| {
            ui.add_sized(vec2(64.0, 24.0), egui::Label::new("Buffer"));
            let mut frames = self
                .draft
                .audio_buffer_frames
                .unwrap_or(DEFAULT_BUFFER_FRAMES)
                .clamp(*BUFFER_FRAMES_RANGE.start(), *BUFFER_FRAMES_RANGE.end());
            let options: Vec<(u32, String)> =
                BUFFER_CHOICES.iter().map(|&f| (f, f.to_string())).collect();
            let opts: Vec<(u32, &str)> = options.iter().map(|(f, s)| (*f, s.as_str())).collect();
            if crate::widgets::segmented(ui, theme, &mut frames, &opts, 52.0) {
                self.draft.audio_buffer_frames =
                    (frames != DEFAULT_BUFFER_FRAMES).then_some(frames);
            }
            ui.label(
                RichText::new(format!(
                    "{:.1} ms",
                    buffer_latency_ms(frames, audio.sample_rate)
                ))
                .font(Theme::mono(12.0))
                .color(p.text_dim),
            );
        });
        ui.label(
            RichText::new("Smaller is tighter but may crackle on a busy computer. 256 suits most.")
                .small()
                .color(p.text_faint),
        );
        ui.add_space(space::M);

        // ---- colours
        caption(ui, theme, "DECK COLOURS");
        for deck in DeckId::ALL {
            ui.horizontal(|ui| {
                ui.add_sized(vec2(64.0, 24.0), egui::Label::new(format!("Deck {deck}")));
                let (slot, default) = match deck {
                    DeckId::A => (&mut self.draft.deck_a_color, DEFAULT_DECK_A),
                    DeckId::B => (&mut self.draft.deck_b_color, DEFAULT_DECK_B),
                };
                let current = slot.unwrap_or(default);
                for (name, rgb) in ACCENT_CHOICES {
                    let (rect, r) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                    let c = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                    let painter = ui.painter();
                    painter.circle_filled(rect.center(), 9.0, c);
                    if current == rgb {
                        painter.circle_stroke(rect.center(), 11.5, Stroke::new(2.0, p.text));
                    } else if r.hovered() {
                        painter.circle_stroke(rect.center(), 11.5, Stroke::new(1.0, p.text_dim));
                    }
                    if r.on_hover_text(name).clicked() {
                        *slot = (rgb != default).then_some(rgb);
                    }
                }
            });
        }
        ui.add_space(space::M);

        // ---- coach
        caption(ui, theme, "MIX COACH");
        self.coach_settings(ui, theme, audio);
    }

    fn coach_settings(&mut self, ui: &mut Ui, theme: &Theme, audio: &crate::AudioInfo) {
        use wheelsync_library::settings::{COACH_MAX_MINUTES_LIMIT, COACH_MIN_MINUTES};
        let p = theme.p;
        let c = &mut self.draft.coach;
        ui.horizontal(|ui| {
            ui.add_sized(vec2(64.0, 24.0), egui::Label::new("Format"));
            crate::widgets::segmented(
                ui,
                theme,
                &mut c.bit_depth,
                &[(16, "16-bit"), (24, "24-bit")],
                64.0,
            );
            ui.label(
                RichText::new(format!("WAV at the output rate ({} Hz)", audio.sample_rate))
                    .small()
                    .color(p.text_faint),
            );
        });
        ui.horizontal(|ui| {
            ui.add_sized(vec2(64.0, 24.0), egui::Label::new("Limit"));
            ui.add(
                egui::Slider::new(
                    &mut c.max_minutes,
                    COACH_MIN_MINUTES..=COACH_MAX_MINUTES_LIMIT,
                )
                .suffix(" min"),
            );
            ui.checkbox(&mut c.auto_analyse, "Analyse when recording stops");
        });
        ui.horizontal(|ui| {
            ui.add_sized(vec2(64.0, 24.0), egui::Label::new("Weights"));
            for (w, axis) in c.weights.iter_mut().zip(wheelsync_coach::Axis::ALL) {
                ui.add(egui::DragValue::new(w).range(0..=10))
                    .on_hover_text(format!(
                        "{}: weight in a transition's overall score (0 leaves it out)",
                        axis.label()
                    ));
            }
        });
        ui.label(
            RichText::new(
                "Weights, in order: dead air, gain match, clipping, beat drift, phrase alignment. \
                 They change overall scores the next time a session is analysed.",
            )
            .small()
            .color(p.text_faint),
        );
    }

    fn draft_with_fields(&self) -> Settings {
        let mut d = self.draft.clone();
        for f in &self.fields {
            let t = f.text.trim();
            d.set_tool_path(f.tool, (!t.is_empty()).then(|| PathBuf::from(t)));
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wheelsync_library::tools::Source;

    fn res(tool: Tool, found: Option<&str>) -> Resolution {
        Resolution {
            tool,
            found: found.map(|p| (PathBuf::from(p), Source::Path)),
            searched: vec![],
        }
    }

    #[test]
    fn detected_badges() {
        let yes = |_: &Path| true;
        let no = |_: &Path| false;
        let found = res(Tool::YtDlp, Some("/usr/bin/yt-dlp"));
        assert_eq!(
            tool_status("", Some(&found), &no),
            ToolStatus::Detected {
                path: PathBuf::from("/usr/bin/yt-dlp"),
                source: "PATH".into()
            }
        );
        assert_eq!(
            tool_status("  ", Some(&res(Tool::YtDlp, None)), &yes),
            ToolStatus::Missing
        );
        assert_eq!(tool_status("", None, &yes), ToolStatus::Missing);
        assert_eq!(
            tool_status("/x/yt-dlp", Some(&found), &yes),
            ToolStatus::SetOk
        );
        assert_eq!(
            tool_status("/x/yt-dlp", Some(&found), &no),
            ToolStatus::SetInvalid
        );
    }

    #[test]
    fn restart_only_for_engine_and_program_changes() {
        let a = Settings::default();
        let mut b = a.clone();
        b.deck_a_color = Some([1, 2, 3]);
        assert!(!needs_restart(&a, &b), "colours apply live");
        b.audio_buffer_frames = Some(512);
        assert!(needs_restart(&a, &b));
        let mut c = a.clone();
        c.yt_dlp = Some("/x".into());
        assert!(needs_restart(&a, &c));
    }

    #[test]
    fn saving_persists_and_flags_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tools.conf");
        std::fs::write(&file, "# mine\nffmpeg = /opt/ffmpeg\n").unwrap();
        let mut v = SettingsView::new(file.clone());
        assert_eq!(v.saved().ffmpeg, Some(PathBuf::from("/opt/ffmpeg")));
        v.open();
        v.fields[0].text = "/opt/yt-dlp".into(); // yt-dlp
        v.fields[1].text = String::new(); // clear ffmpeg
        v.draft.deck_b_color = Some([9, 9, 9]);
        assert_eq!(v.accents().1, Some([9, 9, 9]), "draft previews while open");
        v.save();
        assert!(!v.open && v.restart_pending());
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            "# mine\nyt-dlp = /opt/yt-dlp\ndeck_b_color = 090909\n"
        );
        // A fresh view reads the same thing back.
        let again = SettingsView::new(file);
        assert_eq!(again.saved(), v.saved());
    }
}
