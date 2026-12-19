use crate::widgets::{format_time, meter, overview};
use eframe::egui::{self, Color32, RichText, Ui};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wheelsync_audio::{EngineHandle, EngineSnapshot};
use wheelsync_core::*;
use wheelsync_library::{
    AnalysisStatus, DownloadEvent, Library, Track, YouTubeBackend, YtSearchResult,
    fetch_youtube_track,
};
use wheelsync_link::LinkStatusHandle;
use wheelsync_link::instant::{InstantDeps, InstantEvent, InstantSession, start_instant_play};
use wheelsync_link::services::load_library_track;

/// Everything the UI needs from the rest of the app.
#[derive(Clone)]
pub struct UiDeps {
    pub engine: EngineHandle,
    pub library: Arc<Mutex<Library>>,
    pub youtube: Arc<dyn YouTubeBackend>,
    pub music_dir: PathBuf,
    pub link: Option<LinkStatusHandle>,
    /// e.g. "CoreAudio 48000 Hz" or "null output (no audio device)".
    pub audio_status: String,
    /// Why YouTube search/download can't work (missing programs and where they were
    /// looked for), shown in the YouTube panel.
    pub tools_notice: Option<String>,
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
    Progress(f32),
    Converting,
    Done(String),
    Failed(String),
}

struct DownloadRow {
    id: u32,
    url: String,
    label: String,
    percent: f32,
    status: String,
    finished: bool,
    /// Failed or cancelled: offer a retry.
    failed: bool,
    /// Instant play (streaming while this downloads).
    instant: Option<InstantSession>,
}

/// How often the track list is read again while listed tracks are being analysed.
const ANALYSIS_REFRESH: Duration = Duration::from_secs(1);

/// BPM or key column: the value, or why there is none.
fn analysed_label(value: Option<String>, status: AnalysisStatus) -> String {
    value.unwrap_or_else(|| {
        match status {
            AnalysisStatus::Pending => "analysing…",
            AnalysisStatus::Done | AnalysisStatus::Failed => "–",
        }
        .into()
    })
}

pub struct WheelsyncApp {
    deps: UiDeps,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    search: String,
    last_search: Option<String>,
    library_read_at: Instant,
    tracks: Vec<Track>,
    total_tracks: u32,
    yt_query: String,
    yt_busy: bool,
    yt_results: Vec<YtSearchResult>,
    yt_error: Option<String>,
    downloads: Vec<DownloadRow>,
    next_download: u32,
    status_line: String,
    /// Local copies edited by widgets; refreshed from the engine when not dragging.
    mixer: MixerState,
    pitch: [f32; NUM_DECKS],
    pitch_range: [u8; NUM_DECKS],
    fx_amount: [f32; NUM_DECKS],
    fx_beats: [f32; NUM_DECKS],
    cue_held: [bool; NUM_DECKS],
}

impl WheelsyncApp {
    pub fn new(cc: &eframe::CreationContext<'_>, deps: UiDeps) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let (tx, rx) = channel();
        let snap = deps.engine.snapshot();
        WheelsyncApp {
            deps,
            tx,
            rx,
            search: String::new(),
            last_search: None,
            library_read_at: Instant::now(),
            tracks: vec![],
            total_tracks: 0,
            yt_query: String::new(),
            yt_busy: false,
            yt_results: vec![],
            yt_error: None,
            downloads: vec![],
            next_download: 1,
            status_line: String::new(),
            mixer: snap.mixer,
            pitch: [0.0; NUM_DECKS],
            pitch_range: [8; NUM_DECKS],
            fx_amount: [0.5; NUM_DECKS],
            fx_beats: [1.0; NUM_DECKS],
            cue_held: [false; NUM_DECKS],
        }
    }

    fn control(&self, ev: ControlEvent) {
        self.deps.engine.control(ev);
    }

    fn refresh_library(&mut self, force: bool) {
        let analysed_since = self.library_read_at.elapsed() >= ANALYSIS_REFRESH
            && self
                .tracks
                .iter()
                .any(|t| t.analysis_status == AnalysisStatus::Pending);
        if !force && !analysed_since && self.last_search.as_deref() == Some(self.search.as_str()) {
            return;
        }
        match self
            .deps
            .library
            .lock()
            .unwrap()
            .search(&self.search, 0, 500)
        {
            Ok((tracks, total)) => {
                self.tracks = tracks;
                self.total_tracks = total;
            }
            Err(e) => self.status_line = format!("library error: {e}"),
        }
        self.last_search = Some(self.search.clone());
        self.library_read_at = Instant::now();
    }

    fn load(&mut self, deck: DeckId, track: &Track) {
        let (engine, library, tx) = (
            self.deps.engine.clone(),
            self.deps.library.clone(),
            self.tx.clone(),
        );
        let id = track.id as u64;
        self.status_line = format!("loading '{}' on deck {deck}…", track.title);
        std::thread::spawn(move || {
            let result = load_library_track(&engine, &library, deck, id)
                .map(|m| m.title.clone())
                .map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::Loaded { deck, result });
        });
    }

    fn yt_search(&mut self, ctx: &egui::Context) {
        let (yt, tx, q, ctx) = (
            self.deps.youtube.clone(),
            self.tx.clone(),
            self.yt_query.clone(),
            ctx.clone(),
        );
        self.yt_busy = true;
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
        self.downloads.push(DownloadRow {
            id,
            url: url.clone(),
            label,
            percent: 0.0,
            status: "queued".into(),
            finished: false,
            failed: false,
            instant: None,
        });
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
                DownloadEvent::Progress { percent, .. } => send(DownloadUpdate::Progress(percent)),
                DownloadEvent::Converting => send(DownloadUpdate::Converting),
            };
            match fetch_youtube_track(yt.as_ref(), &lib, &url, &dir, &mut on_progress) {
                Ok(t) => send(DownloadUpdate::Done(format!("{} – {}", t.artist, t.title))),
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
        self.status_line = format!("deck {deck}: starting '{label}'…");
        self.downloads.push(DownloadRow {
            id,
            url,
            label: format!("▶{deck} {label}"),
            percent: 0.0,
            status: "resolving…".into(),
            finished: false,
            failed: false,
            instant: Some(session),
        });
    }

    fn instant_event(&mut self, id: u32, event: InstantEvent) {
        let Some(row) = self.downloads.iter_mut().find(|d| d.id == id) else {
            return;
        };
        let mut refresh = false;
        match event {
            InstantEvent::Resolving => row.status = "resolving…".into(),
            InstantEvent::Buffering { .. } => row.status = "buffering…".into(),
            InstantEvent::Playing { .. } => row.status = "streaming · downloading".into(),
            InstantEvent::FromLibrary { .. } => {
                row.status = "playing from the library".into();
                row.finished = true;
            }
            InstantEvent::StreamFailed(e) => {
                row.status = format!("can't stream ({e}); downloading");
            }
            InstantEvent::DownloadQueued => row.status = "streaming · download queued".into(),
            InstantEvent::Download(DownloadEvent::Progress { percent, .. }) => {
                row.percent = percent;
                row.status = format!("streaming · download {percent:.0}%");
            }
            InstantEvent::Download(DownloadEvent::Converting) => {
                row.status = "streaming · extracting audio…".into()
            }
            InstantEvent::Switched { .. } => {
                row.percent = 100.0;
                row.status = "downloaded; playing the file".into();
                row.finished = true;
                refresh = true;
            }
            InstantEvent::DownloadDone { loaded, .. } => {
                row.percent = 100.0;
                row.status = if loaded {
                    "downloaded; loaded on the deck".into()
                } else {
                    "downloaded".into()
                };
                row.finished = true;
                refresh = true;
            }
            InstantEvent::DownloadFailed(e) => {
                row.status = format!("download failed: {e}");
                row.finished = true;
                row.failed = true;
            }
            InstantEvent::DownloadCancelled => {
                row.status = "download cancelled".into();
                row.finished = true;
                row.failed = true;
            }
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
                            DownloadUpdate::Progress(p) => {
                                row.percent = p;
                                row.status = format!("{p:.0}%");
                            }
                            DownloadUpdate::Converting => row.status = "extracting audio…".into(),
                            DownloadUpdate::Done(t) => {
                                row.percent = 100.0;
                                row.status = format!("added: {t}");
                                row.finished = true;
                                refresh = true;
                            }
                            DownloadUpdate::Failed(e) => {
                                row.status = format!("failed: {e}");
                                row.finished = true;
                                row.failed = true;
                            }
                        }
                    }
                    if refresh {
                        self.refresh_library(true);
                    }
                }
                UiEvent::Instant { id, event } => self.instant_event(id, event),
                UiEvent::Loaded { deck, result } => {
                    self.status_line = match result {
                        Ok(t) => format!("deck {deck}: loaded '{t}'"),
                        Err(e) => format!("deck {deck}: {e}"),
                    };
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

    // ---------------------------------------------------------------- panels

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Wheelsync").strong());
            ui.separator();
            ui.label(format!("Audio: {}", self.deps.audio_status));
            ui.separator();
            match &self.deps.link {
                None => {
                    ui.label("Link: disabled");
                }
                Some(link) => {
                    let st = link.status();
                    let addr = st.local_addr.map_or("-".into(), |a| a.to_string());
                    ui.label(format!(
                        "Link: ws://{addr}  mDNS {}",
                        if st.mdns_active { "on" } else { "off" }
                    ));
                    let label = match st.active_device() {
                        Some(name) => RichText::new(format!("● {name} in control"))
                            .color(Color32::LIGHT_GREEN),
                        None => RichText::new("no iPad in control").color(Color32::GRAY),
                    };
                    ui.label(label);
                    let viewers = st.viewers();
                    if !viewers.is_empty() {
                        let text = format!("viewing: {}", viewers.join(", "));
                        ui.label(RichText::new(text).color(Color32::GRAY));
                    }
                    if let Some(pin) = st.pin_to_display {
                        ui.separator();
                        ui.label(
                            RichText::new(format!("Pairing PIN: {pin}"))
                                .size(20.0)
                                .strong()
                                .color(Color32::YELLOW),
                        );
                    }
                }
            }
            if !self.status_line.is_empty() {
                ui.separator();
                ui.label(RichText::new(&self.status_line).italics());
            }
        });
    }

    fn library_panel(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.heading("Library");
        ui.horizontal(|ui| {
            ui.label("Search");
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("title or artist")
                    .desired_width(f32::INFINITY),
            );
        });
        self.refresh_library(false);
        ui.label(RichText::new(format!("{} tracks", self.total_tracks)).small());
        let mut to_load = None;
        egui::ScrollArea::vertical()
            .id_salt("library")
            .max_height(ui.available_height() * 0.5)
            .show(ui, |ui| {
                egui::Grid::new("tracks")
                    .striped(true)
                    .num_columns(6)
                    .show(ui, |ui| {
                        ui.strong("Title");
                        ui.strong("Artist");
                        ui.strong("BPM");
                        ui.strong("Key");
                        ui.strong("Time");
                        ui.strong("Load");
                        ui.end_row();
                        for t in &self.tracks {
                            ui.label(&t.title);
                            ui.label(&t.artist);
                            let bpm = t.bpm.map(|b| format!("{b:.1}"));
                            ui.label(analysed_label(bpm, t.analysis_status));
                            let key = t.key.map(|k| k.camelot());
                            ui.label(analysed_label(key, t.analysis_status));
                            ui.label(format_time(t.duration_ms as f64 / 1000.0));
                            ui.horizontal(|ui| {
                                for d in DeckId::ALL {
                                    if ui.small_button(d.to_string()).clicked() {
                                        to_load = Some((d, t.clone()));
                                    }
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
        if let Some((d, t)) = to_load {
            self.load(d, &t);
        }

        ui.separator();
        ui.heading("YouTube");
        if let Some(n) = &self.deps.tools_notice {
            ui.colored_label(Color32::LIGHT_RED, n);
            ui.hyperlink_to(
                "How to fix this (README: Troubleshooting)",
                wheelsync_library::tools::TROUBLESHOOTING_URL,
            );
        }
        let mut do_search = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.yt_query)
                    .hint_text("search or paste a URL")
                    .desired_width(220.0),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                do_search = true;
            }
            if ui
                .add_enabled(!self.yt_busy, egui::Button::new("Search"))
                .clicked()
            {
                do_search = true;
            }
            let is_url = wheelsync_library::youtube::parse_video_id(&self.yt_query).is_some();
            if ui
                .add_enabled(is_url, egui::Button::new("Download from YouTube"))
                .clicked()
            {
                let url = self.yt_query.clone();
                self.start_download(url.clone(), url, ctx);
            }
        });
        if do_search && !self.yt_query.trim().is_empty() {
            self.yt_search(ctx);
        }
        if self.yt_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("searching…");
            });
        }
        if let Some(e) = &self.yt_error {
            ui.colored_label(Color32::LIGHT_RED, e);
            if e.contains(wheelsync_library::tools::TROUBLESHOOTING_URL) {
                ui.hyperlink_to(
                    "Open the troubleshooting guide",
                    wheelsync_library::tools::TROUBLESHOOTING_URL,
                );
            }
        }
        let mut dl = None;
        let mut instant = None;
        egui::ScrollArea::vertical()
            .id_salt("yt")
            .max_height(160.0)
            .show(ui, |ui| {
                for r in &self.yt_results {
                    ui.horizontal(|ui| {
                        if ui.small_button("⬇ Download").clicked() {
                            dl = Some((r.url.clone(), r.title.clone()));
                        }
                        // Instant play: stream on the deck now, download in the background.
                        for d in DeckId::ALL {
                            if ui
                                .small_button(format!("▶{d}"))
                                .on_hover_text(format!("Play on deck {d} while downloading"))
                                .clicked()
                            {
                                instant = Some((r.url.clone(), r.title.clone(), d));
                            }
                        }
                        let dur = r
                            .duration_s
                            .map_or(String::new(), |d| format!(" ({})", format_time(d as f64)));
                        ui.label(format!("{} — {}{dur}", r.title, r.uploader));
                    });
                }
            });
        if let Some((url, title)) = dl {
            self.start_download(url, title, ctx);
        }
        if let Some((url, title, deck)) = instant {
            self.start_instant(url, title, deck, ctx);
        }
        let mut retry = None;
        for d in self.downloads.iter().rev().take(6) {
            ui.horizontal(|ui| {
                if d.finished {
                    ui.label(&d.status);
                } else {
                    ui.add(
                        egui::ProgressBar::new(d.percent / 100.0)
                            .desired_width(120.0)
                            .text(&d.status),
                    );
                }
                if let Some(s) = d.instant.as_ref().filter(|_| !d.finished)
                    && ui
                        .small_button("■")
                        .on_hover_text("Stop streaming and cancel the download")
                        .clicked()
                {
                    s.stop();
                }
                if d.failed && ui.small_button("Retry").clicked() {
                    retry = Some((d.url.clone(), d.label.clone()));
                }
                ui.label(RichText::new(&d.label).small());
            });
        }
        if let Some((url, label)) = retry {
            self.start_download(url, label, ctx);
        }
    }

    fn deck_panel(&mut self, ui: &mut Ui, deck: DeckId, s: &DeckState) {
        let i = deck.index();
        let meta = self
            .deps
            .engine
            .track_meta(deck)
            .filter(|m| Some(m.track_id) == s.track_id);
        ui.horizontal(|ui| {
            ui.heading(format!("Deck {deck}"));
            if let Some(m) = &meta {
                ui.label(RichText::new(format!("{} — {}", m.artist, m.title)).strong());
            } else {
                ui.label(RichText::new("empty").color(Color32::GRAY));
            }
        });
        ui.horizontal(|ui| {
            ui.monospace(format!(
                "{} / {}",
                format_time(s.position_s),
                format_time(s.duration_s)
            ));
            ui.separator();
            let bpm = s
                .effective_bpm()
                .map_or("--.-".into(), |b| format!("{b:.2}"));
            ui.monospace(format!("BPM {bpm}"));
            ui.monospace(format!("{:+.2}%", (s.tempo_ratio - 1.0) * 100.0));
            if let Some(k) = s.key {
                ui.monospace(k.camelot());
            }
            if s.sync_enabled {
                ui.colored_label(Color32::LIGHT_BLUE, "SYNC");
            }
        });
        let dur = s.duration_s.max(1e-9);
        let bins = meta
            .as_ref()
            .map(|m| m.overview.bins.as_slice())
            .unwrap_or(&[]);
        let hot: Vec<f64> = s.hot_cues.iter().flatten().map(|c| c / dur).collect();
        let lr = match (s.loop_in_s, s.loop_out_s) {
            (Some(a), Some(b)) if s.loop_active => Some((a / dur, b / dur)),
            _ => None,
        };
        if let Some(f) = overview(
            ui,
            bins,
            s.position_s / dur,
            Some(s.cue_point_s / dur),
            &hot,
            lr,
            56.0,
        ) && s.track_id.is_some()
        {
            self.control(ControlEvent::Seek {
                deck,
                position_s: f * dur,
            });
        }

        ui.horizontal(|ui| {
            let cue = ui.add(
                egui::Button::new(RichText::new("CUE").strong()).min_size(egui::vec2(56.0, 32.0)),
            );
            let down = cue.is_pointer_button_down_on();
            if down != self.cue_held[i] {
                self.cue_held[i] = down;
                let action = if down {
                    TransportAction::CueDown
                } else {
                    TransportAction::CueUp
                };
                self.control(ControlEvent::Transport { deck, action });
            }
            let play_label = if s.playing { "⏸ PAUSE" } else { "▶ PLAY" };
            if ui
                .add(
                    egui::Button::new(RichText::new(play_label).strong())
                        .min_size(egui::vec2(80.0, 32.0)),
                )
                .clicked()
            {
                self.control(ControlEvent::Transport {
                    deck,
                    action: TransportAction::TogglePlay,
                });
            }
            if ui.button("SYNC").clicked() {
                self.control(ControlEvent::Sync {
                    deck,
                    action: SyncAction::BeatMatchOnce,
                });
            }
            let mut lock = s.sync_enabled;
            if ui.toggle_value(&mut lock, "LOCK").changed() {
                let action = if lock {
                    SyncAction::Enable
                } else {
                    SyncAction::Disable
                };
                self.control(ControlEvent::Sync { deck, action });
            }
            ui.separator();
            ui.label("Pitch");
            let r = ui.add(egui::Slider::new(&mut self.pitch[i], -1.0..=1.0).show_value(false));
            if r.double_clicked() {
                self.pitch[i] = 0.0;
            }
            let mut range = self.pitch_range[i];
            egui::ComboBox::from_id_salt(("range", i))
                .width(60.0)
                .selected_text(format!("±{range}%"))
                .show_ui(ui, |ui| {
                    for r in [8u8, 16, 50] {
                        ui.selectable_value(&mut range, r, format!("±{r}%"));
                    }
                });
            if r.changed() || r.double_clicked() || range != self.pitch_range[i] {
                self.pitch_range[i] = range;
                self.control(ControlEvent::Pitch {
                    deck,
                    position: self.pitch[i],
                    range_pct: range,
                });
            }
        });

        ui.horizontal(|ui| {
            ui.label("Hot cues");
            for (n, c) in s.hot_cues.iter().enumerate() {
                let txt = RichText::new(format!("{}", n + 1)).color(if c.is_some() {
                    Color32::LIGHT_BLUE
                } else {
                    Color32::GRAY
                });
                let r = ui
                    .add(egui::Button::new(txt).min_size(egui::vec2(26.0, 22.0)))
                    .on_hover_text("click: jump (or set if empty) · right-click: clear");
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

        ui.horizontal(|ui| {
            ui.label("Loop");
            let loop_btn = |ui: &mut Ui, label: &str| ui.small_button(label).clicked();
            for (label, action) in [
                ("IN", LoopAction::LoopIn),
                ("OUT", LoopAction::LoopOut),
                ("EXIT", LoopAction::Exit),
                ("RELOOP", LoopAction::Reloop),
                ("½", LoopAction::Halve),
                ("×2", LoopAction::Double),
            ] {
                if loop_btn(ui, label) {
                    self.control(ControlEvent::Loop {
                        deck,
                        action,
                        beats: 0.0,
                    });
                }
            }
            ui.separator();
            for beats in [1.0f32, 2.0, 4.0, 8.0] {
                if loop_btn(ui, &format!("{beats}")) {
                    self.control(ControlEvent::Loop {
                        deck,
                        action: LoopAction::AutoBeat,
                        beats,
                    });
                }
            }
            if s.loop_active {
                ui.colored_label(Color32::LIGHT_GREEN, "LOOP");
            }
        });

        ui.horizontal(|ui| {
            ui.label("FX");
            for (kind, label) in [
                (FxKind::Echo, "Echo"),
                (FxKind::Reverb, "Reverb"),
                (FxKind::FilterSweep, "Sweep"),
                (FxKind::BeatLoop, "Beat loop"),
            ] {
                let mut on = s.fx[kind as usize].enabled;
                if ui.toggle_value(&mut on, label).changed() {
                    let action = if on { FxAction::On } else { FxAction::Off };
                    self.control(ControlEvent::Fx {
                        deck,
                        kind,
                        action,
                        amount: self.fx_amount[i],
                        beats: self.fx_beats[i],
                    });
                }
            }
            let a = ui.add(egui::Slider::new(&mut self.fx_amount[i], 0.0..=1.0).text("amount"));
            let mut beats = self.fx_beats[i];
            egui::ComboBox::from_id_salt(("beats", i))
                .width(56.0)
                .selected_text(format!("{beats} b"))
                .show_ui(ui, |ui| {
                    for b in [0.25f32, 0.5, 0.75, 1.0, 2.0, 4.0] {
                        ui.selectable_value(&mut beats, b, format!("{b} b"));
                    }
                });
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
    }

    fn mixer_panel(&mut self, ui: &mut Ui, snap: &EngineSnapshot) {
        ui.heading("Mixer");
        ui.columns(2, |cols| {
            for d in DeckId::ALL {
                let ui = &mut cols[d.index()];
                let ch = &mut self.mixer.channels[d.index()];
                let mut evs = vec![];
                ui.label(RichText::new(format!("Channel {d}")).strong());
                if ui
                    .add(egui::Slider::new(&mut ch.trim_db, -12.0..=12.0).text("trim dB"))
                    .changed()
                {
                    evs.push(ControlEvent::Trim {
                        deck: d,
                        gain_db: ch.trim_db,
                    });
                }
                for (band, label) in [
                    (EqBand::High, "high"),
                    (EqBand::Mid, "mid"),
                    (EqBand::Low, "low"),
                ] {
                    let r = ui.add(
                        egui::Slider::new(&mut ch.eq_db[band as usize], -26.0..=6.0).text(label),
                    );
                    if r.double_clicked() {
                        ch.eq_db[band as usize] = 0.0;
                    }
                    if r.changed() || r.double_clicked() {
                        evs.push(ControlEvent::Eq {
                            deck: d,
                            band,
                            gain_db: ch.eq_db[band as usize],
                        });
                    }
                }
                let r = ui.add(egui::Slider::new(&mut ch.filter, -1.0..=1.0).text("filter"));
                if r.double_clicked() {
                    ch.filter = 0.0;
                }
                if r.changed() || r.double_clicked() {
                    evs.push(ControlEvent::Filter {
                        deck: d,
                        value: ch.filter,
                    });
                }
                if ui
                    .add(egui::Slider::new(&mut ch.fader, 0.0..=1.0).text("volume"))
                    .changed()
                {
                    evs.push(ControlEvent::ChannelFader {
                        deck: d,
                        value: ch.fader,
                    });
                }
                if ui.checkbox(&mut ch.cue, "headphone cue").changed() {
                    evs.push(ControlEvent::HeadphoneCue {
                        deck: d,
                        enabled: ch.cue,
                    });
                }
                meter(ui, snap.meters.deck[d.index()], 140.0);
                for ev in evs {
                    self.deps.engine.control(ev);
                }
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("A");
            let r =
                ui.add(egui::Slider::new(&mut self.mixer.crossfader, -1.0..=1.0).show_value(false));
            if r.double_clicked() {
                self.mixer.crossfader = 0.0;
            }
            if r.changed() || r.double_clicked() {
                self.control(ControlEvent::Crossfader {
                    position: self.mixer.crossfader,
                });
            }
            ui.label("B");
            let mut curve = self.mixer.curve;
            egui::ComboBox::from_id_salt("curve")
                .selected_text(format!("{curve:?}"))
                .show_ui(ui, |ui| {
                    for c in [
                        CrossfaderCurve::Smooth,
                        CrossfaderCurve::Linear,
                        CrossfaderCurve::Sharp,
                    ] {
                        ui.selectable_value(&mut curve, c, format!("{c:?}"));
                    }
                });
            if curve != self.mixer.curve {
                self.mixer.curve = curve;
                self.control(ControlEvent::CrossfaderCurve { curve });
            }
        });
        ui.horizontal(|ui| {
            if ui
                .add(egui::Slider::new(&mut self.mixer.master_volume, 0.0..=1.0).text("master"))
                .changed()
            {
                self.control(ControlEvent::MasterVolume {
                    value: self.mixer.master_volume,
                });
            }
            if ui
                .add(egui::Slider::new(&mut self.mixer.headphone_mix, 0.0..=1.0).text("cue/master"))
                .changed()
            {
                self.control(ControlEvent::HeadphoneMix {
                    value: self.mixer.headphone_mix,
                });
            }
        });
        ui.horizontal(|ui| {
            ui.label("L");
            meter(ui, snap.meters.master_l, 180.0);
        });
        ui.horizontal(|ui| {
            ui.label("R");
            meter(ui, snap.meters.master_r, 180.0);
        });
    }
}

impl eframe::App for WheelsyncApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        let snap = self.deps.engine.snapshot();
        let dragging = ctx.input(|i| i.pointer.any_down());
        self.sync_from_engine(&snap, dragging);

        egui::Panel::top("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("library")
            .default_size(430.0)
            .resizable(true)
            .show(ui, |ui| self.library_panel(ui, &ctx));
        egui::Panel::right("mixer")
            .default_size(320.0)
            .resizable(true)
            .show(ui, |ui| self.mixer_panel(ui, &snap));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for d in DeckId::ALL {
                    egui::Frame::group(ui.style())
                        .show(ui, |ui| self.deck_panel(ui, d, &snap.decks[d.index()]));
                    ui.add_space(8.0);
                }
            });
        });
        // Playheads and meters move continuously.
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysed_columns_show_the_value_or_the_status() {
        use AnalysisStatus::*;
        for status in [Pending, Done, Failed] {
            assert_eq!(analysed_label(Some("8A".into()), status), "8A");
        }
        assert_eq!(analysed_label(None, Pending), "analysing…");
        assert_eq!(analysed_label(None, Done), "–");
        assert_eq!(analysed_label(None, Failed), "–");
    }
}
