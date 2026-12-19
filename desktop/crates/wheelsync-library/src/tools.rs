//! Finding the external programs Wheelsync runs: `yt-dlp`, `ffmpeg` and `ffprobe`.
//!
//! An app opened from the macOS Finder (or the Dock, or `open`) does not get the PATH of the
//! user's shell. launchd hands it roughly `/usr/bin:/bin:/usr/sbin:/sbin`, so a bare
//! `Command::new("yt-dlp")` fails even though `yt-dlp` works in Terminal: Homebrew puts it in
//! `/opt/homebrew/bin`, pipx and pip in `~/.local/bin`, mise in `~/.local/share/mise/shims`.
//! The `LSEnvironment` PATH in the bundle's Info.plist is not a fix either: Launch Services
//! only reads it when it registers the app, and it only listed the Homebrew directories.
//!
//! So every lookup goes through [`resolve`], which tries, in order:
//!
//! 1. the user's setting (`--yt-dlp`/`--ffmpeg` flag, `WHEELSYNC_YT_DLP`/`WHEELSYNC_FFMPEG`/
//!    `WHEELSYNC_FFPROBE`, or a line in `<data dir>/tools.conf`),
//! 2. a `bin/` directory next to the executable (and `Contents/Resources/bin` in a macOS
//!    bundle), so a release can ship the programs inside the app with no code change,
//! 3. every directory on PATH,
//! 4. the places installers put them: Homebrew, `/usr/local/bin`, `/usr/bin`, `~/.local/bin`,
//!    mise shims, the pipx venv (and the WinGet links directory on Windows),
//! 5. on macOS only, and only when something is still missing: the PATH of the user's login
//!    shell, read once with a short timeout (see [`login_shell_path`]).
//!
//! The candidate list is a pure function of a [`SearchEnv`], so it is unit tested without a
//! real filesystem; [`resolve_in`] takes the "is this an executable file" check as a closure.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// README section explaining how to fix a missing program.
pub const TROUBLESHOOTING_URL: &str =
    "https://github.com/hazmat1315/wheelsync#troubleshooting-yt-dlp-or-ffmpeg-not-found";

/// What launchd gives an app opened from the Finder.
pub const FINDER_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// How long the login shell may take to print its PATH.
pub const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    YtDlp,
    Ffmpeg,
    Ffprobe,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::YtDlp, Tool::Ffmpeg, Tool::Ffprobe];

    pub fn name(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
        }
    }

    /// Environment variable holding an explicit path.
    pub fn env_var(self) -> &'static str {
        match self {
            Tool::YtDlp => "WHEELSYNC_YT_DLP",
            Tool::Ffmpeg => "WHEELSYNC_FFMPEG",
            Tool::Ffprobe => "WHEELSYNC_FFPROBE",
        }
    }

    fn file_name(self, os: Os) -> String {
        match os {
            Os::Windows => format!("{}.exe", self.name()),
            _ => self.name().to_owned(),
        }
    }
}

impl fmt::Display for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Windows,
    /// Linux and the BSDs.
    OtherUnix,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::OtherUnix
        }
    }
}

/// Where a candidate came from (shown by `wheelsync doctor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Setting,
    Bundled,
    Path,
    KnownLocation,
    LoginShell,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Source::Setting => "your setting",
            Source::Bundled => "bundled with the app",
            Source::Path => "PATH",
            Source::KnownLocation => "known install location",
            Source::LoginShell => "login shell PATH",
        })
    }
}

/// Everything the search depends on, captured once so tests can supply their own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchEnv {
    pub os: Option<Os>,
    /// Explicit paths from the user's setting.
    pub explicit: Vec<(Tool, PathBuf)>,
    /// Directory holding the running executable.
    pub exe_dir: Option<PathBuf>,
    /// PATH, already split.
    pub path_dirs: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Windows only).
    pub local_app_data: Option<PathBuf>,
    /// PATH of the login shell, when it was read.
    pub login_shell_dirs: Vec<PathBuf>,
}

impl SearchEnv {
    /// The real environment of this process. `config` is the content of `tools.conf`;
    /// `cli` holds paths given on the command line, which win over everything else.
    pub fn from_process(cli: &[(Tool, PathBuf)], config: Option<&str>) -> SearchEnv {
        let mut explicit: Vec<(Tool, PathBuf)> = cli.to_vec();
        for t in Tool::ALL {
            if let Some(v) = std::env::var_os(t.env_var()).filter(|v| !v.is_empty()) {
                explicit.push((t, PathBuf::from(v)));
            }
        }
        explicit.extend(config.map(parse_config).unwrap_or_default());
        SearchEnv {
            os: Some(Os::current()),
            explicit,
            exe_dir: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf)),
            path_dirs: split_path(std::env::var_os("PATH")),
            home: home_dir(),
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            login_shell_dirs: vec![],
        }
    }

    fn os(&self) -> Os {
        self.os.unwrap_or_else(Os::current)
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Split a PATH value, dropping empty and relative entries (those depend on the current
/// directory, which for an app is `/`).
pub fn split_path(path: Option<OsString>) -> Vec<PathBuf> {
    path.map(|p| {
        std::env::split_paths(&p)
            .filter(|d| d.is_absolute())
            .collect()
    })
    .unwrap_or_default()
}

/// `tools.conf`: one `name = path` per line, `#` starts a comment. Unknown names are ignored.
pub fn parse_config(text: &str) -> Vec<(Tool, PathBuf)> {
    text.lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            let (k, v) = line.split_once('=')?;
            let tool = Tool::ALL
                .into_iter()
                .find(|t| t.name().eq_ignore_ascii_case(k.trim()))?;
            let v = v.trim().trim_matches('"');
            (!v.is_empty()).then(|| (tool, PathBuf::from(v)))
        })
        .collect()
}

/// Every place `tool` is looked for, in order, without duplicates.
pub fn candidates(tool: Tool, env: &SearchEnv) -> Vec<(PathBuf, Source)> {
    let os = env.os();
    let file = tool.file_name(os);
    let mut out: Vec<(PathBuf, Source)> = vec![];
    let mut push = |p: PathBuf, s: Source| {
        if !out.iter().any(|(q, _)| *q == p) {
            out.push((p, s));
        }
    };

    for (t, p) in &env.explicit {
        if *t == tool {
            push(p.clone(), Source::Setting);
        }
    }

    if let Some(exe) = &env.exe_dir {
        push(exe.join("bin").join(&file), Source::Bundled);
        // Wheelsync.app/Contents/MacOS/wheelsync → Wheelsync.app/Contents/Resources/bin
        if os == Os::MacOs
            && exe.ends_with("Contents/MacOS")
            && let Some(contents) = exe.parent()
        {
            push(
                contents.join("Resources").join("bin").join(&file),
                Source::Bundled,
            );
        }
    }

    for d in &env.path_dirs {
        push(d.join(&file), Source::Path);
    }

    match os {
        Os::Windows => {
            if let Some(l) = &env.local_app_data {
                push(
                    l.join("Microsoft").join("WinGet").join("Links").join(&file),
                    Source::KnownLocation,
                );
            }
        }
        Os::MacOs | Os::OtherUnix => {
            for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
                push(Path::new(d).join(&file), Source::KnownLocation);
            }
            if let Some(h) = &env.home {
                push(h.join(".local/bin").join(&file), Source::KnownLocation);
                push(
                    h.join(".local/share/mise/shims").join(&file),
                    Source::KnownLocation,
                );
                if tool == Tool::YtDlp {
                    push(
                        h.join(".local/pipx/venvs/yt-dlp/bin").join(&file),
                        Source::KnownLocation,
                    );
                }
            }
        }
    }

    for d in &env.login_shell_dirs {
        push(d.join(&file), Source::LoginShell);
    }
    out
}

/// Outcome of looking for one program.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolution {
    pub tool: Tool,
    /// The first candidate that is an executable file, and where it came from.
    pub found: Option<(PathBuf, Source)>,
    /// Every path checked, in order (all candidates when nothing was found).
    pub searched: Vec<PathBuf>,
}

impl Resolution {
    pub fn path(&self) -> Option<&Path> {
        self.found.as_ref().map(|(p, _)| p.as_path())
    }

    pub fn not_found(&self) -> Option<NotFound> {
        self.found.is_none().then(|| NotFound {
            tool: self.tool,
            searched: self.searched.clone(),
        })
    }
}

/// A program that could not be found, with where it was looked for.
#[derive(Debug, Clone, PartialEq)]
pub struct NotFound {
    pub tool: Tool,
    pub searched: Vec<PathBuf>,
}

impl fmt::Display for NotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} not found. Install it, or set its path in tools.conf. Searched: {}. Help: {}",
            self.tool,
            join_paths(&self.searched),
            TROUBLESHOOTING_URL
        )
    }
}

impl std::error::Error for NotFound {}

/// `a, b, c` for messages.
pub fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Look for `tool`, with `is_executable` deciding whether a candidate is usable.
pub fn resolve_in(
    tool: Tool,
    env: &SearchEnv,
    is_executable: &dyn Fn(&Path) -> bool,
) -> Resolution {
    let mut searched = vec![];
    for (p, source) in candidates(tool, env) {
        searched.push(p.clone());
        if is_executable(&p) {
            return Resolution {
                tool,
                found: Some((p, source)),
                searched,
            };
        }
    }
    Resolution {
        tool,
        found: None,
        searched,
    }
}

/// Whether `p` is a file this process could run.
pub fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}

/// Resolve every tool in `tools`. When something is missing and `allow_login_shell` is set,
/// the login shell's PATH is read (once per process) and the missing tools are looked for
/// again with it added.
pub fn resolve_all_in(
    tools: &[Tool],
    env: &SearchEnv,
    is_executable: &dyn Fn(&Path) -> bool,
    login_shell: Option<&dyn Fn() -> Vec<PathBuf>>,
) -> Vec<Resolution> {
    let mut out: Vec<Resolution> = tools
        .iter()
        .map(|&t| resolve_in(t, env, is_executable))
        .collect();
    if let Some(read_login) = login_shell
        && out.iter().any(|r| r.found.is_none())
    {
        let dirs = read_login();
        if !dirs.is_empty() {
            let env = SearchEnv {
                login_shell_dirs: dirs,
                ..env.clone()
            };
            for r in out.iter_mut().filter(|r| r.found.is_none()) {
                *r = resolve_in(r.tool, &env, is_executable);
            }
        }
    }
    out
}

/// [`resolve_all_in`] against the real filesystem; the login-shell fallback runs on macOS.
pub fn resolve_all(tools: &[Tool], env: &SearchEnv) -> Vec<Resolution> {
    let login: &dyn Fn() -> Vec<PathBuf> = &|| cached_login_shell_path().to_vec();
    resolve_all_in(
        tools,
        env,
        &is_executable,
        (env.os() == Os::MacOs).then_some(login),
    )
}

fn cached_login_shell_path() -> &'static [PathBuf] {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let dirs = login_shell_path(LOGIN_SHELL_TIMEOUT);
        tracing::info!(
            "login shell PATH: {}",
            if dirs.is_empty() {
                "(unavailable)".into()
            } else {
                join_paths(&dirs)
            }
        );
        dirs
    })
}

const PATH_MARKER: &str = "__WHEELSYNC_PATH__=";

/// The PATH the user's shell builds at login, for programs that are only reachable through
/// the shell's own setup (`eval "$(brew shellenv)"`, `mise activate`, a custom PATH line in
/// `.zshrc`). Runs `$SHELL -l -i -c` once (zsh by default, as on every current Mac), with
/// stdin closed and a timeout so a shell config that waits for input cannot hang startup.
/// Returns no directories on any failure.
#[cfg(unix)]
pub fn login_shell_path(timeout: Duration) -> Vec<PathBuf> {
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|s| s.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    let mut cmd = std::process::Command::new(shell);
    cmd.args(["-l", "-i", "-c"])
        .arg(format!("printf '\\n{PATH_MARKER}%s\\n' \"$PATH\""));
    run_with_timeout(cmd, timeout)
        .map(|out| parse_login_shell_output(&out))
        .unwrap_or_default()
}

#[cfg(not(unix))]
pub fn login_shell_path(_timeout: Duration) -> Vec<PathBuf> {
    vec![]
}

/// Pick the PATH out of the shell's output, ignoring whatever its startup files printed.
pub fn parse_login_shell_output(out: &str) -> Vec<PathBuf> {
    out.lines()
        .rev()
        .find_map(|l| l.trim_end_matches('\r').strip_prefix(PATH_MARKER))
        .map(|p| {
            p.split(':')
                .map(PathBuf::from)
                .filter(|d| d.is_absolute())
                .collect()
        })
        .unwrap_or_default()
}

/// Run `cmd` and return its stdout, or `None` if it could not start, failed, or was still
/// running after `timeout` (then it is killed).
pub fn run_with_timeout(mut cmd: std::process::Command, timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    }?;
    // A background process the shell started may keep stdout open: don't wait for it long.
    let out = rx.recv_timeout(Duration::from_millis(500)).ok()?;
    status.success().then_some(out)
}

/// Log each resolution: the path found, or every place searched.
pub fn log_resolutions(resolutions: &[Resolution]) {
    for r in resolutions {
        match &r.found {
            Some((p, s)) => tracing::info!("{}: {} ({s})", r.tool, p.display()),
            None => tracing::warn!(
                "{}: NOT FOUND (searched: {})",
                r.tool,
                join_paths(&r.searched)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac_env() -> SearchEnv {
        SearchEnv {
            os: Some(Os::MacOs),
            explicit: vec![],
            exe_dir: Some("/Applications/Wheelsync.app/Contents/MacOS".into()),
            path_dirs: split_fake(FINDER_PATH),
            home: Some("/Users/dj".into()),
            local_app_data: None,
            login_shell_dirs: vec![],
        }
    }

    fn split_fake(p: &str) -> Vec<PathBuf> {
        p.split(':').map(PathBuf::from).collect()
    }

    fn paths(c: &[(PathBuf, Source)]) -> Vec<String> {
        c.iter().map(|(p, _)| p.display().to_string()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn mac_candidates_in_order() {
        let mut env = mac_env();
        env.explicit = vec![
            (Tool::Ffmpeg, "/custom/ffmpeg".into()),
            (Tool::YtDlp, "/custom/yt-dlp".into()),
        ];
        let c = candidates(Tool::YtDlp, &env);
        assert_eq!(
            paths(&c),
            [
                "/custom/yt-dlp",
                "/Applications/Wheelsync.app/Contents/MacOS/bin/yt-dlp",
                "/Applications/Wheelsync.app/Contents/Resources/bin/yt-dlp",
                "/usr/bin/yt-dlp",
                "/bin/yt-dlp",
                "/usr/sbin/yt-dlp",
                "/sbin/yt-dlp",
                "/opt/homebrew/bin/yt-dlp",
                "/usr/local/bin/yt-dlp",
                // /usr/bin/yt-dlp is not repeated
                "/Users/dj/.local/bin/yt-dlp",
                "/Users/dj/.local/share/mise/shims/yt-dlp",
                "/Users/dj/.local/pipx/venvs/yt-dlp/bin/yt-dlp",
            ]
        );
        assert_eq!(c[0].1, Source::Setting);
        assert_eq!(c[1].1, Source::Bundled);
        assert_eq!(c[3].1, Source::Path);
        assert_eq!(c[7].1, Source::KnownLocation);
    }

    #[test]
    fn pipx_venv_only_for_yt_dlp() {
        let c = paths(&candidates(Tool::Ffmpeg, &mac_env()));
        assert!(c.iter().all(|p| !p.contains("pipx")), "{c:?}");
        assert!(c.contains(&"/opt/homebrew/bin/ffmpeg".to_owned()));
    }

    #[test]
    fn linux_has_no_resources_dir_and_login_dirs_come_last() {
        let env = SearchEnv {
            os: Some(Os::OtherUnix),
            exe_dir: Some("/home/dj/.local/bin".into()),
            path_dirs: vec!["/usr/bin".into()],
            home: Some("/home/dj".into()),
            login_shell_dirs: vec!["/nix/profile/bin".into()],
            ..Default::default()
        };
        let c = paths(&candidates(Tool::Ffprobe, &env));
        assert_eq!(c.first().unwrap(), "/home/dj/.local/bin/bin/ffprobe");
        assert!(c.iter().all(|p| !p.contains("Resources")));
        assert_eq!(c.last().unwrap(), "/nix/profile/bin/ffprobe");
    }

    #[test]
    fn windows_uses_exe_names_and_winget_links() {
        let env = SearchEnv {
            os: Some(Os::Windows),
            path_dirs: vec!["/w".into()],
            home: Some("/home".into()),
            local_app_data: Some("/lad".into()),
            ..Default::default()
        };
        let c = candidates(Tool::YtDlp, &env);
        assert!(c.iter().all(|(p, _)| p.extension().unwrap() == "exe"));
        assert!(c.iter().all(|(p, _)| !p.starts_with("/opt/homebrew")));
        assert_eq!(
            c.last().unwrap().0,
            Path::new("/lad/Microsoft/WinGet/Links/yt-dlp.exe")
        );
    }

    #[test]
    fn first_executable_candidate_wins() {
        let fs = [
            "/Users/dj/.local/bin/yt-dlp",
            "/Users/dj/.local/share/mise/shims/yt-dlp",
        ];
        let exists = |p: &Path| fs.iter().any(|f| Path::new(f) == p);
        let r = resolve_in(Tool::YtDlp, &mac_env(), &exists);
        assert_eq!(r.path(), Some(Path::new("/Users/dj/.local/bin/yt-dlp")));
        assert_eq!(r.found.as_ref().unwrap().1, Source::KnownLocation);
        assert_eq!(r.searched.last().unwrap(), Path::new(fs[0]));
        assert!(r.not_found().is_none());
    }

    #[test]
    fn bundled_bin_beats_path() {
        let exists = |p: &Path| {
            p == Path::new("/Applications/Wheelsync.app/Contents/Resources/bin/ffmpeg")
                || p == Path::new("/usr/bin/ffmpeg")
        };
        let r = resolve_in(Tool::Ffmpeg, &mac_env(), &exists);
        assert_eq!(r.found.unwrap().1, Source::Bundled);
    }

    #[cfg(unix)]
    #[test]
    fn not_found_lists_every_path_and_the_help_link() {
        let r = resolve_in(Tool::Ffmpeg, &mac_env(), &|_| false);
        let nf = r.not_found().unwrap();
        assert_eq!(
            nf.searched,
            candidates(Tool::Ffmpeg, &mac_env())
                .into_iter()
                .map(|c| c.0)
                .collect::<Vec<_>>()
        );
        let msg = nf.to_string();
        assert!(msg.starts_with("ffmpeg not found."), "{msg}");
        assert!(
            msg.contains("/opt/homebrew/bin/ffmpeg, /usr/local/bin/ffmpeg"),
            "{msg}"
        );
        assert!(msg.contains(TROUBLESHOOTING_URL), "{msg}");
    }

    #[test]
    fn login_shell_is_read_once_and_only_when_needed() {
        let calls = std::cell::Cell::new(0);
        let login = || {
            calls.set(calls.get() + 1);
            vec![PathBuf::from("/Users/dj/.nix-profile/bin")]
        };
        // Everything found statically: the shell is never started.
        let all = |_: &Path| true;
        let r = resolve_all_in(&Tool::ALL, &mac_env(), &all, Some(&login));
        assert_eq!(calls.get(), 0);
        assert!(r.iter().all(|r| r.found.is_some()));

        // Two missing: one shell run, and both are found through it.
        let fs = |p: &Path| {
            p.starts_with("/Users/dj/.nix-profile/bin") || p == Path::new("/usr/bin/ffprobe")
        };
        let r = resolve_all_in(&Tool::ALL, &mac_env(), &fs, Some(&login));
        assert_eq!(calls.get(), 1);
        assert_eq!(r[0].found.as_ref().unwrap().1, Source::LoginShell);
        assert_eq!(
            r[1].path(),
            Some(Path::new("/Users/dj/.nix-profile/bin/ffmpeg"))
        );
        assert_eq!(r[2].found.as_ref().unwrap().1, Source::Path);

        // Without the fallback the same lookup fails, listing what it searched.
        let r = resolve_all_in(&Tool::ALL, &mac_env(), &fs, None);
        assert!(r[0].found.is_none());
        assert!(!r[0].searched.is_empty());
    }

    #[test]
    fn config_file_parsing() {
        let conf = "# paths\nyt-dlp = /opt/yt/yt-dlp\nFFMPEG=\"/x y/ffmpeg\" # quoted\nbogus = /z\nffprobe =\n";
        assert_eq!(
            parse_config(conf),
            [
                (Tool::YtDlp, PathBuf::from("/opt/yt/yt-dlp")),
                (Tool::Ffmpeg, PathBuf::from("/x y/ffmpeg")),
            ]
        );
    }

    #[test]
    fn login_shell_output_parsing() {
        let out = "Last login: today\nwelcome!\n\n__WHEELSYNC_PATH__=/opt/homebrew/bin:relative:/usr/bin\n";
        assert_eq!(
            parse_login_shell_output(out),
            [
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/bin")
            ]
        );
        assert!(parse_login_shell_output("no marker here").is_empty());
    }

    #[test]
    fn relative_path_entries_are_dropped() {
        let p = std::env::join_paths(["/a", "", "rel", "/b"]).unwrap();
        assert_eq!(
            split_path(Some(p)),
            [PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_a_hanging_command() {
        let mut c = std::process::Command::new("/bin/sh");
        c.args(["-c", "sleep 10"]);
        let t = std::time::Instant::now();
        assert_eq!(run_with_timeout(c, Duration::from_millis(200)), None);
        assert!(t.elapsed() < Duration::from_secs(3));

        let mut c = std::process::Command::new("/bin/sh");
        c.args(["-c", "echo hi"]);
        assert_eq!(
            run_with_timeout(c, Duration::from_secs(5)).as_deref(),
            Some("hi\n")
        );
    }
}
