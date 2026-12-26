//! Course mode: the curriculum packs as a campaign. Pick a pack, see its lessons in
//! order with what each is scored on and how to pass, your attempts and best score, and
//! start the lesson's practice (its drill, a free recording or the guided first mix) or
//! mark a reading lesson done. Skill mastery sits with each pack, and as a radar in
//! the progress view. All lesson copy comes from the content library; all grading from
//! `wheelsync_coach::curriculum`.

use super::{CoachView, Mode};
use crate::icons::Icon;
use crate::theme::{Theme, radius, space};
use crate::widgets::{Pad, caption, format_date, progress_bar};
use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, RichText, Sense, Ui, vec2};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wheelsync_coach::content::content;
use wheelsync_coach::curriculum::{
    self, Course, LessonPlan, Mastery, Mode as LessonMode, Target, skill_label,
};
use wheelsync_coach::practice;
use wheelsync_library::settings::CoachSettings;
use wheelsync_library::{KIND_FREE, Library};

const REFRESH: Duration = Duration::from_secs(10);
const PACK_LIST_W: f32 = 250.0;

#[derive(Default)]
pub(crate) struct CourseState {
    read: Option<Instant>,
    pub data: Course,
    /// Selected pack and lesson.
    pub pack: Option<String>,
    pub lesson: Option<String>,
    error: Option<String>,
}

impl CourseState {
    pub fn stale(&mut self) {
        self.read = None;
    }

    pub fn ensure(&mut self, library: &Arc<Mutex<Library>>) {
        if self.read.is_some_and(|t| t.elapsed() < REFRESH) {
            return;
        }
        self.read = Some(Instant::now());
        match library.lock().unwrap().lesson_results() {
            Ok(r) => {
                self.data = curriculum::course(&r);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        if self.pack.is_none() {
            // Open on the pack of the next lesson.
            self.pack = self
                .data
                .next_lesson()
                .and_then(|l| l.split('.').next())
                .map(str::to_owned)
                .or_else(|| content().packs.first().map(|c| c.pack.id.clone()));
        }
        if self.lesson.is_none() {
            self.lesson = self
                .pack
                .as_deref()
                .and_then(|p| self.data.pack(p))
                .and_then(|p| p.next.clone());
        }
    }

    /// Show a lesson (from a report card's lesson banner).
    pub fn open(&mut self, lesson_id: &str) {
        self.pack = lesson_id.split('.').next().map(str::to_owned);
        self.lesson = Some(lesson_id.to_owned());
    }
}

fn mastery_color(theme: &Theme, m: Mastery) -> egui::Color32 {
    let p = theme.p;
    match m {
        Mastery::None => p.text_faint,
        Mastery::Bronze => egui::Color32::from_rgb(0xC8, 0x8A, 0x55),
        Mastery::Silver => egui::Color32::from_rgb(0xC4, 0xCB, 0xD6),
        Mastery::Gold => egui::Color32::from_rgb(0xF2, 0xC9, 0x4C),
    }
}

/// "Loop drill, 4 reps" / "Free practice mix" / "Guided walkthrough" / "Reading".
pub(crate) fn mode_label(p: &LessonPlan) -> String {
    match p.mode {
        LessonMode::Read => "Reading lesson".into(),
        LessonMode::Guided => "Guided walkthrough".into(),
        LessonMode::Free => "Free practice mix".into(),
        LessonMode::Drill(k) => format!("{}, {} reps", k.label(), p.reps),
    }
}

impl CoachView {
    /// Start a lesson's practice: the guided mix, a free recording tagged with the
    /// lesson, or the lesson's drill (preset in the drill picker, where the learner picks
    /// the two tracks).
    pub(super) fn start_lesson(&mut self, plan: &LessonPlan, settings: &CoachSettings) {
        match plan.mode {
            LessonMode::Read => {}
            LessonMode::Guided => self.open_guided(),
            LessonMode::Drill(kind) => {
                self.drill.kind = kind;
                self.drill.reps = plan.reps;
                self.drill.target = plan.drill_target();
                self.drill.lesson = Some(plan.lesson_id.clone());
                self.mode = Mode::Drills;
            }
            LessonMode::Free => {
                let Some(engine) = self.engine.clone() else {
                    return;
                };
                match practice::start_lesson(
                    engine,
                    &self.library,
                    &self.root,
                    settings,
                    KIND_FREE,
                    None,
                    Some(&plan.lesson_id),
                ) {
                    Ok(p) => {
                        self.active = Some(p);
                        self.notice = None;
                        self.list_read = None;
                        self.mode = Mode::Sessions;
                    }
                    Err(e) => {
                        self.notice = Some((false, format!("Could not start recording: {e}")))
                    }
                }
            }
        }
    }

    pub(super) fn course_panel(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        self.course.ensure(&self.library);
        let p = theme.p;
        if let Some(e) = &self.course.error {
            ui.label(RichText::new(format!("Library error: {e}")).color(p.danger));
        }
        let avail = ui.available_size();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = space::L;
            ui.allocate_ui_with_layout(
                vec2(PACK_LIST_W.min(avail.x * 0.35), avail.y),
                Layout::top_down(Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("course-packs")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.pack_list(ui, theme));
                },
            );
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), avail.y),
                Layout::top_down(Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("course-lessons")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.pack_detail(ui, theme, settings));
                },
            );
        });
    }

    fn pack_list(&mut self, ui: &mut Ui, theme: &Theme) {
        let p = theme.p;
        let d = &self.course.data;
        caption(
            ui,
            theme,
            &format!("COURSE · {}/{} LESSONS", d.done(), d.total()),
        );
        if let Some(next) = d.next_lesson().and_then(|l| content().lesson(l)) {
            let id = next.id.clone();
            if ui
                .add(
                    Pad::new(theme, &format!("Next: {}", next.title))
                        .with_icon(Icon::Play)
                        .size(ui.available_width().min(PACK_LIST_W), 28.0),
                )
                .on_hover_text("Open the first lesson you haven't passed yet")
                .clicked()
            {
                self.course.open(&id);
            }
        } else {
            ui.label(RichText::new("Every lesson passed.").color(p.success));
        }
        ui.add_space(space::S);
        for c in &content().packs {
            let pr = self.course.data.pack(&c.pack.id).cloned();
            let sel = self.course.pack.as_deref() == Some(&c.pack.id);
            let fill = if sel { p.control_active } else { p.raised };
            let resp = Frame::new()
                .fill(fill)
                .corner_radius(CornerRadius::same(radius::MEDIUM))
                .inner_margin(Margin::same(space::S as i8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("{}  {}", c.pack.order, c.pack.name))
                            .font(Theme::strong(12.5))
                            .color(p.text),
                    );
                    if let Some(pr) = &pr {
                        ui.horizontal(|ui| {
                            let frac = pr.done as f32 / pr.total.max(1) as f32;
                            progress_bar(ui, theme, frac, vec2(120.0, 6.0), p.success);
                            ui.label(
                                RichText::new(format!("{}/{}", pr.done, pr.total))
                                    .font(Theme::mono(11.0))
                                    .color(p.text_dim),
                            );
                        });
                    }
                })
                .response
                .interact(Sense::click());
            if resp.clicked() {
                self.course.pack = Some(c.pack.id.clone());
                self.course.lesson = pr.and_then(|p| p.next);
            }
            ui.add_space(space::XS);
        }
    }

    fn pack_detail(&mut self, ui: &mut Ui, theme: &Theme, settings: &CoachSettings) {
        let p = theme.p;
        let Some(cur) = self
            .course
            .pack
            .as_deref()
            .and_then(|id| content().pack(id))
        else {
            return;
        };
        ui.set_max_width(760.0);
        ui.label(
            RichText::new(&cur.pack.name)
                .font(Theme::strong(17.0))
                .color(p.text),
        );
        ui.label(RichText::new(&cur.pack.blurb).size(12.5).color(p.text_dim));
        // Skill mastery chips.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = space::M;
            for s in self
                .course
                .data
                .skills
                .iter()
                .filter(|s| s.pack_id == cur.pack.id)
            {
                ui.label(
                    RichText::new(format!("{} · {}", skill_label(&s.skill), s.level.label()))
                        .font(Theme::strong(11.5))
                        .color(mastery_color(theme, s.level)),
                )
                .on_hover_text(if s.measurable {
                    format!(
                        "{} scored attempts, recent {} · {}/{} lessons passed",
                        s.scored_attempts,
                        s.recent.map_or("–".into(), |r| format!("{r:.0}")),
                        s.lessons_done,
                        s.lessons_total
                    )
                } else {
                    "The coach can't measure this skill yet, so mastery stops at bronze.".into()
                });
            }
        });
        if let Some((ok, msg)) = &self.notice {
            ui.label(
                RichText::new(msg)
                    .size(12.0)
                    .color(if *ok { p.success } else { p.danger }),
            );
        }
        ui.add_space(space::S);
        let busy = self.active.is_some() || self.guided.is_some();
        for (i, l) in cur.lesson.iter().enumerate() {
            let plan = curriculum::plan(&cur.pack, i, l);
            let st = self.course.data.status(&l.id);
            let open = self.course.lesson.as_deref() == Some(&l.id);
            let resp = Frame::new()
                .fill(if open { p.raised } else { p.panel })
                .corner_radius(CornerRadius::same(radius::MEDIUM))
                .inner_margin(Margin::same(space::S as i8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (mark, color) = if st.passed {
                            ("✓", p.success)
                        } else if st.attempts > 0 {
                            ("…", p.warning)
                        } else {
                            ("○", p.text_faint)
                        };
                        ui.label(RichText::new(mark).font(Theme::strong(13.0)).color(color));
                        ui.label(
                            RichText::new(format!("{}. {}", i + 1, l.title))
                                .font(Theme::strong(13.0))
                                .color(p.text),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let status = if st.passed {
                                format!(
                                    "passed{}",
                                    st.completed_at
                                        .map_or(String::new(), |t| format!(" {}", format_date(t)))
                                )
                            } else if st.attempts > 0 {
                                format!(
                                    "{} attempt{}",
                                    st.attempts,
                                    if st.attempts == 1 { "" } else { "s" }
                                )
                            } else {
                                "not started".into()
                            };
                            ui.label(RichText::new(status).size(11.5).color(p.text_dim));
                            if let Some(b) = st.best {
                                ui.label(
                                    RichText::new(format!("best {b:.0}"))
                                        .font(Theme::mono(11.5))
                                        .color(super::score_color(theme, b)),
                                );
                            }
                            ui.label(
                                RichText::new(mode_label(&plan))
                                    .size(11.0)
                                    .color(p.text_faint),
                            );
                        });
                    });
                    if open {
                        self.lesson_detail(ui, theme, settings, l, &plan, st.passed, busy);
                    }
                })
                .response;
            if !open && resp.interact(Sense::click()).clicked() {
                self.course.lesson = Some(l.id.clone());
            }
            ui.add_space(space::XS);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lesson_detail(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        settings: &CoachSettings,
        l: &wheelsync_coach::content::Lesson,
        plan: &LessonPlan,
        passed: bool,
        busy: bool,
    ) {
        let p = theme.p;
        ui.add_space(space::XS);
        ui.label(
            RichText::new(&l.objective)
                .font(Theme::strong(12.5))
                .color(p.text),
        );
        ui.label(RichText::new(&l.intro).size(12.5).color(p.text_dim));
        if plan.is_scored() {
            let targets: Vec<String> = plan.focus.iter().map(|t| t.label()).collect();
            ui.label(
                RichText::new(format!("Scored on: {}", targets.join(", ")))
                    .size(12.0)
                    .color(p.text_dim),
            );
            ui.label(RichText::new(plan.pass_rule()).size(12.0).color(p.text));
            if plan.focus.contains(&Target::KeyClash) {
                ui.label(
                    RichText::new(
                        "Key checks use detected keys, which can mistake relative major and minor: \
                         the coach can only say \"likely\".",
                    )
                    .size(11.5)
                    .color(p.text_faint),
                );
            }
        }
        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            match plan.mode {
                LessonMode::Read => {
                    let label = if passed {
                        "Mark as not done"
                    } else {
                        "Mark as done"
                    };
                    if ui.add(Pad::new(theme, label).size(140.0, 28.0)).clicked() {
                        let lib = self.library.lock().unwrap();
                        let r = if passed {
                            lib.unmark_lesson_done(&l.id).map(|_| ())
                        } else {
                            lib.mark_lesson_done(&l.id).map(|_| ())
                        };
                        drop(lib);
                        if let Err(e) = r {
                            self.notice = Some((false, format!("Library error: {e}")));
                        }
                        self.course.stale();
                    }
                }
                _ => {
                    let label = match plan.mode {
                        LessonMode::Guided => "Start the walkthrough",
                        LessonMode::Free => "Record practice",
                        _ => "Set up the drill",
                    };
                    let ok = self.engine.is_some() && !busy;
                    if ui
                        .add(
                            Pad::new(theme, label)
                                .with_icon(Icon::Play)
                                .size(180.0, 28.0)
                                .enabled(ok),
                        )
                        .on_hover_text(if busy {
                            "Finish the current recording first"
                        } else {
                            "The session is graded against this lesson when it is analysed"
                        })
                        .clicked()
                    {
                        self.start_lesson(plan, settings);
                    }
                }
            }
            if passed {
                ui.label(
                    RichText::new("Passed")
                        .font(Theme::strong(12.0))
                        .color(p.success),
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_labels_name_the_practice() {
        let l = |id| mode_label(&curriculum::plan_of(id).unwrap());
        assert_eq!(l("beatmatching.first_mix"), "Guided walkthrough");
        assert_eq!(l("beatmatching.start_on_the_beat"), "Loop drill, 4 reps");
        assert_eq!(l("beatmatching.tempo_ladder"), "Tempo ladder, 6 reps");
        assert_eq!(l("eq_mixing.gain_staging"), "Free practice mix");
        assert_eq!(l("phrasing.count_the_bar"), "Reading lesson");
    }

    #[test]
    fn course_state_opens_on_the_next_lesson() {
        let lib = Arc::new(Mutex::new(Library::open_in_memory().unwrap()));
        let mut s = CourseState::default();
        s.ensure(&lib);
        assert_eq!(s.pack.as_deref(), Some("beatmatching"));
        assert_eq!(s.lesson.as_deref(), Some("beatmatching.first_mix"));
        lib.lock()
            .unwrap()
            .mark_lesson_done("phrasing.count_the_bar")
            .unwrap();
        s.stale();
        s.ensure(&lib);
        assert_eq!(s.data.done(), 1);
        s.open("phrasing.clean_exit");
        assert_eq!(
            (s.pack.as_deref(), s.lesson.as_deref()),
            (Some("phrasing"), Some("phrasing.clean_exit"))
        );
    }
}
