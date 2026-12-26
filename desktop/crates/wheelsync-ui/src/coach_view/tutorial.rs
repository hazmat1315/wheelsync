//! The guided first mix overlay: a floating card over the decks that walks the learner
//! through one transition, driven by [`wheelsync_coach::guided::Guided`] (the logic and
//! its tests live there). The recording is a normal practice session of kind `guided`,
//! so it is analysed, stored and opened in the Coach report like any other.

use super::drills::LoadPurpose;
use super::{CoachView, Mode};
use crate::theme::{Theme, space};
use crate::widgets::Pad;
use eframe::egui::{self, Align2, RichText};
use std::time::{Duration, Instant};
use wheelsync_coach::guided::{
    Effect, Guided, Observation, Step, beats_to_phrase, copy, countdown_text,
};
use wheelsync_coach::practice;
use wheelsync_core::DeckId;
use wheelsync_library::KIND_GUIDED;
use wheelsync_library::settings::CoachSettings;

pub(crate) struct GuidedState {
    g: Guided,
    t0: Instant,
    /// The guided recording's session id.
    session: Option<i64>,
    /// Transitions found once analysed (for the closing copy).
    transitions: Option<usize>,
    /// Ask the app to show the Coach tab.
    focus: bool,
}

impl CoachView {
    pub(super) fn open_guided(&mut self) {
        let (out, inc) = self.default_pair();
        self.guided = Some(GuidedState {
            g: Guided::new(out, inc),
            t0: Instant::now(),
            session: None,
            transitions: None,
            focus: false,
        });
    }

    /// True once when the guided mix wants the Coach tab shown (its report is ready).
    pub fn take_focus(&mut self) -> bool {
        self.guided
            .as_mut()
            .is_some_and(|g| std::mem::take(&mut g.focus))
    }

    /// Advance the walkthrough from the engine state; carry out its effects.
    pub(super) fn guided_tick(&mut self, settings: &CoachSettings) {
        let (Some(gs), Some(engine)) = (self.guided.as_mut(), self.engine.clone()) else {
            return;
        };
        let s = engine.snapshot();
        let (a, b) = (&s.decks[DeckId::A.index()], &s.decks[DeckId::B.index()]);
        let o = Observation {
            now_s: gs.t0.elapsed().as_secs_f64(),
            a_loaded: a.track_id == Some(gs.g.out.id),
            b_loaded: b.track_id == Some(gs.g.inc.id),
            a_playing: a.playing,
            b_playing: b.playing,
            crossfader: s.mixer.crossfader,
        };
        for e in gs.g.update(&o) {
            self.guided_effect(e, settings);
        }
    }

    fn guided_effect(&mut self, e: Effect, settings: &CoachSettings) {
        match e {
            Effect::LoadAndCue => {
                if let Some(gs) = &self.guided {
                    let (o, i) = (gs.g.out.clone(), gs.g.inc.clone());
                    self.load_pair(o, i, LoadPurpose::Guided);
                }
            }
            Effect::StartRecording => {
                let Some(engine) = self.engine.clone() else {
                    return;
                };
                // The walkthrough is lesson 1 of the course: grade it as such.
                let lesson = wheelsync_coach::curriculum::guided_lesson().id.clone();
                match practice::start_lesson(
                    engine,
                    &self.library,
                    &self.root,
                    settings,
                    KIND_GUIDED,
                    None,
                    Some(&lesson),
                ) {
                    Ok(p) => {
                        if let Some(gs) = self.guided.as_mut() {
                            gs.session = Some(p.id);
                        }
                        self.active = Some(p);
                        self.list_read = None;
                    }
                    Err(e) => {
                        self.notice = Some((false, format!("Could not start recording: {e}")));
                        self.guided = None;
                    }
                }
            }
            Effect::StopRecording => self.stop(settings),
        }
    }

    /// A stopped recording finished saving/analysing.
    pub(super) fn guided_finished(&mut self, id: i64) {
        let Some(gs) = self.guided.as_mut() else {
            return;
        };
        if gs.session != Some(id) {
            return;
        }
        gs.transitions = Some(
            self.library
                .lock()
                .unwrap()
                .get_session(id)
                .ok()
                .flatten()
                .map_or(0, |r| r.transition_count as usize),
        );
        gs.focus = true;
        self.mode = Mode::Sessions;
        self.filter = Default::default();
        self.selected = Some(id);
    }

    fn cancel_guided(&mut self, settings: &CoachSettings) {
        let recording = self
            .guided
            .as_ref()
            .and_then(|g| g.session)
            .is_some_and(|id| self.active.as_ref().is_some_and(|a| a.id == id));
        if recording {
            self.stop(settings);
        }
        self.guided = None;
    }

    /// The floating walkthrough card. Call every frame, whatever tab is showing.
    pub fn guided_overlay(&mut self, ctx: &egui::Context, theme: &Theme, settings: &CoachSettings) {
        let Some(gs) = &self.guided else {
            return;
        };
        let p = theme.p;
        let step = gs.g.step;
        let c = copy(step, gs.transitions.unwrap_or(1));
        let now = gs.t0.elapsed().as_secs_f64();
        let wrap_left = gs.g.wrap_left_s(now);
        let labels = (gs.g.out.label.clone(), gs.g.inc.label.clone());
        let analysing = step == Step::Report && gs.transitions.is_none();
        let countdown = (step == Step::BringInB)
            .then(|| self.engine.as_ref().map(|e| e.snapshot()))
            .flatten()
            .and_then(|s| {
                let a = s.decks[DeckId::A.index()];
                a.original_bpm
                    .map(|bpm| beats_to_phrase(bpm as f64, a.beat_offset_s, a.position_s, 4))
            });
        let mut action: Option<&str> = None;
        egui::Window::new("guided-first-mix")
            .title_bar(false)
            .resizable(false)
            .anchor(Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.spacing_mut().item_spacing.y = space::XS;
                ui.label(
                    RichText::new(format!(
                        "GUIDED FIRST MIX · STEP {} OF {}",
                        step.number(),
                        Step::ALL.len()
                    ))
                    .font(Theme::strong(10.5))
                    .color(p.text_faint),
                );
                ui.label(
                    RichText::new(&c.title)
                        .font(Theme::strong(15.0))
                        .color(p.text),
                );
                for line in &c.body {
                    ui.label(RichText::new(line).size(12.5).color(p.text_dim));
                }
                ui.add_space(space::XS);
                ui.label(
                    RichText::new(step.instruction())
                        .font(Theme::strong(13.0))
                        .color(p.text),
                );
                match step {
                    Step::Pick => {
                        ui.label(
                            RichText::new(format!("Deck A: {}\nDeck B: {}", labels.0, labels.1))
                                .size(12.0)
                                .color(p.text_faint),
                        );
                    }
                    Step::BringInB => {
                        if let Some(beats) = countdown {
                            let now = beats < 1.0 || beats > 31.0;
                            ui.label(
                                RichText::new(format!("Next phrase: {}", countdown_text(beats, 4)))
                                    .font(Theme::mono(18.0))
                                    .color(if now { p.success } else { p.text }),
                            );
                        }
                    }
                    Step::Wrap => {
                        if let Some(l) = wrap_left {
                            ui.label(
                                RichText::new(format!("Stopping in {l:.0} s"))
                                    .font(Theme::mono(14.0))
                                    .color(p.text_dim),
                            );
                        }
                    }
                    Step::Report if analysing => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Scoring your transition…").color(p.text_dim));
                        });
                    }
                    _ => {}
                }
                ui.add_space(space::S);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    if step == Step::Pick
                        && ui.add(Pad::new(theme, "START").size(90.0, 28.0)).clicked()
                    {
                        action = Some("start");
                    }
                    let close = if step == Step::Report {
                        "CLOSE"
                    } else {
                        "CANCEL"
                    };
                    if ui.add(Pad::new(theme, close).size(90.0, 28.0)).clicked() {
                        action = Some("close");
                    }
                });
                ctx.request_repaint_after(Duration::from_millis(100));
            });
        match action {
            Some("start") => {
                let effects = self
                    .guided
                    .as_mut()
                    .map(|g| g.g.begin())
                    .unwrap_or_default();
                for e in effects {
                    self.guided_effect(e, settings);
                }
            }
            Some("close") => self.cancel_guided(settings),
            _ => {}
        }
    }
}
