//! Desktop UI: library browser + YouTube import, two deck panels with overview
//! waveforms, a mixer strip and Link connection status.
//!
//! The UI never touches audio directly; it sends [`ControlEvent`]s to the engine and
//! renders the engine snapshot, exactly like a remote controller does.

mod app;
mod widgets;

pub use app::{UiDeps, WheelsyncApp};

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
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([960.0, 600.0]),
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
