//! "Import a mix": score a recording made anywhere (another DJ app, a hardware mixer, a
//! phone at a gig). A small in-app file browser (no native-dialog dependency) or a file
//! dropped on the window picks the recording; optionally the source tracks too, which
//! lets the analysis align them and attribute each transition (Tier 2). The import runs
//! on a worker thread and reports progress; the new session then opens like any other.

use crate::icons::Icon;
use crate::theme::{Theme, radius, space};
use crate::widgets::{Pad, caption};
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Ui, vec2};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use wheelsync_coach::SourceTrack;
use wheelsync_coach::import::{AUDIO_EXTENSIONS, MIN_IMPORT_S, is_audio_file};
use wheelsync_library::Library;

/// What a click on an audio file in the browser does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Pick {
    #[default]
    Mix,
    Sources,
}

/// One row of the browser.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub dir: bool,
}

/// List a directory for the browser: sub-directories first, then audio files, each
/// alphabetically; hidden entries and other files are left out.
pub(crate) fn list_dir(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut out: Vec<Entry> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = e.path();
            let dir = path.is_dir();
            (dir || is_audio_file(&path)).then_some(Entry { path, name, dir })
        })
        .collect();
    out.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

/// The source tracks for an import: library tracks keep their id (so the report can
/// solo them and the session shows up under that track's filters), loose files get
/// their file name as the title.
pub(crate) fn resolve_sources(library: &Mutex<Library>, paths: &[PathBuf]) -> Vec<SourceTrack> {
    let lib = library.lock().unwrap();
    paths
        .iter()
        .map(|p| {
            let track = lib
                .track_id_by_path(p)
                .ok()
                .flatten()
                .and_then(|id| lib.get_track(id).ok().flatten());
            match track {
                Some(t) => SourceTrack {
                    path: p.clone(),
                    library_id: Some(t.id as u64),
                    title: t.title,
                    artist: t.artist,
                },
                None => SourceTrack {
                    path: p.clone(),
                    library_id: None,
                    title: p
                        .file_stem()
                        .map_or_else(|| "track".into(), |s| s.to_string_lossy().into_owned()),
                    artist: String::new(),
                },
            }
        })
        .collect()
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// An import running on a worker thread.
pub(crate) struct Running {
    pub file: String,
    pub progress: Arc<Mutex<String>>,
}

/// What the dialog asks the panel to do this frame.
pub(crate) enum Action {
    None,
    Import { mix: PathBuf, sources: Vec<PathBuf> },
}

#[derive(Default)]
pub(crate) struct ImportDialog {
    pub open: bool,
    dir: Option<PathBuf>,
    path_text: String,
    entries: Vec<Entry>,
    list_error: Option<String>,
    pub mix: Option<PathBuf>,
    pub sources: Vec<PathBuf>,
    pick: Pick,
}

impl ImportDialog {
    /// Open the dialog (in the mix's folder, or the last folder, or home).
    pub fn show_dialog(&mut self) {
        self.open = true;
        let dir = self
            .mix
            .as_ref()
            .and_then(|m| m.parent().map(Path::to_owned))
            .or_else(|| self.dir.clone())
            .unwrap_or_else(home);
        self.go(dir);
    }

    /// Open on `dir` with a selection (screenshots).
    pub fn preview(&mut self, dir: PathBuf, mix: PathBuf, sources: Vec<PathBuf>) {
        self.mix = Some(mix);
        self.sources = sources;
        self.pick = Pick::Sources;
        self.open = true;
        self.go(dir);
    }

    /// Files dropped on the window: the first audio file is the recording, any others
    /// are its source tracks.
    pub fn dropped(&mut self, files: Vec<PathBuf>) -> bool {
        let mut audio = files.into_iter().filter(|p| is_audio_file(p));
        let Some(mix) = audio.next() else {
            return false;
        };
        self.sources = audio.collect();
        self.mix = Some(mix);
        self.pick = if self.sources.is_empty() {
            Pick::Mix
        } else {
            Pick::Sources
        };
        self.show_dialog();
        true
    }

    fn go(&mut self, dir: PathBuf) {
        match list_dir(&dir) {
            Ok(e) => {
                self.entries = e;
                self.list_error = None;
            }
            Err(e) => {
                self.entries.clear();
                self.list_error = Some(format!("Can't open {}: {e}", dir.display()));
            }
        }
        self.path_text = dir.display().to_string();
        self.dir = Some(dir);
    }

    fn clicked_file(&mut self, path: PathBuf) {
        match self.pick {
            Pick::Mix => {
                self.sources.retain(|s| *s != path);
                self.mix = Some(path);
            }
            Pick::Sources => {
                if self.mix.as_ref() == Some(&path) {
                    return;
                }
                if let Some(i) = self.sources.iter().position(|s| *s == path) {
                    self.sources.remove(i);
                } else {
                    self.sources.push(path);
                }
            }
        }
    }

    /// Draw the dialog when open.
    pub fn show(&mut self, ctx: &egui::Context, theme: &Theme) -> Action {
        if !self.open {
            return Action::None;
        }
        let frame = egui::Frame::new()
            .fill(theme.p.raised)
            .stroke(Stroke::new(1.0, theme.p.border))
            .corner_radius(CornerRadius::same(radius::LARGE))
            .inner_margin(space::XL);
        let resp = egui::Modal::new(egui::Id::unique("coach-import"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(620.0);
                self.contents(ui, theme)
            });
        let (go, cancel) = resp.inner;
        if cancel || resp.should_close() {
            self.open = false;
        }
        if go && let Some(mix) = self.mix.clone() {
            self.open = false;
            return Action::Import {
                mix,
                sources: std::mem::take(&mut self.sources),
            };
        }
        Action::None
    }

    /// Returns (import clicked, cancel clicked).
    fn contents(&mut self, ui: &mut Ui, theme: &Theme) -> (bool, bool) {
        let p = theme.p;
        ui.spacing_mut().item_spacing.y = space::S;
        ui.label(
            RichText::new("Import a mix")
                .font(Theme::strong(20.0))
                .color(p.text),
        );
        ui.label(
            RichText::new(format!(
                "Score a recording from any DJ app or mixer ({}; at least {} min). Without \
                 the source tracks Mix Coach hears only the finished mix: it finds the track \
                 changes, gaps, level jumps and clipping, and marks what it can only \
                 estimate. Add the tracks you played to have each transition attributed.",
                AUDIO_EXTENSIONS.join(", "),
                (MIN_IMPORT_S / 60.0).round()
            ))
            .size(12.5)
            .color(p.text_dim),
        );
        ui.add_space(space::XS);

        // The selection.
        ui.horizontal(|ui| {
            caption(ui, theme, "RECORDING");
            match &self.mix {
                Some(m) => {
                    ui.label(
                        RichText::new(file_name(m))
                            .font(Theme::strong(13.0))
                            .color(p.text),
                    )
                    .on_hover_text(m.display().to_string());
                }
                None => {
                    ui.label(
                        RichText::new(
                            "none yet: pick an audio file below, or drop one on the window",
                        )
                        .size(12.5)
                        .color(p.text_faint),
                    );
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            caption(ui, theme, "SOURCE TRACKS (OPTIONAL)");
            if self.sources.is_empty() {
                ui.label(
                    RichText::new("none: audio-only report")
                        .size(12.5)
                        .color(p.text_faint),
                );
            }
            let mut remove = None;
            for (i, s) in self.sources.iter().enumerate() {
                let label = format!("{}  ×", file_name(s));
                let w = (label.chars().count() as f32 * 6.5 + 20.0).min(260.0);
                if ui
                    .add(Pad::new(theme, &label).size(w, 22.0))
                    .on_hover_text(format!("{}\nClick to remove", s.display()))
                    .clicked()
                {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                self.sources.remove(i);
            }
        });

        // What a click in the browser picks.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.label(
                RichText::new("Clicking a file picks")
                    .size(12.0)
                    .color(p.text_dim),
            );
            crate::widgets::segmented(
                ui,
                theme,
                &mut self.pick,
                &[
                    (Pick::Mix, "THE RECORDING"),
                    (Pick::Sources, "SOURCE TRACKS"),
                ],
                120.0,
            );
        });

        // Browser: path field, up, listing.
        let mut go_to: Option<PathBuf> = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let up = self
                .dir
                .as_ref()
                .and_then(|d| d.parent().map(Path::to_owned));
            if ui
                .add(Pad::new(theme, "Up").size(48.0, 26.0).enabled(up.is_some()))
                .clicked()
            {
                go_to = up;
            }
            if ui.add(Pad::new(theme, "Home").size(60.0, 26.0)).clicked() {
                go_to = Some(home());
            }
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.path_text)
                    .desired_width(ui.available_width())
                    .hint_text("Folder or file path"),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let typed = PathBuf::from(self.path_text.trim());
                if typed.is_file() && is_audio_file(&typed) {
                    if let Some(d) = typed.parent() {
                        go_to = Some(d.to_owned());
                    }
                    self.clicked_file(typed);
                } else {
                    go_to = Some(typed);
                }
            }
        });
        if let Some(e) = &self.list_error {
            ui.label(RichText::new(e).size(12.0).color(p.danger));
        }
        let mut file_clicked = None;
        egui::Frame::new()
            .fill(p.well)
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(space::S)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("coach-import-browser")
                    .max_height(260.0)
                    .min_scrolled_height(260.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.entries.is_empty() && self.list_error.is_none() {
                            ui.label(
                                RichText::new("No folders or audio files here.")
                                    .size(12.0)
                                    .color(p.text_faint),
                            );
                        }
                        for e in &self.entries {
                            let chosen = self.mix.as_ref() == Some(&e.path);
                            let source = self.sources.contains(&e.path);
                            let (rect, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 24.0),
                                Sense::click(),
                            );
                            let fill = if chosen || source {
                                p.control_active
                            } else if resp.hovered() {
                                p.control_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            ui.painter()
                                .rect_filled(rect, CornerRadius::same(radius::SMALL), fill);
                            let tag = if e.dir {
                                ""
                            } else if chosen {
                                "● "
                            } else if source {
                                "+ "
                            } else {
                                "   "
                            };
                            ui.painter().text(
                                rect.left_center() + vec2(space::S, 0.0),
                                egui::Align2::LEFT_CENTER,
                                if e.dir {
                                    format!("{}/", e.name)
                                } else {
                                    format!("{tag}{}", e.name)
                                },
                                egui::FontId::proportional(12.5),
                                if e.dir { p.text } else { p.text_dim },
                            );
                            if chosen || source {
                                ui.painter().text(
                                    rect.right_center() - vec2(space::S, 0.0),
                                    egui::Align2::RIGHT_CENTER,
                                    if chosen { "recording" } else { "source" },
                                    egui::FontId::proportional(11.0),
                                    if chosen { p.success } else { p.text_faint },
                                );
                            }
                            if resp.clicked() {
                                if e.dir {
                                    go_to = Some(e.path.clone());
                                } else {
                                    file_clicked = Some(e.path.clone());
                                }
                            }
                        }
                    });
            });
        if let Some(f) = file_clicked {
            self.clicked_file(f);
        }
        if let Some(d) = go_to {
            self.go(d);
        }

        ui.add_space(space::M);
        let mut go = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            if ui
                .add(
                    Pad::new(theme, "Import and score")
                        .with_icon(Icon::Download)
                        .accent(p.success)
                        .solid(self.mix.is_some())
                        .size(170.0, 30.0)
                        .enabled(self.mix.is_some()),
                )
                .clicked()
            {
                go = true;
            }
            if ui.add(Pad::new(theme, "Cancel").size(80.0, 30.0)).clicked() {
                cancel = true;
            }
            let what = if self.sources.len() >= 2 {
                "Aligns the source tracks first (can take a minute per track)."
            } else if self.sources.len() == 1 {
                "One source can be aligned, but attributing a transition needs both of its tracks."
            } else {
                "Audio-only report."
            };
            ui.label(RichText::new(what).size(12.0).color(p.text_faint));
        });
        (go, cancel)
    }
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_lists_folders_then_audio_files_only() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["b.wav", "A.mp3", "notes.txt", ".hidden.wav", "c.FLAC"] {
            std::fs::write(dir.path().join(f), b"").unwrap();
        }
        std::fs::create_dir(dir.path().join("sets")).unwrap();
        let names: Vec<String> = list_dir(dir.path())
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["sets", "A.mp3", "b.wav", "c.FLAC"]);
    }

    #[test]
    fn dropped_files_pick_the_recording_then_sources() {
        let mut d = ImportDialog::default();
        assert!(!d.dropped(vec![PathBuf::from("/x/readme.txt")]));
        assert!(!d.open);
        assert!(d.dropped(vec![
            PathBuf::from("/x/set.mp3"),
            PathBuf::from("/x/notes.txt"),
            PathBuf::from("/x/a.wav"),
            PathBuf::from("/x/b.flac"),
        ]));
        assert!(d.open);
        assert_eq!(d.mix.as_deref(), Some(Path::new("/x/set.mp3")));
        assert_eq!(
            d.sources,
            [PathBuf::from("/x/a.wav"), PathBuf::from("/x/b.flac")]
        );
        assert_eq!(d.pick, Pick::Sources);
    }

    #[test]
    fn clicking_toggles_sources_and_never_doubles_the_recording() {
        let mut d = ImportDialog::default();
        d.clicked_file(PathBuf::from("/m.wav"));
        d.pick = Pick::Sources;
        d.clicked_file(PathBuf::from("/m.wav"));
        d.clicked_file(PathBuf::from("/a.wav"));
        d.clicked_file(PathBuf::from("/b.wav"));
        d.clicked_file(PathBuf::from("/a.wav"));
        assert_eq!(d.sources, [PathBuf::from("/b.wav")]);
        d.pick = Pick::Mix;
        d.clicked_file(PathBuf::from("/b.wav"));
        assert_eq!(d.mix.as_deref(), Some(Path::new("/b.wav")));
        assert!(d.sources.is_empty());
    }

    #[test]
    fn library_sources_keep_their_ids_and_titles() {
        use wheelsync_core::TrackSource;
        let lib = Library::open_in_memory().unwrap();
        let id = lib
            .add_track(&wheelsync_library::NewTrack {
                title: "Alpha".into(),
                artist: "Someone".into(),
                duration_ms: 1000,
                bpm: None,
                key: None,
                path: PathBuf::from("/music/alpha.mp3"),
                source: TrackSource::Local,
                source_id: None,
            })
            .unwrap();
        let lib = Mutex::new(lib);
        let s = resolve_sources(
            &lib,
            &[
                PathBuf::from("/music/alpha.mp3"),
                PathBuf::from("/tmp/bravo b.wav"),
            ],
        );
        assert_eq!(s[0].library_id, Some(id as u64));
        assert_eq!(
            (s[0].title.as_str(), s[0].artist.as_str()),
            ("Alpha", "Someone")
        );
        assert_eq!((s[1].library_id, s[1].title.as_str()), (None, "bravo b"));
    }
}
