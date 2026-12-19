//! `wheelsync doctor`: what the app can find, printed for someone at a Terminal.
//!
//! Run from Terminal, the PATH is the shell's, which is not what the app gets when it is
//! opened from the Finder. So on macOS the report also shows the lookup with the Finder's
//! PATH, which is the one that matters for the downloaded app.

use std::fmt::Write;
use std::path::Path;
use wheelsync_library::tools::{
    self, FINDER_PATH, Os, Resolution, SearchEnv, TROUBLESHOOTING_URL, Tool,
};

/// One lookup, under a heading.
pub struct Section {
    pub title: String,
    pub resolutions: Vec<Resolution>,
}

pub struct Report<'a> {
    pub version: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
    pub config_file: &'a Path,
    pub config_present: bool,
    pub log_file: &'a Path,
    pub sections: Vec<Section>,
}

impl Report<'_> {
    pub fn render(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "wheelsync {}", self.version);
        let _ = writeln!(s, "OS: {} ({})", self.os, self.arch);
        let _ = writeln!(
            s,
            "Settings: {}{}",
            self.config_file.display(),
            if self.config_present {
                ""
            } else {
                " (not present)"
            }
        );
        let _ = writeln!(s, "App log: {}", self.log_file.display());
        for sec in &self.sections {
            let _ = writeln!(s, "\n{}:", sec.title);
            for r in &sec.resolutions {
                let label = format!("{}:", r.tool);
                match &r.found {
                    Some((p, src)) => {
                        let _ = writeln!(s, "  {label:<9}{} ({src})", p.display());
                    }
                    None => {
                        let _ = writeln!(
                            s,
                            "  {label:<9}NOT FOUND (searched: {})",
                            tools::join_paths(&r.searched)
                        );
                    }
                }
            }
        }
        let missing = self
            .sections
            .iter()
            .flat_map(|sec| &sec.resolutions)
            .any(|r| r.found.is_none() && r.tool != Tool::Ffprobe);
        if missing {
            let _ = writeln!(s, "\nSomething is missing. See {TROUBLESHOOTING_URL}");
        }
        s
    }
}

/// The lookups to report: as started, and (on macOS) as the Finder would start the app.
pub fn sections(env: &SearchEnv) -> Vec<Section> {
    let mut out = vec![Section {
        title: "As started now (this PATH)".into(),
        resolutions: tools::resolve_all(&Tool::ALL, env),
    }];
    if Os::current() == Os::MacOs {
        let finder = SearchEnv {
            path_dirs: tools::split_path(Some(FINDER_PATH.into())),
            ..env.clone()
        };
        out.push(Section {
            title: format!("As opened from the Finder (PATH={FINDER_PATH})"),
            resolutions: tools::resolve_all(&Tool::ALL, &finder),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use wheelsync_library::tools::Source;

    #[test]
    fn report_lists_paths_and_what_was_searched() {
        let r = Report {
            version: "1.2.3",
            os: "macos",
            arch: "aarch64",
            config_file: Path::new("/data/tools.conf"),
            config_present: false,
            log_file: Path::new("/data/wheelsync.log"),
            sections: vec![Section {
                title: "As opened from the Finder".into(),
                resolutions: vec![
                    Resolution {
                        tool: Tool::YtDlp,
                        found: Some(("/opt/homebrew/bin/yt-dlp".into(), Source::KnownLocation)),
                        searched: vec![],
                    },
                    Resolution {
                        tool: Tool::Ffmpeg,
                        found: None,
                        searched: vec![PathBuf::from("/usr/bin/ffmpeg"), "/bin/ffmpeg".into()],
                    },
                ],
            }],
        };
        let text = r.render();
        assert_eq!(
            text,
            "wheelsync 1.2.3\n\
             OS: macos (aarch64)\n\
             Settings: /data/tools.conf (not present)\n\
             App log: /data/wheelsync.log\n\
             \n\
             As opened from the Finder:\n  \
             yt-dlp:  /opt/homebrew/bin/yt-dlp (known install location)\n  \
             ffmpeg:  NOT FOUND (searched: /usr/bin/ffmpeg, /bin/ffmpeg)\n\
             \n\
             Something is missing. See https://github.com/hazmat1315/wheelsync#troubleshooting-yt-dlp-or-ffmpeg-not-found\n"
        );
    }

    #[test]
    fn missing_ffprobe_alone_is_not_a_problem() {
        let r = Report {
            version: "1",
            os: "linux",
            arch: "x86_64",
            config_file: Path::new("/c"),
            config_present: true,
            log_file: Path::new("/l"),
            sections: vec![Section {
                title: "t".into(),
                resolutions: vec![Resolution {
                    tool: Tool::Ffprobe,
                    found: None,
                    searched: vec!["/usr/bin/ffprobe".into()],
                }],
            }],
        };
        let text = r.render();
        assert!(text.contains("Settings: /c\n"), "{text}");
        assert!(
            text.contains("ffprobe: NOT FOUND (searched: /usr/bin/ffprobe)"),
            "{text}"
        );
        assert!(!text.contains("Something is missing"), "{text}");
    }
}
