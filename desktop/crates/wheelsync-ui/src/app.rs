use crate::autodj_view::AutoDjView;
use crate::coach_view::CoachView;
use crate::icons::{self, Icon};
use crate::library::{DownloadRow, DownloadState, Row, Sort, SortKey, sort_rows};
use crate::settings_view::{DeviceLister, SettingsView};
use crate::theme::{Theme, mix, radius, space};
use crate::waveform::{self as wave, Ballistics, Column, WaveLevels};
use crate::widgets::{
    self, Knob, Markers, Pad, VFader, caption, format_duration_ms, format_time, hfader,
    icon_button, progress_bar, segmented,
};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Id, Layout, Margin, Rect,
    RichText, Sense, Stroke, Ui, pos2, text::LayoutJob, vec2,
};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wheelsync_audio::{EngineHandle, EngineSnapshot, TrackMeta};
use wheelsync_core::*;
use wheelsync_library::tools::Resolution;
use wheelsync_library::{
    AnalysisStatus, DownloadEvent, FetchError, Library, YouTubeBackend, YtError, YtSearchResult,
    fetch_youtube_track_cancellable,
};
use wheelsync_link::instant::{InstantDeps, InstantEvent, start_instant_play};
use wheelsync_link::services::load_library_track;
use wheelsync_link::{LinkStatus, LinkStatusHandle};

/// [`WaveLevels`] of a deck's detail and overview waveforms, keyed by the waveform data it
/// was measured from: an instant-play stream swaps in its analysed waveforms later (a new
/// `TrackMeta`), which re-measures.
struct LevelsCache {
    key: (u64, usize, usize, usize),
    detail: WaveLevels,
    overview: WaveLevels,
}

impl LevelsCache {
    fn key(m: &TrackMeta) -> (u64, usize, usize, usize) {
        (
            m.track_id,
            m.detail.bins.as_ptr() as usize,
            m.detail.bins.len(),
            m.overview.bins.len(),
        )
    }
}

/// Main waveform lane height bounds (each of the two stacked lanes).
const LANE_MIN_H: f32 = 36.0;
const LANE_MAX_H: f32 = 130.0;
/// Height a deck panel needs below the main waveform (header, overview, platter row, FX).
const DECK_MIN_H: f32 = 452.0;
/// Largest platter diameter.
const PLATTER_MAX_D: f32 = 180.0;
/// Inner margin of the main waveform card.
const MAIN_WAVE_PAD: f32 = 4.0;

/// Audio output as started by the binary.
#[derive(Debug, Clone)]
pub struct AudioInfo {
    /// e.g. "MacBook Pro Speakers, 48000 Hz, 2 ch" or "silent output (no audio device)…".
    pub status: String,
    /// Device name, `None` for the silent fallback.
    pub device: Option<String>,
    pub sample_rate: u32,
    /// Buffer the device accepted, `None` = device default.
    pub buffer_frames: Option<u32>,
}

impl AudioInfo {
    /// Silent output (tests, screenshots).
    pub fn silent(sample_rate: u32) -> Self {
        AudioInfo {
            status: format!("silent null output, {sample_rate} Hz"),
            device: None,
            sample_rate,
            buffer_frames: None,
        }
    }
}

/// Everything the UI needs from the rest of the app.
#[derive(Clone)]
pub struct UiDeps {
    pub engine: EngineHandle,
    pub library: Arc<Mutex<Library>>,
    pub youtube: Arc<dyn YouTubeBackend>,
    pub music_dir: PathBuf,
    pub link: Option<LinkStatusHandle>,
    pub audio: AudioInfo,
    /// Why YouTube search/download can't work (missing programs and where they were
    /// looked for), shown in the YouTube panel.
    pub tools_notice: Option<String>,
    /// Where yt-dlp/ffmpeg/ffprobe were found at startup (Settings "detected" badges).
    pub tools: Vec<Resolution>,
    /// The settings file (`tools.conf` in the data directory).
    pub settings_file: PathBuf,
    pub list_audio_devices: DeviceLister,
    /// The Auto-DJ service; `None` hides its controls behind a notice.
    pub autodj: Option<wheelsync_autodj::AutoDj>,
}

enum UiEvent {
    YtResults(Result<Vec<YtSearchResult>, String>),
    Download {
        id: u32,
        update: DownloadUpdate,
    },
    Loaded {
        deck: DeckId,
        result: Result<String, String>,
    },
    Instant {
        id: u32,
        event: InstantEvent,
    },
}

enum DownloadUpdate {
    Progress { percent: f32, bytes: Option<u64> },
    Converting,
    Done(String),
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Library,
    YouTube,
    AutoDj,
    Coach,
}

/// How often the track list is read again while listed tracks are being analysed.
const ANALYSIS_REFRESH: Duration = Duration::from_secs(1);
const TOAST_TTL: Duration = Duration::from_secs(6);
const MIXER_WIDTH: f32 = 300.0;
const TOP_BAR_HEIGHT: f32 = 52.0;
const ROW_HEIGHT: f32 = 32.0;

/// Minimum window size: below this the deck controls would overlap.
pub const MIN_WINDOW: [f32; 2] = [1180.0, 760.0];
pub const DEFAULT_WINDOW: [f32; 2] = [1440.0, 900.0];

struct Toast {
    text: String,
    error: bool,
    at: Instant,
}

pub struct WheelsyncApp {
    deps: UiDeps,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    theme: Theme,
    applied_accents: Option<crate::theme::Accents>,
    settings: SettingsView,
    autodj: AutoDjView,
    coach: CoachView,

    tab: Tab,
    search: String,
    last_search: Option<String>,
    library_read_at: Instant,
    rows: Vec<Row>,
    total_tracks: u32,
    sort: Sort,
    selected: Option<i64>,
    focus_youtube: bool,

    yt_query: String,
    yt_busy: bool,
    yt_searched: bool,
    yt_results: Vec<YtSearchResult>,
    yt_error: Option<String>,
    downloads: Vec<DownloadRow>,
    next_download: u32,

    toast: Option<Toast>,
    loading: [Option<String>; NUM_DECKS],

    /// Local copies edited by widgets; refreshed from the engine when not dragging.
    mixer: MixerState,
    pitch: [f32; NUM_DECKS],
    pitch_range: [u8; NUM_DECKS],
    fx_amount: [f32; NUM_DECKS],
    fx_beats: [f32; NUM_DECKS],
    cue_held: [bool; NUM_DECKS],
    jog_touched: [bool; NUM_DECKS],

    /// Reused every frame (no per-frame waveform allocations).
    overview_cols: [Vec<Column>; NUM_DECKS],
    zoom_cols: [Vec<Column>; NUM_DECKS],
    /// Display normalisation per deck, measured once per waveform (see [`LevelsCache`]).
    wave_levels: [Option<Arc<LevelsCache>>; NUM_DECKS],
    deck_meters: [Ballistics; NUM_DECKS],
    master_meters: [Ballistics; 2],
    last_frame: Option<Instant>,

    last_controller: Option<String>,
    pin_hidden: Option<String>,
    link_preview: Option<LinkStatus>,
}

impl WheelsyncApp {
    pub fn new(cc: &eframe::CreationContext<'_>, deps: UiDeps) -> Self {
        Self::with_context(&cc.egui_ctx, deps)
    }

    /// Build the app against any egui context (the window's, or an offscreen one).
    pub fn with_context(ctx: &egui::Context, deps: UiDeps) -> Self {
        let (tx, rx) = channel();
        let snap = deps.engine.snapshot();
        let settings = SettingsView::new(deps.settings_file.clone());
        let autodj = AutoDjView::new(deps.autodj.clone());
        let coach = CoachView::new(
            Some(deps.engine.clone()),
            deps.library.clone(),
            sessions_dir(&deps.settings_file),
        );
        let mut app = WheelsyncApp {
            autodj,
            coach,
            tx,
            rx,
            theme: Theme::default(),
            applied_accents: None,
            settings,
            tab: Tab::Library,
            search: String::new(),
            last_search: None,
            library_read_at: Instant::now(),
            rows: vec![],
            total_tracks: 0,
            sort: Sort::default(),
            selected: None,
            focus_youtube: false,
            yt_query: String::new(),
            yt_busy: false,
            yt_searched: false,
            yt_results: vec![],
            yt_error: None,
            downloads: vec![],
            next_download: 1,
            toast: None,
            loading: [None, None],
            mixer: snap.mixer,
            pitch: [0.0; NUM_DECKS],
            pitch_range: [8; NUM_DECKS],
            fx_amount: [0.5; NUM_DECKS],
            fx_beats: [1.0; NUM_DECKS],
            cue_held: [false; NUM_DECKS],
            jog_touched: [false; NUM_DECKS],
            overview_cols: [Vec::new(), Vec::new()],
            zoom_cols: [Vec::new(), Vec::new()],
            wave_levels: [None, None],
            deck_meters: [Ballistics::default(); NUM_DECKS],
            master_meters: [Ballistics::default(); 2],
            last_frame: None,
            last_controller: None,
            pin_hidden: None,
            link_preview: None,
            deps,
        };
        app.apply_theme(ctx);
        app
    }

    /// Show a fixed Link status instead of the live one (screenshots and previews).
    #[doc(hidden)]
    pub fn preview_link_status(&mut self, status: LinkStatus) {
        self.link_preview = Some(status);
    }

    /// Preview helpers for screenshots: put text in the search boxes / open a screen.
    #[doc(hidden)]
    pub fn preview_youtube(&mut self, query: &str, results: Vec<YtSearchResult>) {
        self.tab = Tab::YouTube;
        self.yt_query = query.into();
        self.yt_results = results;
        self.yt_searched = true;
    }

    #[doc(hidden)]
    pub fn preview_download(&mut self, label: &str, percent: f32, bytes_per_s: f64) {
        let id = self.next_download;
        self.next_download += 1;
        let mut row = DownloadRow::new(id, String::new(), label.into());
        row.state = DownloadState::Downloading;
        row.percent = percent;
        row.speed_text = widgets::format_speed(bytes_per_s);
        self.downloads.push(row);
    }

    #[doc(hidden)]
    pub fn preview_settings(&mut self) {
        self.settings.open();
    }

    /// Open the Auto-DJ tab showing a fixed status.
    #[doc(hidden)]
    pub fn preview_autodj(&mut self, status: wheelsync_autodj::AutoDjStatus) {
        self.tab = Tab::AutoDj;
        self.autodj.preview(status);
    }

    /// Open the Coach tab showing fixed sessions and the first one's report.
    #[doc(hidden)]
    pub fn preview_coach(
        &mut self,
        sessions: Vec<wheelsync_library::SessionRow>,
        report: wheelsync_coach::SessionReport,
    ) {
        self.tab = Tab::Coach;
        self.coach.preview(sessions, report);
    }

    /// Open the Coach tab on one of its modes: `sessions`, `drills`, `progress`.
    #[doc(hidden)]
    pub fn preview_coach_mode(&mut self, mode: &str) {
        self.tab = Tab::Coach;
        self.coach.preview_mode(mode);
    }

    /// Scroll the Coach report card to `y` points.
    #[doc(hidden)]
    pub fn preview_coach_scroll(&mut self, y: f32) {
        self.coach.preview_scroll = Some(y);
    }

    /// Open the Coach's "Import a mix" dialog on `dir` with a selection.
    #[doc(hidden)]
    pub fn preview_import(&mut self, dir: PathBuf, mix: PathBuf, sources: Vec<PathBuf>) {
        self.tab = Tab::Coach;
        self.coach.preview_import(dir, mix, sources);
    }

    /// Open the guided first mix walkthrough (its first step).
    #[doc(hidden)]
    pub fn preview_guided(&mut self) {
        self.coach.preview_guided();
    }

    #[doc(hidden)]
    pub fn preview_select(&mut self, track_id: i64) {
        self.selected = Some(track_id);
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let accents = self.settings.accents();
        if self.applied_accents != Some(accents) {
            self.theme = Theme::new(accents.0, accents.1);
            self.theme.apply(ctx);
            self.applied_accents = Some(accents);
        }
    }

    fn control(&self, ev: ControlEvent) {
        self.deps.engine.control(ev);
    }

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    fn link_status(&self) -> Option<LinkStatus> {
        if let Some(s) = &self.link_preview {
            return Some(s.clone());
        }
        self.deps.link.as_ref().map(|l| l.status())
    }

    fn refresh_library(&mut self, force: bool) {
        let analysed_since = self.library_read_at.elapsed() >= ANALYSIS_REFRESH
            && self
                .rows
                .iter()
                .any(|r| r.track.analysis_status == AnalysisStatus::Pending);
        if !force && !analysed_since && self.last_search.as_deref() == Some(self.search.as_str()) {
            return;
        }
        let result = self
            .deps
            .library
            .lock()
            .unwrap()
            .search(&self.search, 0, 500);
        match result {
            Ok((tracks, total)) => {
                self.rows = tracks.into_iter().map(Row::new).collect();
                sort_rows(&mut self.rows, self.sort);
                self.total_tracks = total;
            }
            Err(e) => self.notify(format!("Library error: {e}"), true),
        }
        self.last_search = Some(self.search.clone());
        self.library_read_at = Instant::now();
    }

    fn load(&mut self, deck: DeckId, track_id: i64, title: &str) {
        let (engine, library, tx) = (
            self.deps.engine.clone(),
            self.deps.library.clone(),
            self.tx.clone(),
        );
        self.loading[deck.index()] = Some(title.to_owned());
        std::thread::spawn(move || {
            let result = load_library_track(&engine, &library, deck, track_id as u64)
                .map(|m| m.title.clone())
                .map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::Loaded { deck, result });
        });
    }

    /// Deck for a double-clicked track: the first one that isn't playing (A first).
    fn free_deck(snap: &EngineSnapshot) -> DeckId {
        DeckId::ALL
            .into_iter()
            .find(|d| !snap.decks[d.index()].playing)
            .unwrap_or(DeckId::A)
    }

    fn yt_search(&mut self, ctx: &egui::Context) {
        let (yt, tx, q, ctx) = (
            self.deps.youtube.clone(),
            self.tx.clone(),
            self.yt_query.clone(),
            ctx.clone(),
        );
        self.yt_busy = true;
        self.yt_searched = true;
        self.yt_error = None;
        std::thread::spawn(move || {
            let r = yt.search(&q, 15).map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::YtResults(r));
            ctx.request_repaint();
        });
    }

    fn start_download(&mut self, url: String, label: String, ctx: &egui::Context) {
        let id = self.next_download;
        self.next_download += 1;
        let row = DownloadRow::new(id, url.clone(), label);
        let cancel = row.cancel.clone();
        self.downloads.push(row);
        let (yt, lib, dir, tx, ctx) = (
            self.deps.youtube.clone(),
            self.deps.library.clone(),
            self.deps.music_dir.clone(),
            self.tx.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let send = |update| {
                let _ = tx.send(UiEvent::Download { id, update });
                ctx.request_repaint();
            };
            let mut on_progress = |ev: DownloadEvent| match ev {
                DownloadEvent::Progress {
                    percent,
                    downloaded_bytes,
                    ..
                } => send(DownloadUpdate::Progress {
                    percent,
                    bytes: downloaded_bytes,
                }),
                DownloadEvent::Converting => send(DownloadUpdate::Converting),
            };
            let r = fetch_youtube_track_cancellable(
                yt.as_ref(),
                &lib,
                &url,
                &dir,
                &mut on_progress,
                &cancel,
            );
            match r {
                Ok(t) => send(DownloadUpdate::Done(if t.artist.is_empty() {
                    t.title
                } else {
                    format!("{} – {}", t.artist, t.title)
                })),
                Err(FetchError::YouTube(YtError::Cancelled)) => send(DownloadUpdate::Cancelled),
                Err(e) => send(DownloadUpdate::Failed(e.to_string())),
            }
        });
    }

    /// Play `url` on `deck` while it downloads into the library.
    fn start_instant(&mut self, url: String, label: String, deck: DeckId, ctx: &egui::Context) {
        let id = self.next_download;
        self.next_download += 1;
        let deps = InstantDeps::new(
            self.deps.engine.clone(),
            self.deps.library.clone(),
            self.deps.youtube.clone(),
            self.deps.music_dir.clone(),
        );
        let (tx, ctx) = (Mutex::new(self.tx.clone()), ctx.clone());
        let session = start_instant_play(deps, deck, url.clone(), move |event| {
            let _ = tx.lock().unwrap().send(UiEvent::Instant { id, event });
            ctx.request_repaint();
        });
        let mut row = DownloadRow::new(id, url, label);
        row.note = Some(format!("deck {deck} · resolving…"));
        row.instant = Some(session);
        self.downloads.push(row);
    }

    fn instant_event(&mut self, id: u32, event: InstantEvent) {
        let Some(row) = self.downloads.iter_mut().find(|d| d.id == id) else {
            return;
        };
        let deck = row.instant.as_ref().map(|s| s.deck());
        let on_deck = |text: &str| match deck {
            Some(d) => Some(format!("deck {d} · {text}")),
            None => Some(text.to_owned()),
        };
        let mut refresh = false;
        match event {
            InstantEvent::Resolving => row.note = on_deck("resolving…"),
            InstantEvent::Buffering { .. } => row.note = on_deck("buffering…"),
            InstantEvent::Playing { .. } => {
                row.state = DownloadState::Downloading;
                row.note = on_deck("streaming · downloading");
            }
            InstantEvent::FromLibrary { .. } => {
                row.percent = 100.0;
                row.state = DownloadState::Done(row.label.clone());
                row.note = on_deck("playing from the library");
            }
            InstantEvent::StreamFailed(e) => {
                row.note = Some(format!("can't stream ({e}); downloading"));
            }
            InstantEvent::DownloadQueued => row.note = on_deck("streaming · download queued"),
            InstantEvent::Download(DownloadEvent::Progress {
                percent,
                downloaded_bytes,
                ..
            }) => {
                row.state = DownloadState::Downloading;
                row.percent = percent;
                if let Some(b) = downloaded_bytes {
                    row.speed.update(Instant::now(), b);
                    row.speed_text = row.speed.text();
                }
                row.note = on_deck(&format!("streaming · download {percent:.0}%"));
            }
            InstantEvent::Download(DownloadEvent::Converting) => {
                row.state = DownloadState::Converting;
                row.note = on_deck("streaming · extracting audio…");
            }
            InstantEvent::Switched { .. } => {
                row.percent = 100.0;
                row.state = DownloadState::Done(row.label.clone());
                row.note = on_deck("downloaded · playing the file");
                refresh = true;
            }
            InstantEvent::DownloadDone { loaded, .. } => {
                row.percent = 100.0;
                row.state = DownloadState::Done(row.label.clone());
                row.note = Some(if loaded {
                    "downloaded · loaded on the deck".into()
                } else {
                    "downloaded".into()
                });
                refresh = true;
            }
            InstantEvent::DownloadFailed(e) => {
                row.note = Some(format!("download failed · {e}"));
                row.state = DownloadState::Failed(e);
            }
            InstantEvent::DownloadCancelled => {
                row.note = None;
                row.state = DownloadState::Cancelled;
            }
        }
        if row.state.finished() && row.finished_at.is_none() {
            row.finished_at = Some(Instant::now());
        }
        if refresh {
            self.refresh_library(true);
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::YtResults(r) => {
                    self.yt_busy = false;
                    match r {
                        Ok(v) => self.yt_results = v,
                        Err(e) => self.yt_error = Some(e),
                    }
                }
                UiEvent::Download { id, update } => {
                    let mut refresh = false;
                    if let Some(row) = self.downloads.iter_mut().find(|d| d.id == id) {
                        match update {
                            DownloadUpdate::Progress { percent, bytes } => {
                                row.state = DownloadState::Downloading;
                                row.percent = percent;
                                if let Some(b) = bytes {
                                    row.speed.update(Instant::now(), b);
                                    row.speed_text = row.speed.text();
                                }
                            }
                            DownloadUpdate::Converting => row.state = DownloadState::Converting,
                            DownloadUpdate::Done(t) => {
                                row.percent = 100.0;
                                row.state = DownloadState::Done(t);
                                refresh = true;
                            }
                            DownloadUpdate::Failed(e) => row.state = DownloadState::Failed(e),
                            DownloadUpdate::Cancelled => row.state = DownloadState::Cancelled,
                        }
                        if row.state.finished() {
                            row.finished_at = Some(Instant::now());
                        }
                    }
                    if refresh {
                        self.refresh_library(true);
                    }
                }
                UiEvent::Instant { id, event } => self.instant_event(id, event),
                UiEvent::Loaded { deck, result } => {
                    self.loading[deck.index()] = None;
                    match result {
                        Ok(_) => {}
                        Err(e) => self.notify(format!("Deck {deck}: {e}"), true),
                    }
                    self.refresh_library(true); // BPM may have been analysed
                }
            }
        }
    }

    fn sync_from_engine(&mut self, snap: &EngineSnapshot, dragging: bool) {
        if dragging {
            return;
        }
        self.mixer = snap.mixer;
        for d in DeckId::ALL {
            let s = &snap.decks[d.index()];
            self.pitch[d.index()] = s.pitch_position;
            self.pitch_range[d.index()] = s.pitch_range_pct;
        }
    }

    fn update_meters(&mut self, snap: &EngineSnapshot) {
        let now = Instant::now();
        let dt = self
            .last_frame
            .map_or(0.033, |t| now.saturating_duration_since(t).as_secs_f32());
        self.last_frame = Some(now);
        for d in DeckId::ALL {
            self.deck_meters[d.index()].update(snap.meters.deck[d.index()], dt);
        }
        self.master_meters[0].update(snap.meters.master_l, dt);
        self.master_meters[1].update(snap.meters.master_r, dt);
    }

    // ================================================================ frame

    /// Draw one frame into `ui` (the whole window).
    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.apply_theme(&ctx);
        self.drain_events();
        let snap = self.deps.engine.snapshot();
        let dragging = ctx.input(|i| i.pointer.any_down());
        self.autodj.refresh(dragging);
        self.coach.refresh(self.settings.coach());
        if self.coach.take_focus() {
            self.tab = Tab::Coach;
        }
        self.sync_from_engine(&snap, dragging);
        self.update_meters(&snap);
        self.refresh_library(false);
        let now = Instant::now();
        self.downloads.retain(|d| d.visible(now));
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.at.elapsed() > TOAST_TTL * if t.error { 2 } else { 1 })
        {
            self.toast = None;
        }
        let theme = self.theme;
        let p = theme.p;
        let link = self.link_status();

        egui::Panel::top("topbar")
            .exact_size(TOP_BAR_HEIGHT)
            .frame(
                Frame::new()
                    .fill(p.panel)
                    .inner_margin(Margin::symmetric(space::L as i8, 0))
                    .stroke(Stroke::new(1.0, p.border)),
            )
            .show(ui, |ui| self.top_bar(ui, link.as_ref()));
        egui::Panel::bottom("library")
            .resizable(true)
            .default_size(220.0)
            .size_range(190.0..=640.0)
            .show_separator_line(false)
            .frame(Frame::new().fill(p.bg).inner_margin(Margin {
                left: space::M as i8,
                right: space::M as i8,
                top: 0,
                bottom: space::M as i8,
            }))
            .show(ui, |ui| {
                card(&theme).show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    self.library_panel(ui, &ctx, &snap);
                });
            });
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(space::M))
            .show(ui, |ui| self.decks_and_mixer(ui, &snap));
        let coach_settings = *self.settings.coach();
        self.coach.guided_overlay(&ctx, &theme, &coach_settings);

        let out = self.settings.show(
            &ctx,
            &theme,
            &self.deps.tools,
            &self.deps.audio,
            &self.deps.list_audio_devices,
        );
        if out.theme_changed {
            self.apply_theme(&ctx);
        }
        self.pairing_dialog(&ctx, link.as_ref());
        // Playheads, platters and meters move continuously while anything plays; idle, a
        // slower tick still catches iPad-driven changes and download progress.
        let busy = snap.decks.iter().any(|d| d.playing) || dragging;
        ctx.request_repaint_after(Duration::from_millis(if busy { 16 } else { 50 }));
    }

    // ================================================================ top bar

    fn top_bar(&mut self, ui: &mut Ui, link: Option<&LinkStatus>) {
        let theme = self.theme;
        let p = theme.p;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = space::M;
            // Wordmark: two deck-coloured bars and the name.
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 18.0), Sense::hover());
            ui.painter().rect_filled(
                Rect::from_min_size(r.min, vec2(5.0, 18.0)),
                CornerRadius::same(2),
                theme.deck_a,
            );
            ui.painter().rect_filled(
                Rect::from_min_size(r.min + vec2(8.0, 4.0), vec2(5.0, 14.0)),
                CornerRadius::same(2),
                theme.deck_b,
            );
            ui.label(
                RichText::new("WHEELSYNC")
                    .font(Theme::strong(14.0))
                    .color(p.text)
                    .extra_letter_spacing(2.0),
            );
            divider(ui, &theme);
            self.connection_status(ui, link);
            if self.autodj.status().is_some_and(|s| s.enabled()) {
                divider(ui, &theme);
                if self.autodj.top_bar_chip(ui, &theme) {
                    self.tab = Tab::AutoDj;
                }
            }
            if let Some(t) = self.coach.elapsed_s() {
                divider(ui, &theme);
                let r = ui
                    .add(
                        egui::Label::new(
                            RichText::new(format!("● REC {}", wheelsync_coach::report::clock(t)))
                                .font(Theme::mono(13.0))
                                .color(p.danger),
                        )
                        .sense(Sense::click()),
                    )
                    .on_hover_text("Recording a practice mix: open Coach");
                if r.clicked() {
                    self.tab = Tab::Coach;
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                if icon_button(ui, &theme, Icon::Settings, 32.0)
                    .on_hover_text("Settings")
                    .clicked()
                {
                    self.settings.open();
                }
                divider(ui, &theme);
                let audio_ok = self.deps.audio.device.is_some();
                let audio_text = self
                    .deps
                    .audio
                    .device
                    .clone()
                    .unwrap_or_else(|| "No audio device (silent)".into());
                ui.label(RichText::new(audio_text).size(12.0).color(if audio_ok {
                    p.text_dim
                } else {
                    p.warning
                }))
                .on_hover_text(&self.deps.audio.status);
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                icons::paint(
                    ui.painter(),
                    r,
                    Icon::Speaker,
                    if audio_ok { p.text_dim } else { p.warning },
                );
                if self.settings.restart_pending() {
                    divider(ui, &theme);
                    ui.label(
                        RichText::new("Restart to apply new settings")
                            .size(12.0)
                            .color(p.warning),
                    );
                }
                if let Some(t) = &self.toast {
                    divider(ui, &theme);
                    let col = if t.error { p.danger } else { p.text_dim };
                    let galley = ui.painter().layout(
                        t.text.clone(),
                        Theme::body(12.0),
                        col,
                        ui.available_width().min(420.0),
                    );
                    ui.add(egui::Label::new(galley).truncate());
                }
            });
        });
    }

    fn connection_status(&mut self, ui: &mut Ui, link: Option<&LinkStatus>) {
        let theme = self.theme;
        let p = theme.p;
        let Some(st) = link else {
            status_dot(ui, p.text_faint);
            ui.label(RichText::new("iPad link off").color(p.text_dim));
            return;
        };
        let active = st.active_device().map(str::to_owned);
        if let Some(name) = &active {
            self.last_controller = Some(name.clone());
        }
        let addr = st.local_addr.map(|a| a.to_string()).unwrap_or_default();
        match (&active, &st.pin_to_display, &self.last_controller) {
            (Some(name), _, _) => {
                status_dot(ui, p.success);
                ui.label(RichText::new(name).font(Theme::strong(13.0)).color(p.text));
                ui.label(RichText::new("in control").size(12.0).color(p.text_dim));
            }
            (None, Some(pin), _) => {
                status_dot(ui, p.warning);
                if ui
                    .add(
                        egui::Label::new(
                            RichText::new(format!("Pairing — PIN {pin}"))
                                .font(Theme::strong(13.0))
                                .color(p.warning),
                        )
                        .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    self.pin_hidden = None;
                }
            }
            (None, None, Some(last)) => {
                status_dot(ui, p.warning);
                ui.label(
                    RichText::new(format!("Waiting for {last} to reconnect…")).color(p.text_dim),
                );
            }
            (None, None, None) => {
                status_dot(ui, p.text_faint);
                ui.label(RichText::new("No iPad connected").color(p.text_dim));
                ui.label(
                    RichText::new("Open Wheelsync on the iPad, same Wi-Fi")
                        .size(12.0)
                        .color(p.text_faint),
                );
            }
        }
        let viewers = st.viewers();
        if !viewers.is_empty() {
            ui.label(
                RichText::new(format!("+{} viewing", viewers.len()))
                    .size(12.0)
                    .color(p.text_faint),
            )
            .on_hover_text(viewers.join(", "));
        }
        let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
        icons::paint(ui.painter(), r, Icon::Link, p.text_faint);
        resp.on_hover_text(format!(
            "Link server ws://{addr} · mDNS {}\nLatency isn't measured by the desktop yet.",
            if st.mdns_active { "on" } else { "off" }
        ));
    }

    fn pairing_dialog(&mut self, ctx: &egui::Context, link: Option<&LinkStatus>) {
        let Some(pin) = link.and_then(|s| s.pin_to_display.clone()) else {
            self.pin_hidden = None;
            return;
        };
        if self.pin_hidden.as_deref() == Some(pin.as_str()) || self.settings.open {
            return;
        }
        let theme = self.theme;
        let p = theme.p;
        let device = link
            .and_then(|s| s.clients.iter().find(|c| !c.paired))
            .map(|c| c.device_name.clone());
        let frame = Frame::new()
            .fill(p.raised)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(radius::LARGE))
            .inner_margin(space::XL);
        let resp = egui::Modal::new(Id::unique("pairing"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Pair your iPad")
                            .font(Theme::strong(20.0))
                            .color(p.text),
                    );
                    ui.add_space(space::XS);
                    let who = device.as_deref().unwrap_or("The iPad");
                    ui.label(
                        RichText::new(format!("{who} wants to connect. Enter this PIN on it:"))
                            .color(p.text_dim),
                    );
                    ui.add_space(space::L);
                    let digits: Vec<char> = pin.chars().collect();
                    let w = 52.0;
                    let total = digits.len() as f32 * (w + space::S) - space::S;
                    let (rect, _) = ui.allocate_exact_size(vec2(total, 64.0), Sense::hover());
                    for (i, ch) in digits.iter().enumerate() {
                        let r = Rect::from_min_size(
                            pos2(rect.left() + i as f32 * (w + space::S), rect.top()),
                            vec2(w, 64.0),
                        );
                        ui.painter()
                            .rect_filled(r, CornerRadius::same(radius::MEDIUM), p.well);
                        ui.painter().rect_stroke(
                            r,
                            CornerRadius::same(radius::MEDIUM),
                            Stroke::new(1.0, p.border),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            ch,
                            Theme::mono(34.0),
                            p.text,
                        );
                    }
                    ui.add_space(space::L);
                    ui.label(
                        RichText::new("The PIN is only needed the first time.")
                            .small()
                            .color(p.text_faint),
                    );
                    ui.add_space(space::M);
                    ui.add(Pad::new(&theme, "Hide").size(96.0, 32.0)).clicked()
                })
                .inner
            });
        if resp.inner || resp.should_close() {
            self.pin_hidden = Some(pin);
        }
    }

    // ================================================================ decks + mixer

    fn decks_and_mixer(&mut self, ui: &mut Ui, snap: &EngineSnapshot) {
        let gap = space::M;
        ui.spacing_mut().item_spacing.y = gap;
        // The main waveform takes what the decks don't need, within sensible bounds.
        let lane_h = ((ui.available_height() - DECK_MIN_H - gap - 2.0 * MAIN_WAVE_PAD - 4.0) / 2.0)
            .clamp(LANE_MIN_H, LANE_MAX_H);
        self.main_waveform(ui, snap, lane_h);
        let avail = ui.available_size();
        let deck_w = ((avail.x - MIXER_WIDTH - 2.0 * gap) / 2.0).max(360.0);
        let h = avail.y;
        let theme = self.theme;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (i, slot) in [Some(DeckId::A), None, Some(DeckId::B)]
                .into_iter()
                .enumerate()
            {
                let w = if slot.is_some() { deck_w } else { MIXER_WIDTH };
                let _ = i;
                ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Min), |ui| {
                    card(&theme).show(ui, |ui| {
                        let inner =
                            vec2(w, h) - vec2(2.0 * space::M, 2.0 * space::M) - vec2(2.0, 2.0);
                        ui.set_min_size(inner);
                        ui.set_max_size(inner);
                        match slot {
                            Some(d) => self.deck_panel(ui, d, &snap.decks[d.index()]),
                            None => self.mixer_panel(ui),
                        }
                    });
                });
            }
        });
    }

    /// The deck's loaded track metadata, if it matches what the engine reports as loaded.
    fn meta(&self, deck: DeckId, s: &DeckState) -> Option<Arc<TrackMeta>> {
        self.deps
            .engine
            .track_meta(deck)
            .filter(|m| Some(m.track_id) == s.track_id)
    }

    /// Display normalisation for a deck's waveforms, measured once per waveform.
    fn levels(&mut self, deck: DeckId, m: &TrackMeta) -> Arc<LevelsCache> {
        let key = LevelsCache::key(m);
        let slot = &mut self.wave_levels[deck.index()];
        match slot {
            Some(c) if c.key == key => c.clone(),
            _ => slot
                .insert(Arc::new(LevelsCache {
                    key,
                    detail: WaveLevels::measure(&m.detail.bins),
                    overview: WaveLevels::measure(&m.overview.bins),
                }))
                .clone(),
        }
    }

    /// The main scrolling waveform: both decks stacked on one real-time scale (each lane
    /// shows `ZOOM_WINDOW_S × tempo` of its track), so synced beat grids line up across
    /// the lanes, with one playhead through both. Mirrors the iPad's waveform band.
    fn main_waveform(&mut self, ui: &mut Ui, snap: &EngineSnapshot, lane_h: f32) {
        let theme = self.theme;
        let p = theme.p;
        let gap = 2.0;
        Frame::new()
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(radius::LARGE))
            .inner_margin(MAIN_WAVE_PAD)
            .show(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), 2.0 * lane_h + gap),
                    Sense::hover(),
                );
                let painter = ui.painter_at(rect);
                for deck in [DeckId::A, DeckId::B] {
                    let i = deck.index();
                    let s = &snap.decks[i];
                    let meta = self.meta(deck, s);
                    let cache = meta.as_deref().map(|m| self.levels(deck, m));
                    let unmeasured = WaveLevels::default();
                    let levels = cache.as_deref().map_or(&unmeasured, |c| &c.detail);
                    let (bins, spb, sr) = meta
                        .as_deref()
                        .map(|m| {
                            (
                                m.detail.bins.as_slice(),
                                m.detail.samples_per_bin,
                                m.sample_rate,
                            )
                        })
                        .unwrap_or((&[], 1, 1));
                    let lane = widgets::Lane {
                        label: if deck == DeckId::A { "A" } else { "B" },
                        accent: theme.deck(deck),
                        bins,
                        levels,
                        samples_per_bin: spb,
                        sample_rate: sr,
                        position_s: s.position_s,
                        window_s: wave::ZOOM_WINDOW_S * s.tempo_ratio.clamp(0.25, 4.0) as f64,
                        grid: (s.original_bpm, s.beat_offset_s),
                        markers: markers(s),
                    };
                    let top = rect.top() + i as f32 * (lane_h + gap);
                    let lane_rect = Rect::from_x_y_ranges(rect.x_range(), top..=top + lane_h);
                    widgets::wave_lane(&painter, lane_rect, &theme, &lane, &mut self.zoom_cols[i]);
                }
                if snap.decks.iter().any(|d| d.track_id.is_some()) {
                    let x = painter.round_to_pixel_center(rect.center().x);
                    painter.vline(x, rect.y_range(), Stroke::new(2.0, p.text));
                }
            });
    }

    fn deck_panel(&mut self, ui: &mut Ui, deck: DeckId, s: &DeckState) {
        let theme = self.theme;
        let p = theme.p;
        let i = deck.index();
        let accent = theme.deck(deck);
        let loaded = s.track_id.is_some();
        let meta = self.meta(deck, s);
        ui.spacing_mut().item_spacing = vec2(space::S, space::S);

        // ---- header
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
            ui.painter()
                .rect_filled(r, CornerRadius::same(radius::MEDIUM), accent);
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                deck.to_string(),
                Theme::strong(18.0),
                theme.on_accent(),
            );
            let right_w = 210.0;
            let title_w = (ui.available_width() - right_w).max(60.0);
            ui.allocate_ui_with_layout(vec2(title_w, 36.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let (title, artist) = match (&self.loading[i], &meta) {
                    (Some(t), _) => (format!("Loading {t}…"), String::new()),
                    (None, Some(m)) => (m.title.clone(), m.artist.clone()),
                    (None, None) => (
                        "No track loaded".into(),
                        "Pick a track below and press ".to_owned() + &deck.to_string(),
                    ),
                };
                let title_col = if loaded || self.loading[i].is_some() {
                    p.text
                } else {
                    p.text_dim
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(title)
                            .font(Theme::strong(15.0))
                            .color(title_col),
                    )
                    .truncate(),
                );
                ui.add(
                    egui::Label::new(RichText::new(artist).size(12.0).color(p.text_dim)).truncate(),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = space::L;
                readout(
                    ui,
                    &theme,
                    &if self.coach.hide_bpm() {
                        "??".into()
                    } else {
                        s.effective_bpm().map_or("–".into(), |b| format!("{b:.1}"))
                    },
                    &s.key
                        .map_or("BPM".into(), |k| format!("BPM · {}", k.camelot())),
                    loaded,
                );
                let remaining = (s.duration_s - s.position_s).max(0.0);
                readout(
                    ui,
                    &theme,
                    &format_time(s.position_s),
                    &format!("-{}", format_time(remaining)),
                    loaded,
                );
            });
        });

        // ---- overview (the scrolling waveform is the shared main view above the decks)
        let markers = markers(s);
        let cache = meta.as_deref().map(|m| self.levels(deck, m));
        let unmeasured = WaveLevels::default();
        let ov_levels = cache.as_deref().map_or(&unmeasured, |c| &c.overview);
        let overview_bins = meta
            .as_ref()
            .map(|m| m.overview.bins.as_slice())
            .unwrap_or(&[]);
        if let Some(f) = widgets::overview(
            ui,
            &theme,
            accent,
            overview_bins,
            ov_levels,
            &mut self.overview_cols[i],
            s.duration_s,
            s.position_s,
            &markers,
            40.0,
        ) && loaded
        {
            self.control(ControlEvent::Seek {
                deck,
                position_s: f * s.duration_s,
            });
        }

        // ---- middle: pitch | platter | controls (mirrored on deck B)
        let fx_h = 64.0;
        let mid_h = (ui.available_height() - fx_h - space::S).max(180.0);
        let pitch_w = 56.0;
        let full_w = ui.available_width();
        let ctrl_w = (full_w * 0.42).clamp(200.0, 270.0);
        // The platter is a control, not the centrepiece: it gets at most ~3/4 of the row
        // height and never more than PLATTER_MAX_D, leaving the waveforms the visual weight.
        let platter_d = (full_w - pitch_w - ctrl_w - 2.0 * space::M)
            .min(mid_h * 0.75)
            .clamp(110.0, PLATTER_MAX_D);
        ui.allocate_ui_with_layout(
            vec2(full_w, mid_h),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = space::M;
                let order: [u8; 3] = if deck == DeckId::A {
                    [0, 1, 2]
                } else {
                    [2, 1, 0]
                };
                for part in order {
                    match part {
                        0 => {
                            ui.allocate_ui_with_layout(
                                vec2(pitch_w, mid_h),
                                Layout::top_down(Align::Center),
                                |ui| self.pitch_column(ui, deck, s, mid_h),
                            );
                        }
                        1 => {
                            let free = ui.available_width()
                                - if deck == DeckId::A {
                                    ctrl_w + space::M
                                } else {
                                    pitch_w + space::M
                                };
                            let pad = ((free - platter_d) / 2.0).max(0.0);
                            ui.add_space(pad);
                            self.platter(ui, deck, s, platter_d);
                            ui.add_space(pad);
                        }
                        _ => {
                            ui.allocate_ui_with_layout(
                                vec2(ctrl_w, mid_h),
                                Layout::top_down(Align::Min),
                                |ui| self.deck_controls(ui, deck, s, ctrl_w),
                            );
                        }
                    }
                }
            },
        );

        // ---- FX
        ui.add_space(space::XS);
        self.fx_row(ui, deck, s);
        let _ = (p, accent);
    }

    fn platter(&mut self, ui: &mut Ui, deck: DeckId, s: &DeckState, d: f32) {
        let theme = self.theme;
        let i = deck.index();
        let loaded = s.track_id.is_some();
        let (tempo, bpm) = if self.coach.hide_bpm() {
            ("±?%".to_owned(), "??".to_owned())
        } else {
            (
                format!("{:+.1}%", (s.tempo_ratio - 1.0) * 100.0),
                s.effective_bpm().map_or("–".into(), |b| format!("{b:.1}")),
            )
        };
        let progress = if s.duration_s > 0.0 {
            (s.position_s / s.duration_s) as f32
        } else {
            0.0
        };
        let input = widgets::platter(
            ui,
            &theme,
            theme.deck(deck),
            d,
            s.position_s,
            progress,
            loaded,
            s.playing,
            (&bpm, &tempo),
        );
        if !loaded {
            return;
        }
        if input.touched && !input.on_ring {
            self.jog_touched[i] = true;
            self.control(ControlEvent::JogTouch {
                deck,
                touched: true,
            });
        }
        if input.delta_turns != 0.0 {
            let mode = if self.jog_touched[i] {
                JogMode::Scratch
            } else {
                JogMode::Bend
            };
            self.control(ControlEvent::Jog {
                deck,
                mode,
                delta_revs: input.delta_turns,
            });
        }
        if input.released && self.jog_touched[i] {
            self.jog_touched[i] = false;
            self.control(ControlEvent::JogTouch {
                deck,
                touched: false,
            });
        }
    }

    fn pitch_column(&mut self, ui: &mut Ui, deck: DeckId, s: &DeckState, h: f32) {
        let theme = self.theme;
        let p = theme.p;
        let i = deck.index();
        ui.spacing_mut().item_spacing.y = space::XS;
        caption(ui, &theme, "PITCH");
        ui.label(
            RichText::new(format!("{:+.2}", (s.tempo_ratio - 1.0) * 100.0))
                .font(Theme::mono(11.0))
                .color(if (s.tempo_ratio - 1.0).abs() > 1e-4 {
                    p.text
                } else {
                    p.text_dim
                }),
        );
        let fader_h = (h - 84.0).max(80.0);
        let r = ui.add(
            VFader::new(&theme, &mut self.pitch[i], -1.0..=1.0, 0.0)
                .reversed(true)
                .centre_detent(true)
                .ticks(17)
                .accent(theme.deck(deck))
                .size(48.0, fader_h),
        );
        let r = r.on_hover_text("up = slower · double-click to reset");
        let mut range = self.pitch_range[i];
        egui::ComboBox::from_id_salt(("range", i))
            .width(48.0)
            .selected_text(RichText::new(format!("±{range}")).size(11.0))
            .show_ui(ui, |ui| {
                for r in [8u8, 16, 50] {
                    ui.selectable_value(&mut range, r, format!("±{r}%"));
                }
            });
        if r.changed() || range != self.pitch_range[i] {
            self.pitch_range[i] = range;
            self.control(ControlEvent::Pitch {
                deck,
                position: self.pitch[i],
                range_pct: range,
            });
        }
    }

    fn deck_controls(&mut self, ui: &mut Ui, deck: DeckId, s: &DeckState, w: f32) {
        let theme = self.theme;
        let p = theme.p;
        let i = deck.index();
        let accent = theme.deck(deck);
        let loaded = s.track_id.is_some();
        let g = space::XS + 2.0;
        ui.spacing_mut().item_spacing = vec2(g, g);

        // Transport.
        ui.horizontal(|ui| {
            let half = (w - g) / 2.0;
            let cue = ui.add(
                Pad::new(&theme, "CUE")
                    .size(half, 44.0)
                    .font_size(14.0)
                    .accent(p.warning)
                    .on(self.cue_held[i])
                    .enabled(loaded),
            );
            let down = loaded && cue.is_pointer_button_down_on();
            if down != self.cue_held[i] {
                self.cue_held[i] = down;
                let action = if down {
                    TransportAction::CueDown
                } else {
                    TransportAction::CueUp
                };
                self.control(ControlEvent::Transport { deck, action });
            }
            let play = Pad::icon(&theme, if s.playing { Icon::Pause } else { Icon::Play })
                .size(half, 44.0)
                .accent(accent)
                .on(s.playing)
                .solid(true)
                .enabled(loaded);
            if ui
                .add(play)
                .on_hover_text(if s.playing { "Pause" } else { "Play" })
                .clicked()
            {
                self.control(ControlEvent::Transport {
                    deck,
                    action: TransportAction::TogglePlay,
                });
            }
        });
        ui.horizontal(|ui| {
            let half = (w - g) / 2.0;
            if ui
                .add(Pad::new(&theme, "SYNC").size(half, 28.0).enabled(loaded))
                .on_hover_text("Match tempo and phase to the other deck once")
                .clicked()
            {
                self.control(ControlEvent::Sync {
                    deck,
                    action: SyncAction::BeatMatchOnce,
                });
            }
            if ui
                .add(
                    Pad::new(&theme, "LOCK")
                        .size(half, 28.0)
                        .accent(accent)
                        .on(s.sync_enabled)
                        .enabled(loaded),
                )
                .on_hover_text("Keep following the other deck's tempo")
                .clicked()
            {
                let action = if s.sync_enabled {
                    SyncAction::Disable
                } else {
                    SyncAction::Enable
                };
                self.control(ControlEvent::Sync { deck, action });
            }
        });

        ui.add_space(2.0);
        caption(ui, &theme, "HOT CUES");
        let pad_w = (w - 3.0 * g) / 4.0;
        for row in 0..2 {
            ui.horizontal(|ui| {
                for n in row * 4..row * 4 + 4 {
                    let set = s.hot_cues.get(n).copied().flatten().is_some();
                    let label = (n + 1).to_string();
                    let r = ui
                        .add(
                            Pad::new(&theme, &label)
                                .size(pad_w, 28.0)
                                .accent(accent)
                                .on(set)
                                .enabled(loaded),
                        )
                        .on_hover_text(if set {
                            "click: jump · right-click: clear"
                        } else {
                            "click: set a hot cue here"
                        });
                    if r.clicked() {
                        self.control(ControlEvent::HotCue {
                            deck,
                            index: n as u8,
                            action: HotCueAction::Jump,
                        });
                    }
                    if r.secondary_clicked() {
                        self.control(ControlEvent::HotCue {
                            deck,
                            index: n as u8,
                            action: HotCueAction::Clear,
                        });
                    }
                }
            });
        }

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            caption(ui, &theme, "LOOP");
            if s.loop_active {
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Loop, accent);
            }
        });
        let loop_btn = |ui: &mut Ui, label: &str, w: f32, on: bool| {
            ui.add(
                Pad::new(&theme, label)
                    .size(w, 26.0)
                    .font_size(11.0)
                    .accent(accent)
                    .on(on)
                    .enabled(loaded),
            )
            .clicked()
        };
        let mut events = vec![];
        ui.horizontal(|ui| {
            let bw = (w - 3.0 * g) / 4.0;
            for (label, action, on) in [
                ("IN", LoopAction::LoopIn, false),
                ("OUT", LoopAction::LoopOut, false),
                ("RELOOP", LoopAction::Reloop, false),
                ("EXIT", LoopAction::Exit, s.loop_active),
            ] {
                if loop_btn(ui, label, bw, on) {
                    events.push((action, 0.0));
                }
            }
        });
        ui.horizontal(|ui| {
            let bw = (w - 5.0 * g) / 6.0;
            if loop_btn(ui, "½", bw, false) {
                events.push((LoopAction::Halve, 0.0));
            }
            for beats in [1.0f32, 2.0, 4.0, 8.0] {
                let on = s.loop_active
                    && matches!((s.loop_in_s, s.loop_out_s, s.original_bpm), (Some(a), Some(b), Some(bpm))
                        if ((b - a) * bpm as f64 / 60.0 - beats as f64).abs() < 0.05);
                if loop_btn(ui, &format!("{beats}"), bw, on) {
                    events.push((LoopAction::AutoBeat, beats));
                }
            }
            if loop_btn(ui, "×2", bw, false) {
                events.push((LoopAction::Double, 0.0));
            }
        });
        for (action, beats) in events {
            self.control(ControlEvent::Loop {
                deck,
                action,
                beats,
            });
        }
    }

    fn fx_row(&mut self, ui: &mut Ui, deck: DeckId, s: &DeckState) {
        let theme = self.theme;
        let p = theme.p;
        let i = deck.index();
        let accent = theme.deck(deck);
        let loaded = s.track_id.is_some();
        Frame::new()
            .fill(p.raised)
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(Margin::symmetric(space::S as i8, space::XS as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = space::XS + 2.0;
                    caption(ui, &theme, "FX");
                    let pad_w =
                        ((ui.available_width() - 2.0 * 110.0) / 4.0 - 6.0).clamp(52.0, 86.0);
                    for (kind, label) in [
                        (FxKind::Echo, "ECHO"),
                        (FxKind::Reverb, "REVERB"),
                        (FxKind::FilterSweep, "SWEEP"),
                        (FxKind::BeatLoop, "ROLL"),
                    ] {
                        let on = s.fx[kind as usize].enabled;
                        let r = ui
                            .add(
                                Pad::new(&theme, label)
                                    .size(pad_w, 30.0)
                                    .font_size(11.0)
                                    .accent(accent)
                                    .on(on)
                                    .enabled(loaded),
                            )
                            .on_hover_text(match kind {
                                FxKind::BeatLoop => "Beat loop (roll)",
                                _ => label,
                            });
                        if r.clicked() {
                            self.control(ControlEvent::Fx {
                                deck,
                                kind,
                                action: if on { FxAction::Off } else { FxAction::On },
                                amount: self.fx_amount[i],
                                beats: self.fx_beats[i],
                            });
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut beats = self.fx_beats[i];
                        egui::ComboBox::from_id_salt(("beats", i))
                            .width(58.0)
                            .selected_text(RichText::new(beats_label(beats)).size(11.5))
                            .show_ui(ui, |ui| {
                                for b in [0.25f32, 0.5, 0.75, 1.0, 2.0, 4.0] {
                                    ui.selectable_value(&mut beats, b, beats_label(b));
                                }
                            });
                        let amount = self.fx_amount[i];
                        let a = ui.add(
                            Knob::new(&theme, &mut self.fx_amount[i], 0.0..=1.0, 0.5, "AMOUNT")
                                .diameter(22.0)
                                .accent(accent)
                                .value_text(format!("{:.0}%", amount * 100.0)),
                        );
                        if a.changed() || beats != self.fx_beats[i] {
                            self.fx_beats[i] = beats;
                            for kind in [FxKind::Echo, FxKind::Reverb, FxKind::FilterSweep] {
                                self.control(ControlEvent::Fx {
                                    deck,
                                    kind,
                                    action: FxAction::SetParams,
                                    amount: self.fx_amount[i],
                                    beats,
                                });
                            }
                        }
                    });
                });
            });
    }

    fn mixer_panel(&mut self, ui: &mut Ui) {
        let theme = self.theme;
        let p = theme.p;
        ui.spacing_mut().item_spacing = vec2(0.0, space::XS);
        let total_w = ui.available_width();
        let centre_w = 68.0;
        let side_w = (total_w - centre_w) / 2.0;
        let knob_d = 28.0;
        let mut evs: Vec<ControlEvent> = vec![];

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for col in 0..3 {
                let w = if col == 1 { centre_w } else { side_w };
                ui.allocate_ui_with_layout(vec2(w, 200.0), Layout::top_down(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.y = space::S;
                    if col == 1 {
                        caption(ui, &theme, "MASTER");
                        let m = self.mixer.master_volume;
                        if ui
                            .add(
                                Knob::new(
                                    &theme,
                                    &mut self.mixer.master_volume,
                                    0.0..=1.0,
                                    0.8,
                                    "LEVEL",
                                )
                                .diameter(knob_d)
                                .value_text(format!("{:.0}", m * 100.0)),
                            )
                            .changed()
                        {
                            evs.push(ControlEvent::MasterVolume {
                                value: self.mixer.master_volume,
                            });
                        }
                        let hm = self.mixer.headphone_mix;
                        if ui
                            .add(
                                Knob::new(
                                    &theme,
                                    &mut self.mixer.headphone_mix,
                                    0.0..=1.0,
                                    0.0,
                                    "CUE MIX",
                                )
                                .diameter(knob_d)
                                .value_text(if hm < 0.02 {
                                    "cue".into()
                                } else if hm > 0.98 {
                                    "master".into()
                                } else {
                                    format!("{:.0}%", hm * 100.0)
                                }),
                            )
                            .on_hover_text("Headphones: cue only (left) … master only (right)")
                            .changed()
                        {
                            evs.push(ControlEvent::HeadphoneMix {
                                value: self.mixer.headphone_mix,
                            });
                        }
                        return;
                    }
                    let d = if col == 0 { DeckId::A } else { DeckId::B };
                    let accent = theme.deck(d);
                    let ch = &mut self.mixer.channels[d.index()];
                    let (r, _) = ui.allocate_exact_size(vec2(side_w - 16.0, 3.0), Sense::hover());
                    ui.painter().rect_filled(r, CornerRadius::same(1), accent);
                    egui::Grid::new(("eq", col))
                        .num_columns(2)
                        .spacing(vec2(4.0, space::S))
                        .show(ui, |ui| {
                            let trim = ch.trim_db;
                            if ui
                                .add(
                                    Knob::new(&theme, &mut ch.trim_db, -12.0..=12.0, 0.0, "TRIM")
                                        .diameter(knob_d)
                                        .value_text(db_text(trim)),
                                )
                                .changed()
                            {
                                evs.push(ControlEvent::Trim {
                                    deck: d,
                                    gain_db: ch.trim_db,
                                });
                            }
                            let hi = ch.eq_db[EqBand::High as usize];
                            if ui
                                .add(
                                    Knob::new(
                                        &theme,
                                        &mut ch.eq_db[EqBand::High as usize],
                                        -26.0..=6.0,
                                        0.0,
                                        "HI",
                                    )
                                    .diameter(knob_d)
                                    .accent(accent)
                                    .value_text(eq_text(hi)),
                                )
                                .changed()
                            {
                                evs.push(ControlEvent::Eq {
                                    deck: d,
                                    band: EqBand::High,
                                    gain_db: ch.eq_db[EqBand::High as usize],
                                });
                            }
                            ui.end_row();
                            let mid = ch.eq_db[EqBand::Mid as usize];
                            if ui
                                .add(
                                    Knob::new(
                                        &theme,
                                        &mut ch.eq_db[EqBand::Mid as usize],
                                        -26.0..=6.0,
                                        0.0,
                                        "MID",
                                    )
                                    .diameter(knob_d)
                                    .accent(accent)
                                    .value_text(eq_text(mid)),
                                )
                                .changed()
                            {
                                evs.push(ControlEvent::Eq {
                                    deck: d,
                                    band: EqBand::Mid,
                                    gain_db: ch.eq_db[EqBand::Mid as usize],
                                });
                            }
                            let low = ch.eq_db[EqBand::Low as usize];
                            if ui
                                .add(
                                    Knob::new(
                                        &theme,
                                        &mut ch.eq_db[EqBand::Low as usize],
                                        -26.0..=6.0,
                                        0.0,
                                        "LOW",
                                    )
                                    .diameter(knob_d)
                                    .accent(accent)
                                    .value_text(eq_text(low)),
                                )
                                .changed()
                            {
                                evs.push(ControlEvent::Eq {
                                    deck: d,
                                    band: EqBand::Low,
                                    gain_db: ch.eq_db[EqBand::Low as usize],
                                });
                            }
                            ui.end_row();
                            let f = ch.filter;
                            if ui
                                .add(
                                    Knob::new(&theme, &mut ch.filter, -1.0..=1.0, 0.0, "FILTER")
                                        .diameter(knob_d)
                                        .accent(p.text)
                                        .value_text(filter_text(f)),
                                )
                                .on_hover_text("left: low-pass · right: high-pass")
                                .changed()
                            {
                                evs.push(ControlEvent::Filter {
                                    deck: d,
                                    value: ch.filter,
                                });
                            }
                            ui.vertical_centered(|ui| {
                                ui.add_space(12.0);
                                let cue = ch.cue;
                                if ui
                                    .add(
                                        Pad::icon(&theme, Icon::Headphones)
                                            .size(40.0, 30.0)
                                            .accent(p.warning)
                                            .on(cue),
                                    )
                                    .on_hover_text("Headphone cue")
                                    .clicked()
                                {
                                    ch.cue = !cue;
                                    evs.push(ControlEvent::HeadphoneCue {
                                        deck: d,
                                        enabled: ch.cue,
                                    });
                                }
                            });
                            ui.end_row();
                        });
                });
            }
        });

        // Faders and meters.
        let fader_h = (ui.available_height() - 112.0).clamp(90.0, 190.0);
        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::XS + 2.0;
            let used = 2.0 * (12.0 + 44.0) + 2.0 * 10.0 + 4.0 * 8.0;
            ui.add_space(((total_w - used) / 2.0 - 4.0).max(0.0));
            for d in DeckId::ALL {
                let mut ch_fader = |this: &mut Self, ui: &mut Ui| {
                    let ch = &mut this.mixer.channels[d.index()];
                    if ui
                        .add(
                            VFader::new(&theme, &mut ch.fader, 0.0..=1.0, 1.0)
                                .accent(theme.deck(d))
                                .size(44.0, fader_h),
                        )
                        .changed()
                    {
                        evs.push(ControlEvent::ChannelFader {
                            deck: d,
                            value: ch.fader,
                        });
                    }
                };
                if d == DeckId::A {
                    widgets::vu_meter(ui, &theme, &self.deck_meters[0], vec2(12.0, fader_h));
                    ch_fader(self, ui);
                    ui.add_space(8.0);
                    widgets::vu_meter(ui, &theme, &self.master_meters[0], vec2(10.0, fader_h));
                    widgets::vu_meter(ui, &theme, &self.master_meters[1], vec2(10.0, fader_h));
                    ui.add_space(8.0);
                } else {
                    ch_fader(self, ui);
                    widgets::vu_meter(ui, &theme, &self.deck_meters[1], vec2(12.0, fader_h));
                }
            }
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let used = 2.0 * (12.0 + 44.0) + 2.0 * 10.0 + 4.0 * 8.0;
            ui.add_space(((total_w - used) / 2.0 - 4.0).max(0.0));
            for (w, t) in [(62.0, "VOL A"), (2.0 * 10.0 + 24.0, "L R"), (62.0, "VOL B")] {
                ui.allocate_ui_with_layout(vec2(w, 12.0), Layout::top_down(Align::Center), |ui| {
                    caption(ui, &theme, t);
                });
            }
        });

        // Crossfader.
        ui.add_space(space::S);
        let xf_w = total_w - 2.0 * space::M;
        ui.horizontal(|ui| {
            ui.add_space(space::M);
            let r = hfader(
                ui,
                &theme,
                &mut self.mixer.crossfader,
                -1.0..=1.0,
                0.0,
                vec2(xf_w, 34.0),
                theme.deck_a,
                theme.deck_b,
            )
            .on_hover_text("Crossfader · double-click to centre");
            if r.changed() {
                evs.push(ControlEvent::Crossfader {
                    position: self.mixer.crossfader,
                });
            }
        });
        ui.horizontal(|ui| {
            ui.add_space((total_w - 3.0 * 62.0 - 4.0) / 2.0);
            let mut curve = self.mixer.curve;
            if segmented(
                ui,
                &theme,
                &mut curve,
                &[
                    (CrossfaderCurve::Smooth, "SMOOTH"),
                    (CrossfaderCurve::Linear, "LINEAR"),
                    (CrossfaderCurve::Sharp, "SHARP"),
                ],
                62.0,
            ) {
                self.mixer.curve = curve;
                evs.push(ControlEvent::CrossfaderCurve { curve });
            }
        });
        for ev in evs {
            self.deps.engine.control(ev);
        }
    }

    // ================================================================ library

    fn library_panel(&mut self, ui: &mut Ui, ctx: &egui::Context, snap: &EngineSnapshot) {
        let theme = self.theme;
        let p = theme.p;
        ui.spacing_mut().item_spacing = vec2(space::S, space::S);
        // Toolbar.
        ui.horizontal(|ui| {
            let mut tab = self.tab;
            segmented(
                ui,
                &theme,
                &mut tab,
                &[
                    (Tab::Library, "LIBRARY"),
                    (Tab::YouTube, "YOUTUBE"),
                    (Tab::AutoDj, "AUTO-DJ"),
                    (Tab::Coach, "COACH"),
                ],
                92.0,
            );
            self.tab = tab;
            ui.add_space(space::S);
            let search_w = (ui.available_width() - 260.0).clamp(200.0, 460.0);
            match self.tab {
                Tab::Library => {
                    search_box(
                        ui,
                        &theme,
                        &mut self.search,
                        "Search title or artist",
                        search_w,
                        Id::unique("lib-search"),
                    );
                    ui.label(
                        RichText::new(if self.search.trim().is_empty() {
                            format!("{} tracks", self.total_tracks)
                        } else {
                            format!("{} of {}", self.rows.len(), self.total_tracks)
                        })
                        .size(12.0)
                        .color(p.text_faint),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Pad::new(&theme, "Add from YouTube")
                                    .with_icon(Icon::Download)
                                    .size(170.0, 30.0),
                            )
                            .clicked()
                        {
                            self.tab = Tab::YouTube;
                            self.focus_youtube = true;
                        }
                    });
                }
                Tab::YouTube => {
                    let id = Id::unique("yt-search");
                    let r = search_box(
                        ui,
                        &theme,
                        &mut self.yt_query,
                        "Search YouTube or paste a link",
                        search_w,
                        id,
                    );
                    if self.focus_youtube {
                        r.request_focus();
                        self.focus_youtube = false;
                    }
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let is_url = wheelsync_library::youtube::parse_video_id(&self.yt_query)
                        .is_some()
                        && self.yt_query.contains('/');
                    let can = !self.yt_busy && !self.yt_query.trim().is_empty();
                    if is_url {
                        let go = ui
                            .add(
                                Pad::new(&theme, "Download")
                                    .with_icon(Icon::Download)
                                    .size(120.0, 30.0)
                                    .enabled(can),
                            )
                            .clicked();
                        if go || (enter && can) {
                            let url = self.yt_query.clone();
                            self.start_download(url.clone(), url, ctx);
                        }
                    } else {
                        let go = ui
                            .add(
                                Pad::new(&theme, "Search")
                                    .with_icon(Icon::Search)
                                    .size(100.0, 30.0)
                                    .enabled(can),
                            )
                            .clicked();
                        if go || (enter && can) {
                            self.yt_search(ctx);
                        }
                    }
                    if self.yt_busy {
                        ui.spinner();
                    }
                }
                Tab::AutoDj => {
                    ui.label(
                        RichText::new(
                            "Mixes by itself: harmonic picks, beatmatched, on the phrase. \
                             Touch a deck and it hands over.",
                        )
                        .size(12.0)
                        .color(p.text_faint),
                    );
                }
                Tab::Coach => {
                    ui.label(
                        RichText::new(
                            "Record a practice mix; every transition gets a measured report \
                             card: dead air, gain, clipping, beat drift, phrasing.",
                        )
                        .size(12.0)
                        .color(p.text_faint),
                    );
                }
            }
        });

        // Active downloads.
        if !self.downloads.is_empty() {
            self.download_rows(ui);
        }
        ui.add_space(2.0);
        match self.tab {
            Tab::Library => self.track_table(ui, snap),
            Tab::YouTube => self.youtube_results(ui, ctx),
            Tab::AutoDj => {
                let theme = self.theme;
                self.autodj.panel(ui, &theme, &self.deps.library);
            }
            Tab::Coach => {
                let theme = self.theme;
                let settings = *self.settings.coach();
                self.coach.panel(ui, &theme, &settings);
            }
        }
    }

    fn download_rows(&mut self, ui: &mut Ui) {
        let theme = self.theme;
        let p = theme.p;
        let mut dismiss = None;
        let mut retry = None;
        Frame::new()
            .fill(p.raised)
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(Margin::symmetric(space::M as i8, space::XS as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                for d in self.downloads.iter().rev().take(4) {
                    ui.horizontal(|ui| {
                        ui.set_height(26.0);
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        let (icon, col) = match (&d.state, &d.instant) {
                            (DownloadState::Done(_), _) => (Icon::Check, p.success),
                            (DownloadState::Failed(_), _) => (Icon::Warning, p.danger),
                            (DownloadState::Cancelled, _) => (Icon::Close, p.text_faint),
                            // Instant play: the deck it streams on.
                            (_, Some(s)) => (Icon::Play, theme.deck(s.deck())),
                            _ => (Icon::Download, p.text_dim),
                        };
                        icons::paint(ui.painter(), r, icon, col);
                        let label_w = (ui.available_width() * 0.36).max(120.0);
                        ui.allocate_ui_with_layout(
                            vec2(label_w, 20.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&d.label).size(12.5).color(p.text),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        let active = !d.state.finished();
                        if active {
                            let frac = match d.state {
                                DownloadState::Converting => 1.0,
                                _ => d.percent / 100.0,
                            };
                            progress_bar(ui, &theme, frac, vec2(160.0, 6.0), p.text_dim);
                        }
                        let status = d.status_text();
                        let status_col = match d.state {
                            DownloadState::Failed(_) => p.danger,
                            DownloadState::Done(_) => p.success,
                            _ => p.text_dim,
                        };
                        ui.label(RichText::new(status).size(12.0).color(status_col));
                        if active && !d.speed_text.is_empty() {
                            ui.label(
                                RichText::new(&d.speed_text)
                                    .font(Theme::mono(11.5))
                                    .color(p.text_faint),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let tip = match (active, d.instant.is_some()) {
                                (true, true) => "Stop streaming and cancel the download",
                                (true, false) => "Cancel download",
                                (false, _) => "Dismiss",
                            };
                            if icon_button(ui, &theme, Icon::Close, 24.0)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                dismiss = Some((d.id, active));
                            }
                            if d.retryable()
                                && ui
                                    .add(
                                        Pad::new(&theme, "Retry")
                                            .with_icon(Icon::Download)
                                            .size(72.0, 22.0)
                                            .font_size(11.0),
                                    )
                                    .on_hover_text("Download again")
                                    .clicked()
                            {
                                retry = Some((d.id, d.url.clone(), d.label.clone()));
                            }
                        });
                    });
                }
            });
        if let Some((id, active)) = dismiss {
            if active {
                if let Some(d) = self.downloads.iter().find(|d| d.id == id) {
                    match &d.instant {
                        Some(s) => s.stop(),
                        None => d.cancel.cancel(),
                    }
                }
            } else {
                self.downloads.retain(|d| d.id != id);
            }
        }
        if let Some((id, url, label)) = retry {
            self.downloads.retain(|d| d.id != id);
            self.start_download(url, label, ui.ctx());
        }
    }

    fn track_table(&mut self, ui: &mut Ui, snap: &EngineSnapshot) {
        let theme = self.theme;
        let p = theme.p;
        if self.rows.is_empty() {
            let (title, body, action) = if self.total_tracks == 0 && self.search.trim().is_empty() {
                (
                    "Your library is empty",
                    "Search YouTube to add your first track.",
                    Some("Search YouTube"),
                )
            } else {
                ("No matches", "No track matches your search.", None)
            };
            if empty_state(ui, &theme, Icon::Music, title, body, action) {
                self.tab = Tab::YouTube;
                self.focus_youtube = true;
            }
            return;
        }
        let cols = Columns::new(ui.available_width());
        // Header.
        let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        ui.painter()
            .hline(hr.x_range(), hr.bottom(), Stroke::new(1.0, p.border));
        let mut new_sort = None;
        for (key, label, rect, right) in cols.headers(hr) {
            let Some(key) = key else {
                ui.painter().text(
                    rect.left_center() + vec2(4.0, 0.0),
                    Align2::LEFT_CENTER,
                    label,
                    Theme::caption(),
                    p.text_faint,
                );
                continue;
            };
            let resp = ui
                .interact(rect, Id::unique(("hdr", label)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            let active = self.sort.key == key;
            let col = if active || resp.hovered() {
                p.text
            } else {
                p.text_faint
            };
            let align = if right {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            };
            let anchor = if right {
                rect.right_center() - vec2(14.0, 0.0)
            } else {
                rect.left_center()
            };
            let tr = ui
                .painter()
                .text(anchor, align, label, Theme::caption(), col);
            if active {
                let x = if right {
                    rect.right() - 6.0
                } else {
                    tr.right() + 8.0
                };
                let r = Rect::from_center_size(pos2(x, rect.center().y), vec2(10.0, 10.0));
                icons::paint(
                    ui.painter(),
                    r,
                    if self.sort.ascending {
                        Icon::ChevronUp
                    } else {
                        Icon::ChevronDown
                    },
                    p.text,
                );
            }
            if resp.clicked() {
                new_sort = Some(self.sort.clicked(key));
            }
        }
        if let Some(s) = new_sort {
            self.sort = s;
            sort_rows(&mut self.rows, s);
        }
        // Rows.
        let loaded: [Option<u64>; NUM_DECKS] = [snap.decks[0].track_id, snap.decks[1].track_id];
        let playing = [snap.decks[0].playing, snap.decks[1].playing];
        let mut action: Option<(DeckId, i64, String)> = None;
        let mut select = None;
        egui::ScrollArea::vertical()
            .id_salt("tracks")
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in &self.rows[range] {
                    let t = &row.track;
                    let (rect, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), ROW_HEIGHT),
                        Sense::click(),
                    );
                    let selected = self.selected == Some(t.id);
                    let fill = if selected {
                        p.control
                    } else if resp.hovered() {
                        p.raised
                    } else {
                        Color32::TRANSPARENT
                    };
                    let painter = ui.painter();
                    painter.rect_filled(rect, CornerRadius::same(radius::SMALL), fill);
                    if selected {
                        painter.rect_filled(
                            Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
                            0.0,
                            p.text,
                        );
                    }
                    let cells = cols.cells(rect);
                    // Playing / loaded indicator.
                    let mut x = cells[0].left() + 6.0;
                    for d in DeckId::ALL {
                        if loaded[d.index()] == Some(t.id as u64) {
                            let c = pos2(x + 7.0, rect.center().y);
                            let accent = theme.deck(d);
                            if playing[d.index()] {
                                painter.circle_filled(c, 7.0, accent);
                                painter.text(
                                    c,
                                    Align2::CENTER_CENTER,
                                    d.to_string(),
                                    Theme::strong(9.0),
                                    theme.on_accent(),
                                );
                            } else {
                                painter.circle_stroke(c, 6.5, Stroke::new(1.5, accent));
                                painter.text(
                                    c,
                                    Align2::CENTER_CENTER,
                                    d.to_string(),
                                    Theme::strong(9.0),
                                    accent,
                                );
                            }
                            x += 17.0;
                        }
                    }
                    let dim = if row.analysing {
                        p.text_faint
                    } else {
                        p.text_dim
                    };
                    cell_text(
                        painter,
                        cells[1],
                        &t.title,
                        Theme::strong(13.0),
                        p.text,
                        false,
                    );
                    cell_text(
                        painter,
                        cells[2],
                        &t.artist,
                        Theme::body(13.0),
                        p.text_dim,
                        false,
                    );
                    cell_text(painter, cells[3], &row.bpm, Theme::mono(12.0), dim, true);
                    cell_text(painter, cells[4], &row.key, Theme::mono(12.0), dim, true);
                    cell_text(
                        painter,
                        cells[5],
                        &row.duration,
                        Theme::mono(12.0),
                        p.text_dim,
                        true,
                    );
                    cell_text(
                        painter,
                        cells[6],
                        &row.added,
                        Theme::mono(11.5),
                        p.text_faint,
                        true,
                    );
                    // Load buttons.
                    let lr = cells[7];
                    for (k, d) in DeckId::ALL.into_iter().enumerate() {
                        let br = Rect::from_min_size(
                            pos2(lr.left() + 4.0 + k as f32 * 34.0, rect.center().y - 11.0),
                            vec2(30.0, 22.0),
                        );
                        let bresp = ui
                            .interact(br, Id::unique(("load", t.id, k)), Sense::click())
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(format!("Load on deck {d}"));
                        let accent = theme.deck(d);
                        let show = resp.hovered() || selected || bresp.hovered();
                        let (bg, fg) = if bresp.is_pointer_button_down_on() {
                            (accent, theme.on_accent())
                        } else if bresp.hovered() {
                            (mix(p.control, accent, 0.3), p.text)
                        } else if show {
                            (p.control, accent)
                        } else {
                            (Color32::TRANSPARENT, p.text_faint)
                        };
                        ui.painter()
                            .rect_filled(br, CornerRadius::same(radius::SMALL), bg);
                        ui.painter().text(
                            br.center(),
                            Align2::CENTER_CENTER,
                            d.to_string(),
                            Theme::strong(11.5),
                            fg,
                        );
                        if bresp.clicked() {
                            action = Some((d, t.id, t.title.clone()));
                        }
                    }
                    if resp.clicked() {
                        select = Some(t.id);
                    }
                    if resp.double_clicked() {
                        action = Some((Self::free_deck(snap), t.id, t.title.clone()));
                    }
                }
            });
        if let Some(id) = select {
            self.selected = Some(id);
        }
        if let Some((d, id, title)) = action {
            self.selected = Some(id);
            self.load(d, id, &title);
        }
    }

    fn youtube_results(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let theme = self.theme;
        let p = theme.p;
        if let Some(n) = &self.deps.tools_notice {
            Frame::new()
                .fill(mix(p.panel, p.warning, 0.08))
                .stroke(Stroke::new(1.0, mix(p.border, p.warning, 0.4)))
                .corner_radius(CornerRadius::same(radius::MEDIUM))
                .inner_margin(space::M)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                        icons::paint(ui.painter(), r, Icon::Warning, p.warning);
                        ui.label(
                            RichText::new("YouTube downloads need yt-dlp and ffmpeg")
                                .font(Theme::strong(13.0))
                                .color(p.text),
                        );
                    });
                    ui.label(RichText::new(n).size(12.0).color(p.text_dim));
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                Pad::new(&theme, "Open Settings")
                                    .with_icon(Icon::Settings)
                                    .size(150.0, 28.0),
                            )
                            .clicked()
                        {
                            self.settings.open();
                        }
                        ui.hyperlink_to(
                            RichText::new("How to fix this").size(12.0),
                            wheelsync_library::tools::TROUBLESHOOTING_URL,
                        );
                    });
                });
        }
        if let Some(e) = &self.yt_error {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Warning, p.danger);
                ui.add(egui::Label::new(RichText::new(e).size(12.0).color(p.danger)).wrap());
            });
            if e.contains(wheelsync_library::tools::TROUBLESHOOTING_URL) {
                ui.hyperlink_to(
                    "Open the troubleshooting guide",
                    wheelsync_library::tools::TROUBLESHOOTING_URL,
                );
            }
        }
        if self.yt_results.is_empty() {
            if self.yt_busy {
                ui.vertical_centered(|ui| {
                    ui.add_space(space::XL);
                    ui.spinner();
                    ui.label(RichText::new("Searching YouTube…").color(p.text_dim));
                });
            } else if self.yt_error.is_none() {
                let body = if self.yt_searched {
                    "No results. Try other words."
                } else {
                    "Type a song or artist above and press Enter, or paste a YouTube link."
                };
                empty_state(
                    ui,
                    &theme,
                    Icon::Search,
                    "Find music on YouTube",
                    body,
                    None,
                );
            }
            return;
        }
        let downloading: Vec<&str> = self
            .downloads
            .iter()
            .filter(|d| !d.state.finished())
            .map(|d| d.label.as_str())
            .collect();
        let mut dl = None;
        let mut instant = None;
        // Download button + a play pad per deck (instant play).
        const PLAY_W: f32 = 48.0;
        let actions_w = 128.0 + DeckId::ALL.len() as f32 * (PLAY_W + space::XS);
        egui::ScrollArea::vertical()
            .id_salt("yt")
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT + 4.0, self.yt_results.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for r in &self.yt_results[range] {
                    let (rect, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), ROW_HEIGHT + 4.0),
                        Sense::hover(),
                    );
                    if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(radius::SMALL), p.raised);
                    }
                    let w = rect.width();
                    let title = Rect::from_min_max(
                        rect.min + vec2(10.0, 0.0),
                        pos2(rect.left() + w * 0.5, rect.bottom()),
                    );
                    let up = Rect::from_min_max(
                        pos2(rect.left() + w * 0.52, rect.top()),
                        pos2(rect.left() + w * 0.75, rect.bottom()),
                    );
                    let dur = Rect::from_min_max(
                        pos2(rect.left() + w * 0.75, rect.top()),
                        pos2(rect.right() - actions_w - 12.0, rect.bottom()),
                    );
                    cell_text(
                        ui.painter(),
                        title,
                        &r.title,
                        Theme::strong(13.0),
                        p.text,
                        false,
                    );
                    cell_text(
                        ui.painter(),
                        up,
                        &r.uploader,
                        Theme::body(13.0),
                        p.text_dim,
                        false,
                    );
                    let d = r
                        .duration_s
                        .map_or("–".into(), |s| format_duration_ms(s * 1000));
                    cell_text(ui.painter(), dur, &d, Theme::mono(12.0), p.text_dim, true);
                    let br = Rect::from_min_size(
                        pos2(rect.right() - 128.0, rect.center().y - 13.0),
                        vec2(120.0, 26.0),
                    );
                    let busy = downloading.contains(&r.title.as_str());
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(br));
                    let label = if busy { "Downloading" } else { "Download" };
                    if child
                        .add(
                            Pad::new(&theme, label)
                                .with_icon(Icon::Download)
                                .size(120.0, 26.0)
                                .font_size(11.5)
                                .enabled(!busy),
                        )
                        .clicked()
                    {
                        dl = Some((r.url.clone(), r.title.clone()));
                    }
                    // Instant play: stream on the deck now, download in the background.
                    for (i, d) in DeckId::ALL.into_iter().enumerate() {
                        let pr = Rect::from_min_size(
                            pos2(
                                br.left() - (DeckId::ALL.len() - i) as f32 * (PLAY_W + space::XS),
                                br.top(),
                            ),
                            vec2(PLAY_W, 26.0),
                        );
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(pr));
                        let deck_label = d.to_string();
                        if child
                            .add(
                                Pad::new(&theme, &deck_label)
                                    .with_icon(Icon::Play)
                                    .accent(theme.deck(d))
                                    .size(PLAY_W, 26.0)
                                    .font_size(11.5),
                            )
                            .on_hover_text(format!("Play on deck {d} while downloading"))
                            .clicked()
                        {
                            instant = Some((r.url.clone(), r.title.clone(), d));
                        }
                    }
                }
            });
        if let Some((url, title)) = dl {
            self.start_download(url, title, ctx);
        }
        if let Some((url, title, deck)) = instant {
            self.start_instant(url, title, deck, ctx);
        }
    }
}

impl eframe::App for WheelsyncApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

// ================================================================ helpers

/// Cue, hot cues and active loop of a deck, for the waveform views.
fn markers(s: &DeckState) -> Markers<'_> {
    Markers {
        cue_s: s.track_id.is_some().then_some(s.cue_point_s),
        hot_cues: &s.hot_cues,
        loop_s: match (s.loop_in_s, s.loop_out_s) {
            (Some(a), Some(b)) if s.loop_active => Some((a, b)),
            _ => None,
        },
    }
}

fn card(theme: &Theme) -> Frame {
    Frame::new()
        .fill(theme.p.panel)
        .stroke(Stroke::new(1.0, theme.p.border))
        .corner_radius(CornerRadius::same(radius::LARGE))
        .inner_margin(space::M)
}

fn divider(ui: &mut Ui, theme: &Theme) {
    let (r, _) = ui.allocate_exact_size(vec2(1.0, 20.0), Sense::hover());
    ui.painter()
        .vline(r.center().x, r.y_range(), Stroke::new(1.0, theme.p.border));
}

fn status_dot(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter()
        .circle_filled(r.center(), 6.0, color.gamma_multiply(0.18));
    ui.painter().circle_filled(r.center(), 3.5, color);
}

/// Big value over a small caption, right-aligned.
fn readout(ui: &mut Ui, theme: &Theme, value: &str, sub: &str, live: bool) {
    let p = theme.p;
    ui.allocate_ui_with_layout(vec2(96.0, 38.0), Layout::top_down(Align::Max), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(RichText::new(value).font(Theme::mono(21.0)).color(if live {
            p.text
        } else {
            p.text_faint
        }));
        ui.label(RichText::new(sub).font(Theme::mono(10.5)).color(p.text_dim));
    });
}

fn search_box(
    ui: &mut Ui,
    theme: &Theme,
    text: &mut String,
    hint: &str,
    width: f32,
    id: Id,
) -> egui::Response {
    let p = theme.p;
    let frame = Frame::new()
        .fill(p.well)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(radius::MEDIUM))
        .inner_margin(Margin::symmetric(space::S as i8, 3));
    frame
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Search, p.text_faint);
                let resp = ui.add(
                    egui::TextEdit::singleline(text)
                        .id(id)
                        .hint_text(RichText::new(hint).color(p.text_faint))
                        .frame(egui::Frame::NONE)
                        .desired_width(width - 60.0),
                );
                if !text.is_empty()
                    && icon_button(ui, theme, Icon::Close, 18.0)
                        .on_hover_text("Clear")
                        .clicked()
                {
                    text.clear();
                }
                resp
            })
            .inner
        })
        .inner
}

/// Centred icon, title, text and an optional call-to-action button (returns its click).
fn empty_state(
    ui: &mut Ui,
    theme: &Theme,
    icon: Icon,
    title: &str,
    body: &str,
    action: Option<&str>,
) -> bool {
    let p = theme.p;
    let mut clicked = false;
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.18).clamp(8.0, 48.0));
        let (r, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 22.0, p.raised);
        icons::paint(ui.painter(), r.shrink(12.0), icon, p.text_dim);
        ui.add_space(space::XS);
        ui.label(RichText::new(title).font(Theme::strong(15.0)).color(p.text));
        ui.label(RichText::new(body).color(p.text_dim));
        if let Some(a) = action {
            ui.add_space(space::S);
            clicked = ui
                .add(
                    Pad::new(theme, a)
                        .with_icon(Icon::Search)
                        .accent(theme.deck_a)
                        .on(true)
                        .solid(true)
                        .size(180.0, 34.0),
                )
                .clicked();
        }
    });
    clicked
}

/// Single-line text clipped to `rect` with an ellipsis.
fn cell_text(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    font: egui::FontId,
    color: Color32,
    right: bool,
) {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 8.0).max(8.0));
    let galley = painter.layout_job(job);
    let y = rect.center().y - galley.size().y / 2.0;
    let x = if right {
        rect.right() - 8.0 - galley.size().x
    } else {
        rect.left()
    };
    painter.galley(pos2(x, y), galley, color);
}

/// Library table column layout.
struct Columns {
    xs: [f32; 9],
}

impl Columns {
    fn new(width: f32) -> Self {
        // Fixed columns; title and artist share what's left 60/40.
        let fixed = [44.0, 0.0, 0.0, 72.0, 56.0, 64.0, 100.0, 80.0];
        let rest = (width - fixed.iter().sum::<f32>()).max(160.0);
        let widths = [
            44.0,
            rest * 0.58,
            rest * 0.42,
            72.0,
            56.0,
            64.0,
            100.0,
            80.0,
        ];
        let mut xs = [0.0; 9];
        for (i, w) in widths.iter().enumerate() {
            xs[i + 1] = xs[i] + w;
        }
        Columns { xs }
    }

    fn cells(&self, row: Rect) -> [Rect; 8] {
        std::array::from_fn(|i| {
            Rect::from_x_y_ranges(
                row.left() + self.xs[i]..=row.left() + self.xs[i + 1],
                row.y_range(),
            )
        })
    }

    fn headers(&self, row: Rect) -> [(Option<SortKey>, &'static str, Rect, bool); 8] {
        let c = self.cells(row);
        [
            (None, "", c[0], false),
            (Some(SortKey::Title), "TITLE", c[1], false),
            (Some(SortKey::Artist), "ARTIST", c[2], false),
            (Some(SortKey::Bpm), "BPM", c[3], true),
            (Some(SortKey::Key), "KEY", c[4], true),
            (Some(SortKey::Duration), "TIME", c[5], true),
            (Some(SortKey::Added), "ADDED", c[6], true),
            (None, "LOAD", c[7], false),
        ]
    }
}

fn db_text(db: f32) -> String {
    if db.abs() < 0.05 {
        "0 dB".into()
    } else {
        format!("{db:+.1}")
    }
}

fn eq_text(db: f32) -> String {
    if db <= -25.9 {
        "kill".into()
    } else {
        db_text(db)
    }
}

fn filter_text(v: f32) -> String {
    if v.abs() < 0.01 {
        "off".into()
    } else if v < 0.0 {
        format!("LP {:.0}", -v * 100.0)
    } else {
        format!("HP {:.0}", v * 100.0)
    }
}

fn beats_label(b: f32) -> String {
    match b {
        x if (x - 0.25).abs() < 1e-3 => "1/4 b".into(),
        x if (x - 0.5).abs() < 1e-3 => "1/2 b".into(),
        x if (x - 0.75).abs() < 1e-3 => "3/4 b".into(),
        x => format!("{x:.0} b"),
    }
}

/// Practice sessions live next to the settings file (the data directory).
fn sessions_dir(settings_file: &std::path::Path) -> PathBuf {
    settings_file
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("sessions")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knob_value_labels() {
        assert_eq!(db_text(0.0), "0 dB");
        assert_eq!(db_text(-3.25), "-3.2");
        assert_eq!(eq_text(-26.0), "kill");
        assert_eq!(filter_text(0.0), "off");
        assert_eq!(filter_text(-0.5), "LP 50");
        assert_eq!(filter_text(0.25), "HP 25");
        assert_eq!(beats_label(0.25), "1/4 b");
        assert_eq!(beats_label(2.0), "2 b");
    }

    #[test]
    fn table_columns_fill_the_width() {
        let c = Columns::new(1200.0);
        assert!((c.xs[8] - 1200.0).abs() < 1e-3);
        let cells = c.cells(Rect::from_min_size(pos2(10.0, 0.0), vec2(1200.0, 30.0)));
        assert_eq!(cells[0].left(), 10.0);
        assert!(cells[1].width() > cells[2].width());
    }
}
