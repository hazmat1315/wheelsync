//! Mix Coach: the panel (a tab of the library card) — record a practice mix, list past
//! sessions, show a session's report card (five measured axes per transition, with tips),
//! export it as Markdown and play transitions back.
//!
//! Recording, stopping (which finishes the WAV and saves the timeline), analysis and
//! playback preparation all run on worker threads; the panel only polls their results.
//!
//! Phase 1 adds three modes (sessions with search filters, practice drills, the
//! progress dashboard), the guided first mix overlay ([`tutorial`]), content-library
//! coach tips on every card, and Markdown + PDF export.
//!
//! Phase 2 adds the course ([`course`]: curriculum packs, lessons, mastery), lesson
//! report banners that highlight the axes a lesson targets, the mastery radar and
//! per-pair session deep dive in the progress view, and PNG share cards.
//!
//! Phase 3 adds [`import`]: score a mix recorded anywhere (file browser or drag and
//! drop), optionally with its source tracks for per-track attribution. Imported report
//! cards say what was measured and what is only estimated.

mod course;
mod drills;
mod filters;
mod import;
mod progress_view;
mod radar;
mod tutorial;

use crate::icons::Icon;
use crate::theme::{Theme, mix, radius, space};
use crate::widgets::{Pad, caption, format_date, progress_bar};
use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, Ui, pos2,
    vec2,
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wheelsync_audio::{AnalysisSource, EngineHandle};
use wheelsync_coach::drill::{DrillPlan, DrillResult};
use wheelsync_coach::practice::{self, Practice};
use wheelsync_coach::report::clock;
use wheelsync_coach::wav::WavReader;
use wheelsync_coach::{Axis, MIN_SESSION_S, Session, SessionReport, TransitionReport};
use wheelsync_core::{ControlEvent, DeckId, TransportAction};
use wheelsync_library::settings::CoachSettings;
use wheelsync_library::{Library, SessionRow, SessionStatus};

/// Track id of transition previews loaded onto a deck (not a library track).
pub(crate) const PREVIEW_TRACK_ID: u64 = u64::MAX;
/// Audio before/after a transition when playing it back, seconds.
const PREROLL_S: f64 = 4.0;
const LIST_REFRESH: Duration = Duration::from_secs(5);
const LIST_WIDTH: f32 = 330.0;

enum Job {
    /// A recording stopped and was saved (and analysed, if set to).
    Finished {
        id: i64,
        result: Result<String, String>,
    },
    Analysed {
        id: i64,
        result: Result<(), String>,
    },
    Played(Result<String, String>),
    /// A track pair finished loading onto the decks for a drill or the guided mix.
    Loaded {
        purpose: drills::LoadPurpose,
        result: Result<drills::LoadedPair, String>,
    },
    /// An outside recording was imported and analysed: (session id, message).
    Imported(Result<(i64, String), String>),
}

/// What the Coach panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Sessions,
    Course,
    Drills,
    Progress,
}

pub(crate) struct CoachView {
    engine: Option<EngineHandle>,
    library: Arc<Mutex<Library>>,
    /// Sessions are stored under here, one directory each.
    root: PathBuf,
    active: Option<Practice>,
    sessions: Vec<SessionRow>,
    list_read: Option<Instant>,
    selected: Option<i64>,
    /// The selected session's report, loaded from the library.
    report: Option<(i64, SessionReport)>,
    /// Sessions being stopped/analysed on a worker thread.
    busy: Vec<i64>,
    playing: bool,
    notice: Option<(bool, String)>,
    tx: Sender<Job>,
    rx: Receiver<Job>,
    mode: Mode,
    filter: filters::FilterState,
    drill: drills::DrillState,
    progress: progress_view::ProgressState,
    guided: Option<tutorial::GuidedState>,
    course: course::CourseState,
    import: import::ImportDialog,
    importing: Option<import::Running>,
    /// Report scroll offset to apply (screenshots).
    pub(crate) preview_scroll: Option<f32>,
}

impl CoachView {
    pub fn new(engine: Option<EngineHandle>, library: Arc<Mutex<Library>>, root: PathBuf) -> Self {
        // A recording the app quit in the middle of can't be finished (the event log is
        // gone with the process).
        match library.lock().unwrap().fail_interrupted_sessions() {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} interrupted practice recording(s) marked failed"),
            Err(e) => tracing::warn!("could not check practice sessions: {e}"),
        }
        // Phase 1 guided first mixes count as lesson 1 of the course.
        if let Err(e) = wheelsync_coach::curriculum::backfill_guided(&library.lock().unwrap()) {
            tracing::warn!("could not link earlier guided mixes to the course: {e}");
        }
        let (tx, rx) = channel();
        CoachView {
            engine,
            library,
            root,
            active: None,
            sessions: vec![],
            list_read: None,
            selected: None,
            report: None,
            busy: vec![],
            playing: false,
            notice: None,
            tx,
            rx,
            mode: Mode::Sessions,
            filter: filters::FilterState::default(),
            drill: drills::DrillState::default(),
            progress: progress_view::ProgressState::default(),
            guided: None,
            course: course::CourseState::default(),
            import: import::ImportDialog::default(),
            importing: None,
            preview_scroll: None,
        }
    }

    /// Hide BPM and tempo readouts (a blind drill is running).
    pub fn hide_bpm(&self) -> bool {
        self.active
            .as_ref()
            .and_then(|a| a.drill.as_ref())
            .is_some_and(|d| d.kind.hides_bpm())
    }

    /// Show fixed sessions and a report (screenshots, tests).
    pub fn preview(&mut self, sessions: Vec<SessionRow>, report: SessionReport) {
        self.selected = sessions.first().map(|s| s.id);
        if let Some(id) = self.selected {
            self.report = Some((id, report));
        }
        self.sessions = sessions;
        self.list_read = Some(Instant::now() + Duration::from_secs(3600));
        self.engine = None;
    }

    /// Switch mode (screenshots).
    pub fn preview_mode(&mut self, mode: &str) {
        self.mode = match mode {
            "drills" => Mode::Drills,
            "course" => Mode::Course,
            "progress" => Mode::Progress,
            _ => Mode::Sessions,
        };
    }

    /// Open the import dialog on `dir` with a selection (screenshots).
    pub fn preview_import(&mut self, dir: PathBuf, mix: PathBuf, sources: Vec<PathBuf>) {
        self.import.preview(dir, mix, sources);
    }

    /// Open the guided walkthrough (screenshots).
    pub fn preview_guided(&mut self) {
        self.open_guided();
    }

    /// Recording time so far, for the top bar.
    pub fn elapsed_s(&self) -> Option<f64> {
        self.active.as_ref().map(|a| a.recorder.elapsed_s())
    }

    /// Poll worker results; stop a recording that reached its length limit. Call every
    /// frame (the panel may be hidden while recording).
    pub fn refresh(&mut self, settings: &CoachSettings) {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.recorder.finished_by_itself())
        {
            self.notice = Some((
                true,
                format!("Recording reached its {} min limit.", settings.max_minutes),
            ));
            self.stop(settings);
        }
        while let Ok(job) = self.rx.try_recv() {
            match job {
                Job::Finished { id, result } => {
                    self.busy.retain(|b| *b != id);
                    self.guided_finished(id);
                    match result {
                        Ok(msg) => self.notice = Some((true, msg)),
                        Err(e) => self.notice = Some((false, e)),
                    }
                    self.forget_report(id);
                }
                Job::Analysed { id, result } => {
                    self.busy.retain(|b| *b != id);
                    if let Err(e) = result {
                        self.notice = Some((false, format!("Analysis failed: {e}")));
                    }
                    self.forget_report(id);
                }
                Job::Played(r) => {
                    self.playing = false;
                    match r {
                        Ok(msg) => self.notice = Some((true, msg)),
                        Err(e) => self.notice = Some((false, e)),
                    }
                }
                Job::Loaded { purpose, result } => self.pair_loaded(purpose, result, settings),
                Job::Imported(r) => {
                    self.importing = None;
                    match r {
                        Ok((id, msg)) => {
                            self.notice = Some((true, msg));
                            self.mode = Mode::Sessions;
                            self.selected = Some(id);
                            self.forget_report(id);
                        }
                        Err(e) => self.notice = Some((false, e)),
                    }
                }
            }
            self.list_read = None;
            self.progress.stale();
            self.course.stale();
        }
        self.guided_tick(settings);
    }

    fn forget_report(&mut self, id: i64) {
        if self.report.as_ref().is_some_and(|(r, _)| *r == id) {
            self.report = None;
        }
    }

    fn reload_list(&mut self) {
        if self.list_read.is_some_and(|t| t.elapsed() < LIST_REFRESH) {
            return;
        }
        self.list_read = Some(Instant::now());
        let lib = self.library.lock().unwrap();
        match lib.search_sessions(&self.filter.to_filter(now_unix())) {
            Ok(list) => self.sessions = list,
            Err(e) => self.notice = Some((false, format!("Library error: {e}"))),
        }
        if self
            .selected
            .is_none_or(|s| !self.sessions.iter().any(|r| r.id == s))
        {
            self.selected = self.sessions.first().map(|s| s.id);
        }
        if let Some(id) = self.selected
            && self.report.as_ref().is_none_or(|(r, _)| *r != id)
            && let Some(row) = self.sessions.iter().find(|r| r.id == id)
            && row.status == SessionStatus::Analysed
        {
            match wheelsync_coach::load_report(&lib, row) {
                Ok(r) => self.report = Some((id, r)),
                Err(e) => self.notice = Some((false, format!("Could not read the report: {e}"))),
            }
        }
    }

    // ------------------------------------------------------------------ actions

    fn start(&mut self, settings: &CoachSettings) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        match practice::start(engine, &self.library, &self.root, settings) {
            Ok(p) => {
                self.active = Some(p);
                self.notice = None;
                self.list_read = None;
            }
            Err(e) => self.notice = Some((false, format!("Could not start recording: {e}"))),
        }
    }

    fn stop(&mut self, settings: &CoachSettings) {
        let Some(p) = self.active.take() else {
            return;
        };
        let id = p.id;
        self.busy.push(id);
        self.selected = Some(id);
        let (lib, tx, settings) = (self.library.clone(), self.tx.clone(), *settings);
        std::thread::spawn(move || {
            let result = practice::finish(p, &lib, &settings)
                .map(|f| f.message())
                .map_err(|e| e.to_string());
            let _ = tx.send(Job::Finished { id, result });
        });
    }

    fn analyse(&mut self, row: &SessionRow, settings: &CoachSettings) {
        self.busy.push(row.id);
        let (id, dir, lib, tx) = (
            row.id,
            row.dir.clone(),
            self.library.clone(),
            self.tx.clone(),
        );
        let weights = settings.sanitized().weights;
        std::thread::spawn(move || {
            let result = Session::load(&dir)
                .map_err(practice::PracticeError::from)
                .and_then(|s| practice::analyse_and_store(&s, id, &lib, &weights))
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send(Job::Analysed { id, result });
        });
    }

    fn export(&mut self, row: &SessionRow, report: &SessionReport) {
        self.notice = Some(match practice::export_session(row, report) {
            Ok((md, pdf)) => (
                true,
                format!(
                    "Report saved to {} and {}",
                    md.display(),
                    pdf.file_name().unwrap_or_default().to_string_lossy()
                ),
            ),
            Err(e) => (false, format!("Could not save the report: {e}")),
        });
    }

    fn delete(&mut self, row: &SessionRow) {
        let r = self.library.lock().unwrap().delete_session(row.id);
        match r {
            Ok(_) => {
                if let Err(e) = std::fs::remove_dir_all(&row.dir)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    self.notice = Some((false, format!("Could not delete the recording: {e}")));
                }
                self.forget_report(row.id);
                self.selected = None;
                self.list_read = None;
            }
            Err(e) => self.notice = Some((false, format!("Library error: {e}"))),
        }
    }

    /// Import and score an outside recording on a worker thread.
    fn start_import(&mut self, mix: PathBuf, sources: Vec<PathBuf>, settings: &CoachSettings) {
        if self.importing.is_some() {
            return;
        }
        let sources = import::resolve_sources(&self.library, &sources);
        let progress = Arc::new(Mutex::new("Starting…".to_owned()));
        self.importing = Some(import::Running {
            file: import::file_name(&mix),
            progress: progress.clone(),
        });
        self.notice = None;
        let (lib, tx, root) = (self.library.clone(), self.tx.clone(), self.root.clone());
        let weights = settings.sanitized().weights;
        std::thread::spawn(move || {
            let report = |s: &str| *progress.lock().unwrap() = s.to_owned();
            let result = practice::import_mix(&lib, &root, &mix, sources, &weights, &report)
                .map(|(id, r)| {
                    let n = r.transitions.len();
                    let tier = r.import.as_ref().map_or(String::new(), |i| i.tier_label());
                    (
                        id,
                        format!(
                            "Imported {}: {n} transition{} · {tier}",
                            import::file_name(&mix),
                            if n == 1 { "" } else { "s" }
                        ),
                    )
                })
                .map_err(|e| format!("Could not import {}: {e}", import::file_name(&mix)));
            let _ = tx.send(Job::Imported(result));
        });
    }

    /// Play a stretch of the recording on a deck that isn't playing.
    fn play_region(&mut self, dir: &Path, start_s: f64, end_s: f64, from_s: f64, label: String) {
        let Some((engine, deck)) = self.free_deck() else {
            return;
        };
        self.playing = true;
        let (wav, tx) = (
            dir.join(wheelsync_coach::session::WAV_FILE),
            self.tx.clone(),
        );
        std::thread::spawn(move || {
            let r = WavReader::open(&wav)
                .and_then(|mut w| w.read_region(start_s, end_s))
                .map_err(|e| format!("Could not read the recording: {e}"))
                .map(|audio| {
                    let track = wheelsync_audio::engine::prepare_buffer(
                        audio,
                        PREVIEW_TRACK_ID,
                        &label,
                        "Mix Coach",
                        AnalysisSource::Detect {
                            bpm: None,
                            key: None,
                        },
                    );
                    engine.load(deck, track);
                    play_from(&engine, deck, (from_s - start_s).max(0.0));
                    format!("Playing {label} on deck {deck}")
                });
            let _ = tx.send(Job::Played(r));
        });
    }

    /// Play one of the transition's tracks (from the library) on its own.
    fn play_track(&mut self, track_id: u64, position_s: f64, label: String) {
        let Some((engine, deck)) = self.free_deck() else {
            return;
        };
        self.playing = true;
        let (lib, tx) = (self.library.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let r = wheelsync_link::services::load_library_track(&engine, &lib, deck, track_id)
                .map_err(|e| format!("Could not load {label}: {e}"))
                .map(|_| {
                    play_from(&engine, deck, (position_s - PREROLL_S).max(0.0));
                    format!("Playing {label} on its own on deck {deck}")
                });
            let _ = tx.send(Job::Played(r));
        });
    }

    fn free_deck(&mut self) -> Option<(EngineHandle, DeckId)> {
        let engine = self.engine.clone()?;
        let snap = engine.snapshot();
        let deck = DeckId::ALL
            .into_iter()
            .find(|d| !snap.decks[d.index()].playing);
        if deck.is_none() {
            self.notice = Some((
                false,
                "Both decks are playing: stop one to listen back.".into(),
            ));
        }
        Some((engine, deck?))
    }

    // ------------------------------------------------------------------ panel

    pub fn panel(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            crate::widgets::segmented(
                ui,
                theme,
                &mut self.mode,
                &[
                    (Mode::Sessions, "SESSIONS"),
                    (Mode::Course, "COURSE"),
                    (Mode::Drills, "DRILLS"),
                    (Mode::Progress, "PROGRESS"),
                ],
                92.0,
            );
            let can_guide = self.engine.is_some() && self.active.is_none() && self.guided.is_none();
            if ui
                .add(
                    Pad::new(theme, "Guided first mix")
                        .with_icon(Icon::Play)
                        .size(150.0, 28.0)
                        .enabled(can_guide),
                )
                .on_hover_text("Lesson 1 of the course, a walkthrough: cue, start, bring the next track in on a phrase, read your first report")
                .clicked()
            {
                self.open_guided();
            }
        });
        ui.add_space(space::S);
        // A recording dropped on the window while the Coach is showing: import it (the
        // first audio file; any others become its source tracks).
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() && self.importing.is_none() && !self.import.dropped(dropped) {
            self.notice = Some((
                false,
                "Drop an audio file (a recorded mix) to import it.".into(),
            ));
        }
        if let import::Action::Import { mix, sources } = self.import.show(ui.ctx(), theme) {
            self.start_import(mix, sources, settings);
        }
        match self.mode {
            Mode::Sessions => self.sessions_panel(ui, theme, settings),
            Mode::Course => self.course_panel(ui, theme, settings),
            Mode::Drills => self.drills_panel(ui, theme, settings),
            Mode::Progress => self.progress_panel(ui, theme),
        }
    }

    fn sessions_panel(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        self.reload_list();
        let p = theme.p;
        let avail = ui.available_size();
        let left_w = LIST_WIDTH.min(avail.x * 0.4);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = space::L;
            ui.allocate_ui_with_layout(vec2(left_w, avail.y), Layout::top_down(Align::Min), |ui| {
                ui.set_min_height(avail.y);
                self.record_header(ui, theme, settings);
                ui.add_space(space::S);
                caption(ui, theme, "RECORDING LIBRARY");
                if self.filter_bar(ui, theme) {
                    self.list_read = None;
                }
                egui::ScrollArea::vertical()
                    .id_salt("coach-sessions")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.session_list(ui, theme));
            });
            let (r, _) = ui.allocate_exact_size(vec2(1.0, avail.y), Sense::hover());
            ui.painter()
                .vline(r.center().x, r.y_range(), Stroke::new(1.0, p.border));
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), avail.y),
                Layout::top_down(Align::Min),
                |ui| {
                    let mut area = egui::ScrollArea::vertical()
                        .id_salt("coach-report")
                        .auto_shrink([false, false]);
                    if let Some(y) = self.preview_scroll {
                        area = area.vertical_scroll_offset(y);
                    }
                    area.show(ui, |ui| self.report_card(ui, theme, settings));
                },
            );
        });
    }

    fn record_header(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        let p = theme.p;
        let recording = self.active.is_some();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let pad = Pad::new(theme, if recording { "STOP" } else { "RECORD PRACTICE" })
                .accent(p.danger)
                .on(recording)
                .solid(recording)
                .size(if recording { 80.0 } else { 160.0 }, 32.0)
                .enabled(self.engine.is_some());
            if ui.add(pad).clicked() {
                if recording {
                    self.stop(settings);
                } else {
                    self.start(settings);
                }
            }
            if !recording
                && ui
                    .add(
                        Pad::new(theme, "Import a mix")
                            .with_icon(Icon::Download)
                            .size(130.0, 32.0)
                            .enabled(self.importing.is_none()),
                    )
                    .on_hover_text(
                        "Score a recording from any DJ app or mixer (or drop the file on the window)",
                    )
                    .clicked()
            {
                self.import.show_dialog();
            }
            if let Some(a) = &self.active {
                let t = a.recorder.elapsed_s();
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, p.danger);
                ui.label(
                    RichText::new(clock(t))
                        .font(Theme::mono(15.0))
                        .color(p.text),
                );
                let limit = settings.sanitized().max_minutes as f64 * 60.0;
                ui.label(
                    RichText::new(format!("of {}", clock(limit)))
                        .size(12.0)
                        .color(p.text_faint),
                );
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
        });
        if let Some(l) = self
            .active
            .as_ref()
            .and_then(|a| a.lesson.as_deref())
            .and_then(|l| wheelsync_coach::content::content().lesson(l))
        {
            ui.label(
                RichText::new(format!("Lesson: {}", l.title))
                    .font(Theme::strong(12.5))
                    .color(p.text),
            );
            ui.label(RichText::new(&l.objective).size(12.0).color(p.text_dim));
        }
        let hint = if recording {
            // The kept-minimum depends on the kind: a drill rep or guided mix only
            // needs 30 s (practice::min_session_s), a free mix the full 2 min.
            let min_s = self
                .active
                .as_ref()
                .map(|a| a.min_s())
                .unwrap_or(MIN_SESSION_S);
            format!(
                "Mix as usual. Under {} min isn't kept.",
                (min_s / 60.0).ceil() as u32
            )
        } else {
            "Records the master output and your moves, then scores every transition.".into()
        };
        ui.label(RichText::new(hint).size(12.0).color(p.text_faint));
        if let Some(r) = &self.importing {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(format!(
                        "Importing {}: {}",
                        r.file,
                        r.progress.lock().unwrap()
                    ))
                    .size(12.0)
                    .color(p.text),
                );
            });
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            ui.label(
                RichText::new("Drop a recorded mix to import it (add its tracks too, to attribute each transition).")
                    .size(12.0)
                    .color(p.success),
            );
        }
        if let Some((ok, msg)) = &self.notice {
            ui.label(
                RichText::new(msg)
                    .size(12.0)
                    .color(if *ok { p.success } else { p.danger }),
            );
        }
    }

    fn session_list(&mut self, ui: &mut Ui, theme: &Theme) {
        let p = theme.p;
        if self.sessions.is_empty() {
            ui.add_space(space::M);
            let msg = if self.filter.is_default() {
                wheelsync_coach::content::content()
                    .onboarding
                    .record_prompt
                    .lines
                    .join(" ")
            } else {
                "No sessions match these filters.".to_owned()
            };
            ui.label(RichText::new(msg).color(p.text_dim));
            return;
        }
        let mut clicked = None;
        for row in &self.sessions {
            let selected = self.selected == Some(row.id);
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
            let fill = if selected {
                p.control_active
            } else if resp.hovered() {
                p.control_hover
            } else {
                p.raised
            };
            let painter = ui.painter();
            painter.rect_filled(rect, CornerRadius::same(radius::MEDIUM), fill);
            painter.text(
                pos2(rect.left() + space::M, rect.top() + 13.0),
                egui::Align2::LEFT_CENTER,
                format_date(row.started_at),
                Theme::strong(13.0),
                p.text,
            );
            let busy = self.busy.contains(&row.id);
            let detail = match row.status {
                SessionStatus::Analysed => format!(
                    "{}{} · {} transition{}",
                    filters::kind_prefix(&row.kind),
                    clock(row.duration_s),
                    row.transition_count,
                    if row.transition_count == 1 { "" } else { "s" }
                ),
                _ if busy => format!("{} · analysing…", clock(row.duration_s)),
                SessionStatus::Recording => "recording…".into(),
                SessionStatus::Recorded => format!("{} · not analysed", clock(row.duration_s)),
                SessionStatus::Failed => "failed".into(),
            };
            painter.text(
                pos2(rect.left() + space::M, rect.bottom() - 12.0),
                egui::Align2::LEFT_CENTER,
                detail,
                egui::FontId::proportional(11.5),
                p.text_dim,
            );
            if let Some(avg) = row.overall_score {
                painter.text(
                    pos2(rect.right() - space::M, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{avg:.0}"),
                    Theme::mono(18.0),
                    score_color(theme, avg),
                );
            }
            if resp.clicked() {
                clicked = Some(row.id);
            }
            ui.add_space(2.0);
        }
        if let Some(id) = clicked {
            self.selected = Some(id);
            self.list_read = None;
        }
    }

    fn report_card(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        let p = theme.p;
        ui.spacing_mut().item_spacing.y = space::S;
        let Some(row) = self
            .selected
            .and_then(|id| self.sessions.iter().find(|r| r.id == id))
            .cloned()
        else {
            ui.add_space(space::XL);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Pick a session to see its report card").color(p.text_dim))
            });
            return;
        };
        let busy = self.busy.contains(&row.id);
        let report = self
            .report
            .as_ref()
            .filter(|(id, _)| *id == row.id)
            .map(|(_, r)| r.clone());
        // Header.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.label(
                RichText::new(format_date(row.started_at))
                    .font(Theme::strong(17.0))
                    .color(p.text),
            );
            ui.label(
                RichText::new(format!(
                    "{} · {} Hz · {}-bit",
                    clock(row.duration_s),
                    row.sample_rate,
                    row.bit_depth
                ))
                .size(12.0)
                .color(p.text_faint),
            );
            if let Some(r) = &report
                && let Some(o) = r.overall
            {
                ui.label(
                    RichText::new(format!("{o:.0}"))
                        .font(Theme::mono(20.0))
                        .color(score_color(theme, o)),
                )
                .on_hover_text("Average of the transitions' overall scores");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let idle = !busy && self.active.as_ref().is_none_or(|a| a.id != row.id);
                if ui
                    .add(Pad::new(theme, "Delete").size(70.0, 28.0).enabled(idle))
                    .clicked()
                {
                    self.delete(&row);
                }
                let can_analyse =
                    idle && matches!(
                        row.status,
                        SessionStatus::Recorded | SessionStatus::Analysed
                    ) || row.status == SessionStatus::Failed && row.duration_s > 0.0;
                let label = if row.status == SessionStatus::Analysed {
                    "Re-analyse"
                } else {
                    "Analyse"
                };
                if ui
                    .add(
                        Pad::new(theme, label)
                            .size(96.0, 28.0)
                            .enabled(can_analyse && !busy),
                    )
                    .clicked()
                {
                    self.analyse(&row, settings);
                }
                if let Some(r) = &report
                    && ui
                        .add(Pad::new(theme, "Share card").size(100.0, 28.0))
                        .on_hover_text(
                            "Save a PNG summary (scores, one tip, the date) next to the recording",
                        )
                        .clicked()
                {
                    self.save_share_card(&row, r, theme);
                }
                if let Some(r) = &report
                    && ui
                        .add(
                            Pad::new(theme, "Export MD + PDF")
                                .with_icon(Icon::Download)
                                .size(150.0, 28.0),
                        )
                        .clicked()
                {
                    self.export(&row, r);
                }
                if busy {
                    ui.spinner();
                }
            });
        });
        let Some(report) = report else {
            let msg = match row.status {
                _ if busy => "Analysing…".to_owned(),
                SessionStatus::Recording => "Recording…".to_owned(),
                SessionStatus::Recorded => "Not analysed yet.".to_owned(),
                SessionStatus::Failed => failure_text(&row),
                SessionStatus::Analysed => "Loading…".to_owned(),
            };
            ui.label(RichText::new(msg).color(p.text_dim));
            return;
        };
        if let Some(imp) = &report.import {
            import_banner(ui, theme, imp);
        }
        for n in &report.notes {
            ui.label(RichText::new(n).size(12.0).color(p.warning));
        }
        if let Some(b) = report
            .overall
            .and_then(|o| wheelsync_coach::content::content().set_band(o))
        {
            ui.label(
                RichText::new(&b.headline)
                    .font(Theme::strong(13.0))
                    .color(p.text),
            )
            .on_hover_text(&b.body);
        }
        let focus = wheelsync_coach::curriculum::focus(&row, &report);
        if let Some(f) = &focus {
            self.lesson_banner(ui, theme, f);
        }
        if let Some(plan) = practice::drill_of(&row) {
            drill_results(
                ui,
                theme,
                &plan,
                &DrillResult::score(&plan, &report),
                &report,
            );
        }
        if report.transitions.is_empty() {
            ui.label(
                RichText::new("No transitions found: one track played on its own.")
                    .color(p.text_dim),
            );
        }
        if !report.energy.is_empty() {
            energy_strip(ui, theme, &report);
        }
        let can_play = self.active.is_none() && !self.playing && self.engine.is_some();
        for t in &report.transitions {
            self.transition_card(ui, theme, &row, t, can_play, focus.as_ref());
        }
    }

    /// A lesson session's banner: the lesson, its pass rule, the result, and the
    /// lesson-relevant tips first.
    fn lesson_banner(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        f: &wheelsync_coach::curriculum::Focus,
    ) {
        let p = theme.p;
        Frame::new()
            .fill(p.raised)
            .stroke(Stroke::new(1.0, theme.deck_a))
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(Margin::same(space::M as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = space::XS;
                ui.horizontal(|ui| {
                    caption(ui, theme, "LESSON");
                    ui.label(
                        RichText::new(&f.title)
                            .font(Theme::strong(14.0))
                            .color(p.text),
                    );
                    let (t, c) = if f.attempt.passed {
                        ("PASSED", p.success)
                    } else {
                        ("NOT PASSED YET", p.warning)
                    };
                    ui.label(RichText::new(t).font(Theme::strong(11.0)).color(c));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(Pad::new(theme, "Open in course").size(120.0, 24.0))
                            .clicked()
                        {
                            self.course.open(&f.plan.lesson_id);
                            self.mode = Mode::Course;
                        }
                    });
                });
                ui.label(RichText::new(&f.objective).size(12.5).color(p.text_dim));
                let unit = f.unit;
                ui.label(
                    RichText::new(format!(
                        "{} {}/{} {unit} passed{}",
                        f.pass_rule,
                        f.attempt.passed_units,
                        f.attempt.units.len(),
                        f.attempt
                            .score
                            .map_or(String::new(), |s| format!(" · lesson score {s:.0}"))
                    ))
                    .size(12.0)
                    .color(p.text),
                );
                let names: Vec<String> = f.plan.focus.iter().map(|t| t.label()).collect();
                ui.label(
                    RichText::new(format!("Targets ◆ {}", names.join(", ")))
                        .size(12.0)
                        .color(p.text_dim),
                );
                for tip in &f.tips {
                    coach_tip(ui, theme, tip);
                }
            });
    }

    /// Render the session's share card to `share-card.png` in its directory.
    fn save_share_card(&mut self, row: &SessionRow, report: &SessionReport, theme: &Theme) {
        let card = wheelsync_coach::share::share_card(row, report);
        let path = row.dir.join(wheelsync_coach::share::SHARE_CARD_FILE);
        self.notice = Some(match crate::share_card::save(&card, theme, &path) {
            Ok(()) => (true, format!("Share card saved to {}", path.display())),
            Err(e) => (false, format!("Could not save the share card: {e}")),
        });
    }

    fn transition_card(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        row: &SessionRow,
        t: &TransitionReport,
        can_play: bool,
        focus: Option<&wheelsync_coach::curriculum::Focus>,
    ) {
        let p = theme.p;
        Frame::new()
            .fill(p.raised)
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(Margin::same(space::M as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = space::XS;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} · {}  {}",
                            t.index + 1,
                            clock(t.start_s),
                            t.route()
                        ))
                        .font(Theme::strong(13.0))
                        .color(p.text),
                    );
                    ui.label(
                        RichText::new(format!("{}  →  {}", t.from_track.label, t.to_track.label))
                            .size(12.5)
                            .color(p.text_dim),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(o) = t.overall {
                            ui.label(
                                RichText::new(format!("{o:.0}"))
                                    .font(Theme::mono(18.0))
                                    .color(score_color(theme, o)),
                            );
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                if t.blend { "blend" } else { "cut" },
                                if t.attribution.imported() {
                                    t.attribution.label()
                                } else {
                                    t.mixed_by.label().to_owned()
                                }
                            ))
                            .size(11.5)
                            .color(p.text_faint),
                        );
                    });
                });
                for a in Axis::ALL {
                    let Some(ax) = t.axis(a) else { continue };
                    let targeted = focus.is_some_and(|f| f.targets(a));
                    ui.horizontal(|ui| {
                        // Lesson sessions: the lesson's axes lead in full ink and are
                        // marked in text; the others recede.
                        let label = if targeted {
                            RichText::new(format!("{} ◆", a.label()))
                                .font(Theme::strong(12.0))
                                .color(p.text)
                        } else if focus.is_some() {
                            RichText::new(a.label()).size(12.0).color(p.text_faint)
                        } else {
                            RichText::new(a.label()).size(12.0).color(p.text_dim)
                        };
                        let r = ui.add_sized(vec2(118.0, 18.0), egui::Label::new(label));
                        if targeted {
                            r.on_hover_text("This lesson targets this axis");
                        } else if t.attribution.imported()
                            && let Some(info) =
                                wheelsync_coach::content::content().axis_info(a.key())
                            && !info.imported.is_empty()
                        {
                            r.on_hover_text(&info.imported);
                        }
                        let (frac, color) = match ax.score {
                            Some(s) => (s / 100.0, score_color(theme, s)),
                            None => (0.0, p.text_faint),
                        };
                        progress_bar(ui, theme, frac, vec2(120.0, 6.0), color);
                        ui.add_sized(
                            vec2(30.0, 18.0),
                            egui::Label::new(
                                RichText::new(ax.score.map_or_else(
                                    // Imported: a check with no score is an estimate.
                                    || {
                                        if t.attribution.imported() {
                                            "est.".into()
                                        } else {
                                            "n/a".into()
                                        }
                                    },
                                    |s| format!("{s:.0}"),
                                ))
                                .font(Theme::mono(12.0))
                                .color(color),
                            ),
                        );
                        ui.label(RichText::new(&ax.headline).size(12.0).color(if ax.fault {
                            p.text
                        } else {
                            p.text_faint
                        }));
                    });
                }
                for ax in &t.axes {
                    for f in &ax.findings {
                        ui.label(
                            RichText::new(format!("{}  {}", clock(f.at_s), f.text))
                                .size(12.0)
                                .color(p.text_dim),
                        );
                    }
                    for tip in &ax.tips {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("TIP")
                                    .font(Theme::strong(11.0))
                                    .color(p.success),
                            );
                            ui.label(RichText::new(tip).size(12.5).color(p.text));
                        });
                    }
                }
                let tips = wheelsync_coach::report::coach_tips(t);
                let tips = match focus {
                    Some(f) => wheelsync_coach::curriculum::order_tips(&f.plan, tips),
                    None => tips,
                };
                for c in tips {
                    coach_tip(ui, theme, &c);
                }
                if let Some(k) = &t.key_warning {
                    ui.label(RichText::new(k).size(12.0).color(p.warning));
                }
                ui.add_space(space::XS);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let dur = row.duration_s.max(t.end_s);
                    let (a, b) = (
                        (t.start_s - PREROLL_S).max(0.0),
                        (t.end_s + PREROLL_S).min(dur),
                    );
                    if ui
                        .add(
                            Pad::new(theme, "Play blend")
                                .with_icon(Icon::Play)
                                .size(110.0, 26.0)
                                .enabled(can_play),
                        )
                        .on_hover_text("Play this transition from the recording")
                        .clicked()
                    {
                        let label = format!("transition {}", t.index + 1);
                        self.play_region(&row.dir, a, b, a, label);
                    }
                    for (name, track, pos) in [
                        ("Solo outgoing", &t.from_track, t.from_position_s),
                        ("Solo incoming", &t.to_track, t.to_position_s),
                    ] {
                        let id = track
                            .id
                            .filter(|id| *id != PREVIEW_TRACK_ID && !drills::is_demo(*id));
                        let r = ui
                            .add(
                                Pad::new(theme, name)
                                    .with_icon(Icon::Headphones)
                                    .size(128.0, 26.0)
                                    .enabled(can_play && id.is_some()),
                            )
                            .on_hover_text(format!("{} on its own, from the library", track.label));
                        if r.clicked()
                            && let Some(id) = id
                        {
                            self.play_track(id, pos.unwrap_or(0.0), track.label.clone());
                        }
                    }
                    if ui
                        .add(Pad::new(theme, "Copy").size(60.0, 26.0))
                        .on_hover_text("Copy this transition's scores and next tip as text")
                        .clicked()
                        && let Some(r) = self.report.as_ref().map(|(_, r)| r)
                        && let Some(text) = practice::share_text(r, t.index)
                    {
                        ui.ctx().copy_text(text);
                        self.notice = Some((true, "Copied to the clipboard.".into()));
                    }
                    if let Some(d) = t.drift_point_s {
                        let (a, b) = ((d - 2.0).max(0.0), (d + 2.0 * PREROLL_S).min(dur));
                        if ui
                            .add(
                                Pad::new(theme, "Jump to drift")
                                    .with_icon(Icon::Warning)
                                    .size(124.0, 26.0)
                                    .enabled(can_play),
                            )
                            .on_hover_text(format!("Play from {} (worst drift)", clock(d)))
                            .clicked()
                        {
                            self.play_region(&row.dir, a, b, a, format!("drift at {}", clock(d)));
                        }
                    }
                });
            });
    }
}

/// An imported session's banner: the file, how far the analysis could attribute, the
/// per-source alignment results and the standing hedge.
fn import_banner(ui: &mut Ui, theme: &Theme, imp: &wheelsync_coach::report::ImportSummary) {
    let p = theme.p;
    Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(radius::MEDIUM))
        .inner_margin(Margin::same(space::M as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = space::XS;
            ui.horizontal(|ui| {
                caption(ui, theme, "IMPORTED");
                ui.label(
                    RichText::new(&imp.file_name)
                        .font(Theme::strong(14.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(imp.tier_label())
                        .font(Theme::strong(11.5))
                        .color(if imp.tier >= 2 { p.success } else { p.warning }),
                );
            });
            ui.label(RichText::new(imp.hedge()).size(12.0).color(p.text_dim));
            for s in &imp.sources {
                ui.label(
                    RichText::new(format!("{}: {}", s.label, s.describe()))
                        .size(12.0)
                        .color(if s.used { p.text } else { p.text_faint }),
                );
            }
        });
}

/// Load-and-play: seek and start the deck.
fn play_from(engine: &EngineHandle, deck: DeckId, position_s: f64) {
    engine.control(ControlEvent::Seek { deck, position_s });
    engine.control(ControlEvent::Transport {
        deck,
        action: TransportAction::Play,
    });
}

fn failure_text(row: &SessionRow) -> String {
    match practice::failure_reason(row.summary_json.as_deref()) {
        Some(w) => format!("Failed: {w}"),
        None if row.duration_s > 0.0 => "Analysis failed. Try Analyse again.".into(),
        None => "The app closed while this was recording; it can't be analysed.".into(),
    }
}

pub(crate) fn score_color(theme: &Theme, score: f32) -> Color32 {
    let p = theme.p;
    if score >= 80.0 {
        p.success
    } else if score >= 60.0 {
        p.warning
    } else {
        p.danger
    }
}

/// Loudness through the set (descriptive only, never scored).
fn energy_strip(ui: &mut Ui, theme: &Theme, report: &SessionReport) {
    let p = theme.p;
    caption(ui, theme, "ENERGY (SHORT-TERM LOUDNESS, NOT SCORED)");
    let w = ui.available_width().min(560.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 36.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius::SMALL), p.well);
    let (lo, hi) = report
        .energy
        .iter()
        .fold((f32::MAX, f32::MIN), |(lo, hi), (_, v)| {
            (lo.min(*v), hi.max(*v))
        });
    let span = (hi - lo).max(6.0);
    let dur = report.duration_s.max(1.0);
    let pts: Vec<_> = report
        .energy
        .iter()
        .map(|(t, v)| {
            pos2(
                rect.left() + (*t / dur) as f32 * rect.width(),
                rect.bottom() - 4.0 - (v - lo) / span * (rect.height() - 8.0),
            )
        })
        .collect();
    painter.add(egui::Shape::line(
        pts,
        Stroke::new(1.5, mix(p.text_dim, p.success, 0.4)),
    ));
    for t in &report.transitions {
        let x = rect.left() + (t.start_s / dur) as f32 * rect.width();
        painter.vline(x, rect.y_range(), Stroke::new(1.0, p.border));
    }
    for n in &report.energy_notes {
        ui.label(RichText::new(n).size(12.0).color(p.text_dim));
    }
}

/// Unix seconds now.
pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A content-library tip (title, what happened, fix, drill) on a report card.
fn coach_tip(ui: &mut Ui, theme: &Theme, c: &wheelsync_coach::content::RenderedTip) {
    use wheelsync_coach::content::{Severity, content};
    let p = theme.p;
    let color = match c.severity {
        Severity::Bad => p.danger,
        Severity::Mild => p.warning,
        Severity::Clean => p.success,
    };
    let band = content().band(c.severity).map_or("", |b| b.label.as_str());
    let axis = Axis::from_key(&c.axis).map_or("", Axis::label);
    Frame::new()
        .fill(p.well)
        .corner_radius(CornerRadius::same(radius::SMALL))
        .inner_margin(Margin::same(space::S as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(band.to_uppercase())
                        .font(Theme::strong(10.5))
                        .color(color),
                );
                ui.label(
                    RichText::new(&c.title)
                        .font(Theme::strong(12.5))
                        .color(p.text),
                );
                ui.label(RichText::new(axis).size(11.0).color(p.text_faint));
            });
            ui.label(RichText::new(&c.what_happened).size(12.0).color(p.text_dim));
            ui.label(RichText::new(&c.fix).size(12.5).color(p.text));
            if let Some(d) = &c.drill {
                ui.label(
                    RichText::new(format!("Drill: {d}"))
                        .size(12.0)
                        .color(p.text_dim),
                );
            }
        });
}

/// A drill session's per-rep results.
fn drill_results(
    ui: &mut Ui,
    theme: &Theme,
    plan: &DrillPlan,
    res: &DrillResult,
    report: &SessionReport,
) {
    let p = theme.p;
    caption(ui, theme, &plan.kind.label().to_uppercase());
    ui.label(
        RichText::new(res.summary())
            .font(Theme::strong(13.0))
            .color(p.text),
    );
    ui.label(
        RichText::new(format!(
            "{} → {} · scored on {}",
            plan.out_label,
            plan.in_label,
            plan.kind.scored_on()
        ))
        .size(12.0)
        .color(p.text_faint),
    );
    for r in &res.reps {
        ui.horizontal(|ui| {
            ui.add_sized(
                vec2(52.0, 18.0),
                egui::Label::new(
                    RichText::new(format!("Rep {}", r.rep + 1))
                        .size(12.0)
                        .color(p.text_dim),
                ),
            );
            let (frac, color) = match r.score {
                Some(s) => (s / 100.0, score_color(theme, s)),
                None => (0.0, p.text_faint),
            };
            progress_bar(ui, theme, frac, vec2(140.0, 6.0), color);
            ui.label(
                RichText::new(
                    r.score
                        .map_or("no transition".into(), |s| format!("{s:.0}")),
                )
                .font(Theme::mono(12.0))
                .color(color),
            );
            if r.offset_pct != 0.0 {
                ui.label(
                    RichText::new(format!("{:+.1}%", r.offset_pct))
                        .size(11.5)
                        .color(p.text_faint),
                );
            }
            if r.passed {
                ui.label(
                    RichText::new("PASS")
                        .font(Theme::strong(10.5))
                        .color(p.success),
                );
            }
            if let Some(t) = r.transition.and_then(|i| report.transitions.get(i)) {
                ui.label(
                    RichText::new(clock(t.start_s))
                        .size(11.5)
                        .color(p.text_faint),
                );
            }
        });
    }
    ui.add_space(space::S);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_text_names_the_stored_reason() {
        let row = SessionRow {
            id: 1,
            started_at: 0,
            dir: PathBuf::new(),
            duration_s: 200.0,
            sample_rate: 48_000,
            bit_depth: 16,
            status: SessionStatus::Failed,
            scoring_version: None,
            overall_score: None,
            transition_count: 0,
            analysed_at: None,
            summary_json: Some(practice::error_json(&"no audio")),
            kind: wheelsync_library::KIND_FREE.into(),
            drill_json: None,
            lesson_id: None,
        };
        assert_eq!(failure_text(&row), "Failed: no audio");
    }
}
