//! Desktop UI: two decks (platter, zoomed + overview waveforms with beat grid, transport,
//! hot cues, loops, FX), a mixer strip (EQ, filter, faders, crossfader, level meters), the
//! library table with YouTube search and downloads, Link connection status and pairing, and
//! a Settings screen, and the Auto-DJ panel (a tab of the library card) with its top-bar
//! status chip.
//!
//! The UI never touches audio directly; it sends `ControlEvent`s to the engine and
//! renders the engine snapshot, exactly like a remote controller does.
//!
//! Look and feel live in [`theme`]; drawn controls in `widgets`; the pure maths behind them
//! (waveform slices, beat grid, meter ballistics, sorting, settings) in modules with tests.

mod app;
mod autodj_view;
mod coach_view;
#[cfg(any(test, feature = "demo"))]
#[doc(hidden)]
pub mod demo;
pub mod icons;
mod library;
#[doc(hidden)]
pub mod offscreen;
mod settings_view;
pub mod share_card;
pub mod theme;
pub mod waveform;
mod widgets;

pub use app::{AudioInfo, DEFAULT_WINDOW, MIN_WINDOW, UiDeps, WheelsyncApp};
pub use settings_view::DeviceLister;

use std::panic::AssertUnwindSafe;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum UiError {
    #[error("no display available (set DISPLAY/WAYLAND_DISPLAY, or run with --headless)")]
    NoDisplay,
    #[error("UI failed to start: {0}")]
    Startup(String),
}

/// Pure check used by [`display_available`] (testable without touching the environment).
pub fn display_available_from(wayland_display: Option<&str>, x11_display: Option<&str>) -> bool {
    let set = |v: Option<&str>| v.is_some_and(|s| !s.trim().is_empty());
    set(wayland_display) || set(x11_display)
}

/// Whether a GUI can be shown. On macOS and Windows a display is assumed; on Linux/BSD
/// we require `WAYLAND_DISPLAY` or `DISPLAY`.
pub fn display_available() -> bool {
    if cfg!(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )) {
        display_available_from(
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("DISPLAY").ok().as_deref(),
        )
    } else {
        true
    }
}

/// Run the UI on the current (main) thread until the window is closed.
///
/// Never panics on a missing/broken display: returns [`UiError`] so the caller can fall
/// back to headless mode.
pub fn run(deps: UiDeps) -> Result<(), UiError> {
    if !display_available() {
        return Err(UiError::NoDisplay);
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Wheelsync")
            .with_inner_size(DEFAULT_WINDOW)
            .with_min_inner_size(MIN_WINDOW),
        ..Default::default()
    };
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        eframe::run_native(
            "Wheelsync",
            options,
            Box::new(move |cc| Ok(Box::new(WheelsyncApp::new(cc, deps)))),
        )
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(UiError::Startup(e.to_string())),
        Err(panic) => {
            let msg = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            Err(UiError::Startup(msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_detection() {
        assert!(!display_available_from(None, None));
        assert!(!display_available_from(Some(""), Some("  ")));
        assert!(display_available_from(Some("wayland-1"), None));
        assert!(display_available_from(None, Some(":0")));
    }
}

#[cfg(test)]
mod headless_tests {
    use crate::demo::{self, Scene};
    use crate::offscreen::Offscreen;
    use crate::theme::Palette;

    /// The whole UI lays out and paints without a display, in every main state, at the
    /// minimum and default window sizes — drawing code can't panic unnoticed in CI.
    #[test]
    fn renders_every_screen_offscreen() {
        let dir = tempfile::tempdir().unwrap();
        for scene in [Scene::Performing, Scene::FirstRun] {
            let d = demo::build(scene, dir.path().join("tools.conf"));
            for [w, h] in [crate::MIN_WINDOW, crate::DEFAULT_WINDOW] {
                let mut off = Offscreen::new(w, h, 1.0);
                let mut app = demo::app(&d, &off.ctx);
                for step in 0..7 {
                    match step {
                        3 => app.preview_settings(),
                        4 => app.preview_youtube("x", demo::youtube_results("x")),
                        5 => app.preview_autodj(demo::autodj_status()),
                        6 => {
                            let (rows, report) = demo::coach_sessions();
                            app.preview_coach(rows, report);
                        }
                        _ => {}
                    }
                    off.frame(vec![], |ui| app.show(ui));
                }
                let out = off.frame(vec![], |ui| app.show(ui));
                let img = off.rasterize(out, Palette::DARK.bg);
                assert_eq!((img.width, img.height), (w as usize, h as usize));
                // Something besides the background was drawn.
                let bg = Palette::DARK.bg;
                let differing = img
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| p[0] != bg.r() || p[1] != bg.g() || p[2] != bg.b())
                    .count();
                assert!(
                    differing > img.width * img.height / 10,
                    "{scene:?} {w}x{h}: mostly blank"
                );
            }
        }
    }

    /// The Auto-DJ tab lays out at both window sizes, mid-mix and off, and the top-bar
    /// chip shows while it is on.
    #[test]
    fn renders_the_autodj_panel_offscreen() {
        let dir = tempfile::tempdir().unwrap();
        let d = demo::build(Scene::Performing, dir.path().join("tools.conf"));
        for [w, h] in [crate::MIN_WINDOW, crate::DEFAULT_WINDOW] {
            for on in [true, false] {
                let mut off = Offscreen::new(w, h, 1.0);
                let mut app = demo::app(&d, &off.ctx);
                let mut status = demo::autodj_status();
                if !on {
                    status.phase = wheelsync_autodj::Phase::Off;
                    status.mix = None;
                    status.queue.clear();
                }
                app.preview_autodj(status);
                for _ in 0..4 {
                    off.frame(vec![], |ui| app.show(ui));
                }
                let out = off.frame(vec![], |ui| app.show(ui));
                let img = off.rasterize(out, Palette::DARK.bg);
                assert_eq!((img.width, img.height), (w as usize, h as usize));
            }
        }
    }

    /// The Coach tab (session list + report card with score bars, tips, a key warning
    /// and playback buttons) lays out at both window sizes, and with no sessions.
    #[test]
    fn renders_the_coach_panel_offscreen() {
        let dir = tempfile::tempdir().unwrap();
        let d = demo::build(Scene::Performing, dir.path().join("tools.conf"));
        for [w, h] in [crate::MIN_WINDOW, crate::DEFAULT_WINDOW] {
            for empty in [false, true] {
                let mut off = Offscreen::new(w, h, 1.0);
                let mut app = demo::app(&d, &off.ctx);
                let (mut rows, report) = demo::coach_sessions();
                if empty {
                    rows.clear();
                }
                app.preview_coach(rows, report);
                for _ in 0..4 {
                    off.frame(vec![], |ui| app.show(ui));
                }
                let out = off.frame(vec![], |ui| app.show(ui));
                let img = off.rasterize(out, Palette::DARK.bg);
                assert_eq!((img.width, img.height), (w as usize, h as usize));
            }
        }
    }

    /// Phase 2 screens lay out headless at both window sizes: the course, the progress
    /// view with the mastery radar, the drill picker, and a lesson session's report card
    /// (lesson banner, targeted axes, share button).
    #[test]
    fn renders_the_course_and_lesson_report_offscreen() {
        let dir = tempfile::tempdir().unwrap();
        let d = demo::build(Scene::Performing, dir.path().join("tools.conf"));
        for [w, h] in [crate::MIN_WINDOW, crate::DEFAULT_WINDOW] {
            for mode in ["course", "progress", "drills", "lesson-report"] {
                let mut off = Offscreen::new(w, h, 1.0);
                let mut app = demo::app(&d, &off.ctx);
                if mode == "lesson-report" {
                    let (mut rows, report) = demo::coach_sessions();
                    rows[0].lesson_id = Some("phrasing.clean_exit".into());
                    app.preview_coach(rows, report);
                } else {
                    app.preview_coach_mode(mode);
                }
                for _ in 0..4 {
                    off.frame(vec![], |ui| app.show(ui));
                }
                let out = off.frame(vec![], |ui| app.show(ui));
                let img = off.rasterize(out, Palette::DARK.bg);
                assert_eq!((img.width, img.height), (w as usize, h as usize), "{mode}");
            }
        }
    }
}
