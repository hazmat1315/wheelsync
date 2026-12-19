//! User settings, kept in the same `key = value` file as the program paths
//! ([`SETTINGS_FILE`], i.e. `tools.conf` in the data directory), so the Settings screen and a
//! hand-edited file stay interchangeable and `wheelsync doctor` keeps reading the same file.
//!
//! [`crate::tools::parse_config`] ignores keys it doesn't know, so the extra keys written here
//! are harmless to it. Saving rewrites only the keys this module manages: comments, blank lines
//! and unknown keys are kept in place.
//!
//! `#` starts a comment, so colours are written as bare hex (`deck_a_color = 1AC8F5`).

use crate::tools::Tool;
use std::path::{Path, PathBuf};

/// File name, in the data directory.
pub const SETTINGS_FILE: &str = "tools.conf";

const AUDIO_DEVICE: &str = "audio_device";
const AUDIO_BUFFER: &str = "audio_buffer_frames";
const DECK_A_COLOR: &str = "deck_a_color";
const DECK_B_COLOR: &str = "deck_b_color";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub yt_dlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    /// Output device name; `None` = system default.
    pub audio_device: Option<String>,
    /// Requested device buffer in frames; `None` = the engine default.
    pub audio_buffer_frames: Option<u32>,
    /// Accent colours of the decks (RGB); `None` = the theme default.
    pub deck_a_color: Option<[u8; 3]>,
    pub deck_b_color: Option<[u8; 3]>,
}

/// `1AC8F5` or `#1ac8f5` → RGB.
pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

pub fn format_hex_rgb(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// `key = value` of one line (comment stripped), keys lower-cased.
fn split_line(line: &str) -> Option<(String, &str)> {
    let line = line.split('#').next()?.trim();
    let (k, v) = line.split_once('=')?;
    Some((k.trim().to_ascii_lowercase(), v.trim().trim_matches('"')))
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = split_line(line) else {
                continue;
            };
            if v.is_empty() {
                continue;
            }
            match k.as_str() {
                AUDIO_DEVICE => s.audio_device = Some(v.to_owned()),
                AUDIO_BUFFER => s.audio_buffer_frames = v.parse().ok(),
                DECK_A_COLOR => s.deck_a_color = parse_hex_rgb(v),
                DECK_B_COLOR => s.deck_b_color = parse_hex_rgb(v),
                _ => {
                    if let Some(t) = Tool::ALL.into_iter().find(|t| t.name() == k) {
                        *s.tool_slot(t) = Some(PathBuf::from(v));
                    }
                }
            }
        }
        s
    }

    fn tool_slot(&mut self, tool: Tool) -> &mut Option<PathBuf> {
        match tool {
            Tool::YtDlp => &mut self.yt_dlp,
            Tool::Ffmpeg => &mut self.ffmpeg,
            Tool::Ffprobe => &mut self.ffprobe,
        }
    }

    pub fn tool_path(&self, tool: Tool) -> Option<&Path> {
        match tool {
            Tool::YtDlp => self.yt_dlp.as_deref(),
            Tool::Ffmpeg => self.ffmpeg.as_deref(),
            Tool::Ffprobe => self.ffprobe.as_deref(),
        }
    }

    /// Set (or with `None`/an empty path, clear) the explicit path of `tool`.
    pub fn set_tool_path(&mut self, tool: Tool, path: Option<PathBuf>) {
        *self.tool_slot(tool) = path.filter(|p| !p.as_os_str().is_empty());
    }

    /// Every managed key with its value (`None` = not set).
    fn entries(&self) -> Vec<(&'static str, Option<String>)> {
        let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string());
        vec![
            (Tool::YtDlp.name(), path(&self.yt_dlp)),
            (Tool::Ffmpeg.name(), path(&self.ffmpeg)),
            (Tool::Ffprobe.name(), path(&self.ffprobe)),
            (AUDIO_DEVICE, self.audio_device.clone()),
            (
                AUDIO_BUFFER,
                self.audio_buffer_frames.map(|f| f.to_string()),
            ),
            (DECK_A_COLOR, self.deck_a_color.map(format_hex_rgb)),
            (DECK_B_COLOR, self.deck_b_color.map(format_hex_rgb)),
        ]
    }

    /// The file's new content: `existing` with each managed key's line replaced (or removed
    /// when unset) and keys not yet present appended. Everything else is kept verbatim.
    pub fn update_text(&self, existing: &str) -> String {
        let entries = self.entries();
        let mut written = vec![false; entries.len()];
        let mut out = String::with_capacity(existing.len() + 128);
        for line in existing.lines() {
            let managed =
                split_line(line).and_then(|(k, _)| entries.iter().position(|(name, _)| *name == k));
            match managed {
                None => {
                    out.push_str(line);
                    out.push('\n');
                }
                Some(i) => {
                    // First occurrence takes the new value; duplicates are dropped.
                    if let (false, Some(v)) = (written[i], &entries[i].1) {
                        out.push_str(&format!("{} = {v}\n", entries[i].0));
                    }
                    written[i] = true;
                }
            }
        }
        for (i, (k, v)) in entries.iter().enumerate() {
            if let (false, Some(v)) = (written[i], v) {
                out.push_str(&format!("{k} = {v}\n"));
            }
        }
        out
    }

    /// Read `path`; a missing or unreadable file gives the defaults.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .map(|t| Settings::parse(&t))
            .unwrap_or_default()
    }

    /// Write to `path`, keeping its comments and unknown keys. Written to a temporary file
    /// first and renamed, so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let existing = std::fs::read_to_string(path).unwrap_or_default();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("conf.tmp");
        std::fs::write(&tmp, self.update_text(&existing))?;
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::parse_config;

    #[test]
    fn hex_colours() {
        assert_eq!(parse_hex_rgb("1AC8F5"), Some([0x1a, 0xc8, 0xf5]));
        assert_eq!(parse_hex_rgb("#ff7347"), Some([0xff, 0x73, 0x47]));
        assert_eq!(parse_hex_rgb("fff"), None);
        assert_eq!(parse_hex_rgb("zzzzzz"), None);
        assert_eq!(format_hex_rgb([1, 2, 255]), "0102FF");
    }

    #[test]
    fn parses_every_key_and_ignores_junk() {
        let s = Settings::parse(
            "# my tools\nyt-dlp = /opt/yt-dlp\nFFMPEG=\"/x/ffmpeg\"\naudio_device = USB Audio CODEC\n\
             audio_buffer_frames = 512\ndeck_a_color = 112233\ndeck_b_color = nope\nwhatever = 1\n",
        );
        assert_eq!(s.yt_dlp, Some(PathBuf::from("/opt/yt-dlp")));
        assert_eq!(s.ffmpeg, Some(PathBuf::from("/x/ffmpeg")));
        assert_eq!(s.ffprobe, None);
        assert_eq!(s.audio_device.as_deref(), Some("USB Audio CODEC"));
        assert_eq!(s.audio_buffer_frames, Some(512));
        assert_eq!(s.deck_a_color, Some([0x11, 0x22, 0x33]));
        assert_eq!(s.deck_b_color, None);
    }

    #[test]
    fn saving_keeps_comments_and_unknown_lines() {
        let before = "# Wheelsync tools\nyt-dlp = /old/yt-dlp\n\nmystery = 7   # keep me\nffmpeg = /a\nffmpeg = /b\n";
        let mut s = Settings::parse(before);
        s.set_tool_path(Tool::YtDlp, Some(PathBuf::from("/new/yt-dlp")));
        s.set_tool_path(Tool::Ffmpeg, None);
        s.audio_buffer_frames = Some(128);
        s.deck_b_color = Some([255, 0, 16]);
        let after = s.update_text(before);
        assert_eq!(
            after,
            "# Wheelsync tools\nyt-dlp = /new/yt-dlp\n\nmystery = 7   # keep me\n\
             audio_buffer_frames = 128\ndeck_b_color = FF0010\n"
        );
        // The program-path reader still understands the file, and it round-trips.
        assert_eq!(
            parse_config(&after),
            vec![(Tool::YtDlp, PathBuf::from("/new/yt-dlp"))]
        );
        assert_eq!(Settings::parse(&after), s);
    }

    #[test]
    fn save_and_load_through_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join(SETTINGS_FILE);
        assert_eq!(Settings::load(&path), Settings::default());
        let s = Settings {
            audio_device: Some("Speakers".into()),
            deck_a_color: Some([1, 2, 3]),
            ..Default::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert!(!path.with_extension("conf.tmp").exists());
    }
}
