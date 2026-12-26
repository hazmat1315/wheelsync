//! Practice drills in the Coach tab: pick a drill and a track pair, then run it. Loading
//! the pair, the per-rep re-cue (sent as automation) and the recording all go through the
//! same machinery as a free practice mix; the guided first mix shares the pair loader.

use super::{CoachView, Job};
use crate::icons::Icon;
use crate::theme::{Theme, radius, space};
use crate::widgets::{Pad, caption};
use eframe::egui::{self, CornerRadius, Frame, Margin, RichText, Ui};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wheelsync_audio::EngineHandle;
use wheelsync_audio::engine::TrackMeta;
use wheelsync_coach::drill::{DEFAULT_REPS, DEFAULT_TARGET, DrillKind, DrillPlan, MAX_REPS};
use wheelsync_coach::guided::{Candidate, beats_to_phrase, countdown_text, pick_pair};
use wheelsync_coach::practice;
use wheelsync_coach::testkit::{Synth, synth_track};
use wheelsync_core::DeckId;
use wheelsync_library::settings::CoachSettings;

/// Built-in practice loops (synthetic, exact grids) for when the library has no pair.
pub(crate) const DEMO_OUT: u64 = u64::MAX - 2;
pub(crate) const DEMO_IN: u64 = u64::MAX - 3;
const DEMO_BPM: f64 = 124.0;
const DEMO_S: f64 = 240.0;
const CANDIDATES_REFRESH: Duration = Duration::from_secs(10);

pub(crate) fn is_demo(id: u64) -> bool {
    id == DEMO_OUT || id == DEMO_IN
}

/// The built-in pair, offered after library tracks.
pub(crate) fn demo_candidates() -> [Candidate; 2] {
    let c = |id, label: &str| Candidate {
        id,
        label: label.into(),
        bpm: Some(DEMO_BPM as f32),
        key: wheelsync_core::MusicalKey::parse_camelot("8A"),
        duration_s: DEMO_S,
    };
    [
        c(DEMO_OUT, "Practice loop A (built in)"),
        c(DEMO_IN, "Practice loop B (built in)"),
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LoadPurpose {
    Drill {
        kind: DrillKind,
        reps: u32,
        target: f32,
        /// The curriculum lesson the drill is practice for.
        lesson: Option<String>,
    },
    Guided,
}

/// What loaded onto the decks.
#[derive(Debug, Clone)]
pub(crate) struct LoadedPair {
    pub out: Arc<TrackMeta>,
    pub inc: Arc<TrackMeta>,
    pub out_label: String,
    pub in_label: String,
}

pub(crate) struct DrillState {
    pub kind: DrillKind,
    pub out: Option<u64>,
    pub inc: Option<u64>,
    pub reps: u32,
    pub target: f32,
    pub candidates: Vec<Candidate>,
    read: Option<Instant>,
    pub loading: bool,
    /// The running drill's tempos (for each rep's re-cue).
    pub bpms: (Option<f32>, Option<f32>),
    /// Set up from a course lesson: the drill is graded against it.
    pub lesson: Option<String>,
}

impl Default for DrillState {
    fn default() -> Self {
        DrillState {
            kind: DrillKind::Loop,
            out: None,
            inc: None,
            reps: DEFAULT_REPS,
            target: DEFAULT_TARGET,
            candidates: vec![],
            read: None,
            loading: false,
            bpms: (None, None),
            lesson: None,
        }
    }
}

fn load_one(
    engine: &EngineHandle,
    library: &std::sync::Mutex<wheelsync_library::Library>,
    deck: DeckId,
    c: &Candidate,
) -> Result<Arc<TrackMeta>, String> {
    if is_demo(c.id) {
        let mut s = Synth::new(DEMO_BPM, DEMO_S);
        if c.id == DEMO_IN {
            s.bass_hz = 49.0;
        }
        let t = synth_track(c.id, &c.label, &s);
        let meta = t.meta.clone();
        engine.load(deck, t);
        Ok(meta)
    } else {
        wheelsync_link::services::load_library_track(engine, library, deck, c.id)
            .map_err(|e| format!("Could not load {}: {e}", c.label))
    }
}

impl CoachView {
    /// Analysed library tracks plus the built-in pair.
    pub(super) fn candidates(&mut self) -> Vec<Candidate> {
        if self
            .drill
            .read
            .is_none_or(|t| t.elapsed() > CANDIDATES_REFRESH)
        {
            self.drill.read = Some(Instant::now());
            let tracks = self.library.lock().unwrap().list_tracks(0, 5000);
            let mut v: Vec<Candidate> = tracks
                .map(|ts| ts.iter().filter_map(Candidate::from_track).collect())
                .unwrap_or_default();
            v.sort_by_key(|c| c.label.to_lowercase());
            v.extend(demo_candidates());
            self.drill.candidates = v;
        }
        self.drill.candidates.clone()
    }

    /// The easiest library pair, else the built-in one.
    pub(super) fn default_pair(&mut self) -> (Candidate, Candidate) {
        let lib: Vec<Candidate> = self
            .candidates()
            .into_iter()
            .filter(|c| !is_demo(c.id))
            .collect();
        pick_pair(&lib).unwrap_or_else(|| {
            let [a, b] = demo_candidates();
            (a, b)
        })
    }

    /// Load `out` on deck A and `inc` on deck B on a worker thread.
    pub(super) fn load_pair(&mut self, out: Candidate, inc: Candidate, purpose: LoadPurpose) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.drill.loading = true;
        let (lib, tx) = (self.library.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let result = load_one(&engine, &lib, DeckId::A, &out).and_then(|o| {
                load_one(&engine, &lib, DeckId::B, &inc).map(|i| LoadedPair {
                    out: o,
                    inc: i,
                    out_label: out.label.clone(),
                    in_label: inc.label.clone(),
                })
            });
            let _ = tx.send(Job::Loaded { purpose, result });
        });
    }

    /// A pair finished loading: start the drill (or cue the guided mix).
    pub(super) fn pair_loaded(
        &mut self,
        purpose: LoadPurpose,
        result: Result<LoadedPair, String>,
        settings: &CoachSettings,
    ) {
        self.drill.loading = false;
        let pair = match result {
            Ok(p) => p,
            Err(e) => {
                self.notice = Some((false, e));
                if purpose == LoadPurpose::Guided {
                    self.guided = None;
                }
                return;
            }
        };
        let Some(engine) = self.engine.clone() else {
            return;
        };
        match purpose {
            LoadPurpose::Guided => {
                for ev in wheelsync_coach::guided::cue_events(
                    pair.out.bpm,
                    pair.inc.bpm,
                    pair.inc.start_offset_s,
                ) {
                    engine.control_automation(ev);
                }
            }
            LoadPurpose::Drill {
                kind,
                reps,
                target,
                lesson,
            } => {
                let plan = DrillPlan::new(
                    kind,
                    pair.out.track_id,
                    pair.inc.track_id,
                    &pair.out_label,
                    &pair.in_label,
                    reps,
                    target,
                    pair.out.start_offset_s,
                    pair.inc.start_offset_s,
                );
                self.drill.bpms = (pair.out.bpm, pair.inc.bpm);
                match practice::start_lesson(
                    engine,
                    &self.library,
                    &self.root,
                    settings,
                    kind.key(),
                    Some(plan),
                    lesson.as_deref(),
                ) {
                    Ok(p) => {
                        self.active = Some(p);
                        self.list_read = None;
                        self.notice = None;
                        self.next_rep();
                    }
                    Err(e) => {
                        self.notice = Some((false, format!("Could not start the drill: {e}")))
                    }
                }
            }
        }
    }

    /// Start the next rep: mark it and re-cue both decks.
    pub(super) fn next_rep(&mut self) {
        let (Some(engine), Some(active)) = (self.engine.clone(), self.active.as_mut()) else {
            return;
        };
        let Some(rep) = active.mark_rep() else {
            return;
        };
        let plan = active.drill.as_ref().expect("marked a drill rep");
        for ev in plan.rep_setup(rep, self.drill.bpms.0, self.drill.bpms.1) {
            engine.control_automation(ev);
        }
    }

    pub(super) fn drills_panel(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        let p = theme.p;
        let running = self.active.as_ref().and_then(|a| a.drill.clone());
        egui::ScrollArea::vertical()
            .id_salt("coach-drills")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(720.0);
                if let Some((ok, msg)) = &self.notice {
                    ui.label(RichText::new(msg).size(12.0).color(if *ok { p.success } else { p.danger }));
                }
                if let Some(plan) = running {
                    self.drill_runner(ui, theme, settings, &plan);
                    return;
                }
                if self.active.is_some() {
                    ui.label(
                        RichText::new("A practice recording is running. Stop it to start a drill.")
                            .color(p.text_dim),
                    );
                    return;
                }
                self.lesson_drill_banner(ui, theme);
                caption(ui, theme, "DRILL");
                crate::widgets::segmented(
                    ui,
                    theme,
                    &mut self.drill.kind,
                    &[
                        (DrillKind::Loop, "LOOP"),
                        (DrillKind::TempoLadder, "TEMPO LADDER"),
                        (DrillKind::Blind, "BLIND"),
                    ],
                    120.0,
                );
                let kind = self.drill.kind;
                ui.label(RichText::new(kind.intro()).size(12.5).color(p.text_dim));
                ui.label(
                    RichText::new(format!("Each rep is scored on {}.", kind.scored_on()))
                        .size(12.0)
                        .color(p.text_faint),
                );
                ui.add_space(space::S);
                caption(ui, theme, "TRACKS");
                let cands = self.candidates();
                if self.drill.out.is_none() || self.drill.inc.is_none() {
                    let (a, b) = self.default_pair();
                    self.drill.out.get_or_insert(a.id);
                    self.drill.inc.get_or_insert(b.id);
                }
                for (name, slot) in [("Outgoing (deck A)", 0), ("Incoming (deck B)", 1)] {
                    let cur = if slot == 0 { self.drill.out } else { self.drill.inc };
                    let label = cands
                        .iter()
                        .find(|c| Some(c.id) == cur)
                        .map_or("Pick a track".to_owned(), cand_label);
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            egui::vec2(120.0, 20.0),
                            egui::Label::new(RichText::new(name).size(12.0).color(p.text_dim)),
                        );
                        egui::ComboBox::from_id_salt(("drill-track", slot))
                            .width(360.0)
                            .selected_text(label)
                            .show_ui(ui, |ui| {
                                for c in &cands {
                                    let target = if slot == 0 {
                                        &mut self.drill.out
                                    } else {
                                        &mut self.drill.inc
                                    };
                                    ui.selectable_value(target, Some(c.id), cand_label(c));
                                }
                            });
                    });
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Reps").size(12.0).color(p.text_dim));
                    ui.add(egui::Slider::new(&mut self.drill.reps, 1..=MAX_REPS));
                    ui.add_space(space::M);
                    ui.label(RichText::new("Pass mark").size(12.0).color(p.text_dim));
                    ui.add(egui::Slider::new(&mut self.drill.target, 50.0..=95.0).step_by(5.0));
                });
                if kind == DrillKind::TempoLadder {
                    let plan = DrillPlan::new(kind, 0, 0, "", "", self.drill.reps, 0.0, 0.0, 0.0);
                    let rungs: Vec<String> = (0..self.drill.reps)
                        .map(|r| format!("{:+.0}%", plan.offset_pct(r)))
                        .collect();
                    ui.label(
                        RichText::new(format!("Incoming deck starts each rep at {}", rungs.join(", ")))
                            .size(12.0)
                            .color(p.text_faint),
                    );
                }
                let same = self.drill.out == self.drill.inc;
                if same {
                    ui.label(RichText::new("Pick two different tracks.").size(12.0).color(p.warning));
                }
                ui.add_space(space::S);
                let ok = self.engine.is_some() && !same && !self.drill.loading && self.guided.is_none();
                if ui
                    .add(
                        Pad::new(theme, if self.drill.loading { "LOADING…" } else { "START DRILL" })
                            .with_icon(Icon::Play)
                            .size(160.0, 32.0)
                            .enabled(ok),
                    )
                    .clicked()
                {
                    let find = |id| cands.iter().find(|c| Some(c.id) == id).cloned();
                    if let (Some(o), Some(i)) = (find(self.drill.out), find(self.drill.inc)) {
                        self.load_pair(
                            o,
                            i,
                            LoadPurpose::Drill {
                                kind,
                                reps: self.drill.reps,
                                target: self.drill.target,
                                lesson: lesson_for(self.drill.lesson.as_deref(), kind),
                            },
                        );
                    }
                }
                ui.label(
                    RichText::new(
                        "Each rep: deck A restarts from its first downbeat, deck B waits on its cue. \
                         Mix A into B, then press Next rep. Results land in the session list.",
                    )
                    .size(12.0)
                    .color(p.text_faint),
                );
            });
    }

    fn drill_runner(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        settings: &CoachSettings,
        plan: &DrillPlan,
    ) {
        let p = theme.p;
        let rep = plan.reps_started();
        Frame::new()
            .fill(p.raised)
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(Margin::same(space::M as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!("{} · rep {rep} of {}", plan.kind.label(), plan.reps))
                        .font(Theme::strong(16.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(format!("{} → {}", plan.out_label, plan.in_label))
                        .size(12.5)
                        .color(p.text_dim),
                );
                if let Some(e) = &self.engine {
                    let s = e.snapshot();
                    let a = &s.decks[DeckId::A.index()];
                    if let Some(bpm) = a.original_bpm.filter(|_| a.playing) {
                        let left = beats_to_phrase(bpm as f64, a.beat_offset_s, a.position_s, 4);
                        ui.label(
                            RichText::new(format!("Deck A's next phrase in {}", countdown_text(left, 4)))
                                .font(Theme::mono(14.0))
                                .color(p.text),
                        );
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                    }
                }
                let off = plan.offset_pct(rep.saturating_sub(1));
                if plan.kind == DrillKind::TempoLadder {
                    ui.label(
                        RichText::new(format!(
                            "Deck B starts {off:+.0}% off deck A's tempo. Match it with the pitch fader before you bring it in."
                        ))
                        .size(12.5)
                        .color(p.text),
                    );
                }
                if plan.kind.hides_bpm() {
                    ui.label(
                        RichText::new("BPM and tempo readouts are hidden. Match deck B by ear.")
                            .size(12.5)
                            .color(p.warning),
                    );
                }
                ui.add_space(space::S);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    if ui
                        .add(Pad::new(theme, "NEXT REP").size(120.0, 30.0).enabled(!plan.done()))
                        .on_hover_text("Re-cue both decks and start the next rep")
                        .clicked()
                    {
                        self.next_rep();
                    }
                    if ui
                        .add(
                            Pad::new(theme, if plan.done() { "FINISH" } else { "FINISH EARLY" })
                                .accent(p.danger)
                                .size(130.0, 30.0),
                        )
                        .clicked()
                    {
                        self.stop(settings);
                        self.mode = super::Mode::Sessions;
                    }
                });
            });
    }
}

/// The lesson a drill is graded against: the course lesson it was set up from, as long
/// as the learner kept that lesson's drill kind.
pub(crate) fn lesson_for(lesson: Option<&str>, kind: DrillKind) -> Option<String> {
    let l = lesson?;
    let p = wheelsync_coach::curriculum::plan_of(l)?;
    (p.mode == wheelsync_coach::curriculum::Mode::Drill(kind)).then(|| l.to_owned())
}

impl CoachView {
    /// "Practising lesson …" above the drill picker, while one is set.
    fn lesson_drill_banner(&mut self, ui: &mut Ui, theme: &Theme) {
        let p = theme.p;
        let Some(id) = self.drill.lesson.clone() else {
            return;
        };
        let (Some(l), Some(plan)) = (
            wheelsync_coach::content::content().lesson(&id),
            wheelsync_coach::curriculum::plan_of(&id),
        ) else {
            self.drill.lesson = None;
            return;
        };
        Frame::new()
            .fill(p.raised)
            .corner_radius(CornerRadius::same(radius::MEDIUM))
            .inner_margin(Margin::same(space::S as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    caption(ui, theme, "LESSON");
                    ui.label(
                        RichText::new(&l.title)
                            .font(Theme::strong(13.0))
                            .color(p.text),
                    );
                    if ui
                        .add(Pad::new(theme, "Leave lesson").size(110.0, 24.0))
                        .clicked()
                    {
                        self.drill.lesson = None;
                    }
                });
                ui.label(RichText::new(plan.pass_rule()).size(12.0).color(p.text));
                if lesson_for(Some(&id), self.drill.kind).is_none() {
                    ui.label(
                        RichText::new(
                            "You changed the drill type, so this run won't count for the lesson.",
                        )
                        .size(12.0)
                        .color(p.warning),
                    );
                }
            });
        ui.add_space(space::XS);
    }
}

fn cand_label(c: &Candidate) -> String {
    match c.bpm {
        Some(b) => format!("{} · {b:.1} BPM", c.label),
        None => c.label.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lesson_drills_keep_the_lesson_only_for_its_kind() {
        let l = Some("beatmatching.tempo_ladder");
        assert_eq!(
            lesson_for(l, DrillKind::TempoLadder).as_deref(),
            Some("beatmatching.tempo_ladder")
        );
        assert_eq!(lesson_for(l, DrillKind::Loop), None);
        assert_eq!(lesson_for(None, DrillKind::Loop), None);
        assert_eq!(
            lesson_for(Some("eq_mixing.gain_staging"), DrillKind::Loop),
            None,
            "free lesson"
        );
        assert_eq!(lesson_for(Some("nope.nope"), DrillKind::Loop), None);
    }

    #[test]
    fn demo_pair_is_a_valid_first_mix_pair() {
        let [a, b] = demo_candidates();
        let (x, y) = pick_pair(&[a.clone(), b.clone()]).unwrap();
        assert_eq!((x.id, y.id), (DEMO_IN, DEMO_OUT), "lower id first");
        assert!(is_demo(a.id) && is_demo(b.id) && !is_demo(7));
        assert_eq!(cand_label(&a), "Practice loop A (built in) · 124.0 BPM");
    }
}
