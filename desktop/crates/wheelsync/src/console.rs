//! Console handling for Windows release builds.
//!
//! Windows fixes whether a program owns a console when it is linked. `main.rs` links release
//! builds for the "windows" (GUI) subsystem, so that opening the app doesn't also open a black
//! console window. The alternative, a second console-subsystem .exe for `--headless`, would mean
//! two downloads to keep apart. The price of the single .exe, all of it Windows only:
//!
//! * The program has to connect to the terminal it was started from, which [`attach`] does.
//! * Shells don't wait for GUI programs: the prompt comes back while `--headless` is still
//!   running. Ctrl-C still stops it. `start /wait Wheelsync.exe --headless` waits.
//! * Started by double-click there is nowhere to print, so the log goes to a file and fatal
//!   errors to a message box.
//!
//! Debug builds and other systems keep the normal behaviour, and everything here does nothing.

#[cfg(all(windows, not(debug_assertions)))]
mod imp {
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

    pub fn attach() -> bool {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if args.is_empty() {
            return false; // a plain start of the app
        }
        // SAFETY: plain Win32 calls without pointers; null handles are fine for GetFileType.
        unsafe {
            // Attaching replaces the standard handles, but `> log.txt` and pipes must survive.
            let redirected = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
                .map(|id| (id, GetStdHandle(id)))
                .into_iter()
                .filter(|(_, h)| matches!(GetFileType(*h), FILE_TYPE_DISK | FILE_TYPE_PIPE))
                .collect::<Vec<_>>();
            let mut attached = AttachConsole(ATTACH_PARENT_PROCESS) != 0;
            if !attached && redirected.is_empty() && args.iter().any(|a| a == "--headless") {
                // Started from a shortcut or a service: without a window nobody could stop it.
                attached = AllocConsole() != 0;
            }
            for (id, handle) in &redirected {
                SetStdHandle(*id, *handle);
            }
            attached || !redirected.is_empty()
        }
    }

    pub fn show_error(text: &str) {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (text, title) = (wide(text), wide("Wheelsync"));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

#[cfg(not(all(windows, not(debug_assertions))))]
mod imp {
    pub fn attach() -> bool {
        true
    }

    pub fn show_error(_text: &str) {}
}

/// Connect to the terminal, if there is one. Call before anything prints. Returns false if
/// output has nowhere to go.
pub fn attach() -> bool {
    imp::attach()
}

/// Show a fatal error to a user who has no terminal.
pub fn show_error(text: &str) {
    imp::show_error(text)
}
