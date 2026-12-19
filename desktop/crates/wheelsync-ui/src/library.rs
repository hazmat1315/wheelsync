//! Library table model and the YouTube download rows: column sorting, cached cell text
//! (formatted once per refresh, never per frame) and download speed estimates.

use crate::widgets::{format_date, format_duration_ms, format_speed};
use std::cmp::Ordering;
use std::time::{Duration, Instant};
use wheelsync_library::{AnalysisStatus, CancelToken, Track};
use wheelsync_link::instant::InstantSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Title,
    Artist,
    Bpm,
    Key,
    Duration,
    Added,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub ascending: bool,
}

impl Default for Sort {
    /// Newest first: what you just downloaded is at the top.
    fn default() -> Self {
        Sort {
            key: SortKey::Added,
            ascending: false,
        }
    }
}

impl Sort {
    /// Clicking a column header: same column flips the direction, a new column starts
    /// ascending (newest-first for "Added").
    pub fn clicked(self, key: SortKey) -> Sort {
        if self.key == key {
            Sort {
                key,
                ascending: !self.ascending,
            }
        } else {
            Sort {
                key,
                ascending: key != SortKey::Added,
            }
        }
    }
}

/// One table row: the track plus its cell text.
#[derive(Debug, Clone)]
pub struct Row {
    pub track: Track,
    pub bpm: String,
    pub key: String,
    pub duration: String,
    pub added: String,
    /// BPM/key still being analysed.
    pub analysing: bool,
}

/// BPM or key cell: the value, or why there is none.
pub fn analysed_label(value: Option<String>, status: AnalysisStatus) -> String {
    value.unwrap_or_else(|| {
        match status {
            AnalysisStatus::Pending => "analysing…",
            AnalysisStatus::Done | AnalysisStatus::Failed => "–",
        }
        .into()
    })
}

impl Row {
    pub fn new(track: Track) -> Row {
        let status = track.analysis_status;
        Row {
            bpm: analysed_label(track.bpm.map(|b| format!("{b:.1}")), status),
            key: analysed_label(track.key.map(|k| k.camelot()), status),
            duration: format_duration_ms(track.duration_ms),
            added: format_date(track.added_at),
            analysing: status == AnalysisStatus::Pending
                && (track.bpm.is_none() || track.key.is_none()),
            track,
        }
    }
}

fn text_cmp(a: &str, b: &str) -> Ordering {
    // Case-insensitive without allocating.
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// `Some` values in the requested order, `None` (unknown) always last.
fn opt_cmp<T: PartialOrd>(a: Option<T>, b: Option<T>, ascending: bool) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if ascending { o } else { o.reverse() }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

pub fn sort_rows(rows: &mut [Row], sort: Sort) {
    rows.sort_by(|a, b| {
        let (x, y) = (&a.track, &b.track);
        let dir = |o: Ordering| if sort.ascending { o } else { o.reverse() };
        let primary = match sort.key {
            SortKey::Title => dir(text_cmp(&x.title, &y.title)),
            SortKey::Artist => dir(text_cmp(&x.artist, &y.artist)),
            SortKey::Bpm => opt_cmp(x.bpm, y.bpm, sort.ascending),
            SortKey::Key => opt_cmp(
                x.key.map(|k| k.to_wire()),
                y.key.map(|k| k.to_wire()),
                sort.ascending,
            ),
            SortKey::Duration => opt_cmp(
                (x.duration_ms > 0).then_some(x.duration_ms),
                (y.duration_ms > 0).then_some(y.duration_ms),
                sort.ascending,
            ),
            SortKey::Added => dir(x.added_at.cmp(&y.added_at)),
        };
        // Stable, predictable tie-break.
        primary
            .then_with(|| text_cmp(&x.title, &y.title))
            .then(x.id.cmp(&y.id))
    });
}

// ---------------------------------------------------------------- downloads

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadState {
    Starting,
    Downloading,
    Converting,
    Done(String),
    Failed(String),
    Cancelled,
}

impl DownloadState {
    pub fn finished(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(_) | Self::Cancelled)
    }
}

/// Download speed from successive byte counts, smoothed (EMA over ~1 s).
#[derive(Debug, Clone, Default)]
pub struct SpeedMeter {
    last: Option<(Instant, u64)>,
    bytes_per_s: Option<f64>,
}

impl SpeedMeter {
    pub fn update(&mut self, now: Instant, bytes: u64) {
        if let Some((t, b)) = self.last {
            let dt = now.saturating_duration_since(t).as_secs_f64();
            if dt < 0.05 {
                return; // too close together to measure
            }
            if bytes >= b {
                let rate = (bytes - b) as f64 / dt;
                let alpha = (dt / 1.0).min(1.0);
                self.bytes_per_s = Some(match self.bytes_per_s {
                    Some(prev) => prev + (rate - prev) * alpha,
                    None => rate,
                });
            }
        }
        self.last = Some((now, bytes));
    }

    #[cfg(test)]
    pub fn bytes_per_s(&self) -> Option<f64> {
        self.bytes_per_s
    }

    /// Text, or empty when unknown.
    pub fn text(&self) -> String {
        self.bytes_per_s.map(format_speed).unwrap_or_default()
    }
}

pub struct DownloadRow {
    pub id: u32,
    /// What was asked for, so a failed or cancelled row can be retried.
    pub url: String,
    pub label: String,
    pub percent: f32,
    pub state: DownloadState,
    pub speed: SpeedMeter,
    pub speed_text: String,
    pub cancel: CancelToken,
    pub finished_at: Option<Instant>,
    /// Instant play (streaming on a deck while this downloads).
    pub instant: Option<InstantSession>,
    /// Status text that replaces the plain download status (instant play's stages).
    pub note: Option<String>,
}

/// Finished rows stay visible this long, then drop off the list.
pub const FINISHED_ROW_TTL: Duration = Duration::from_secs(12);

impl DownloadRow {
    pub fn new(id: u32, url: String, label: String) -> Self {
        DownloadRow {
            id,
            url,
            label,
            percent: 0.0,
            state: DownloadState::Starting,
            speed: SpeedMeter::default(),
            speed_text: String::new(),
            cancel: CancelToken::new(),
            finished_at: None,
            instant: None,
            note: None,
        }
    }

    /// Failed or cancelled: offer a retry.
    pub fn retryable(&self) -> bool {
        matches!(
            self.state,
            DownloadState::Failed(_) | DownloadState::Cancelled
        )
    }

    pub fn status_text(&self) -> String {
        if let Some(n) = &self.note {
            return n.clone();
        }
        match &self.state {
            DownloadState::Starting => "starting…".into(),
            DownloadState::Downloading => format!("{:.0}%", self.percent),
            DownloadState::Converting => "extracting audio…".into(),
            DownloadState::Done(t) => format!("added · {t}"),
            DownloadState::Failed(e) => format!("failed · {e}"),
            DownloadState::Cancelled => "cancelled".into(),
        }
    }

    /// Whether the row should still be listed at `now`.
    pub fn visible(&self, now: Instant) -> bool {
        match self.finished_at {
            None => true,
            Some(t) => {
                // Failures stay until dismissed; successes fade out.
                matches!(self.state, DownloadState::Failed(_))
                    || now.saturating_duration_since(t) < FINISHED_ROW_TTL
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use wheelsync_core::{MusicalKey, TrackSource};

    fn track(
        id: i64,
        title: &str,
        bpm: Option<f32>,
        key: Option<&str>,
        dur: u32,
        added: i64,
    ) -> Track {
        Track {
            id,
            title: title.into(),
            artist: format!("artist {}", 10 - id),
            duration_ms: dur,
            bpm,
            key: key.and_then(MusicalKey::parse_camelot),
            path: PathBuf::new(),
            added_at: added,
            source: TrackSource::Local,
            source_id: None,
            analysis: None,
            analysis_status: AnalysisStatus::Done,
            download_status: wheelsync_library::DownloadStatus::Complete,
        }
    }

    fn ids(rows: &[Row]) -> Vec<i64> {
        rows.iter().map(|r| r.track.id).collect()
    }

    fn rows() -> Vec<Row> {
        vec![
            Row::new(track(1, "beta", Some(128.0), Some("8A"), 200_000, 30)),
            Row::new(track(2, "Alpha", None, None, 0, 10)),
            Row::new(track(3, "gamma", Some(95.5), Some("1B"), 180_000, 20)),
        ]
    }

    #[test]
    fn sorting_by_each_column() {
        let mut r = rows();
        sort_rows(&mut r, Sort::default());
        assert_eq!(ids(&r), [1, 3, 2], "newest first");
        let s = Sort::default().clicked(SortKey::Title);
        assert!(s.ascending);
        sort_rows(&mut r, s);
        assert_eq!(ids(&r), [2, 1, 3], "case-insensitive");
        sort_rows(&mut r, s.clicked(SortKey::Title));
        assert_eq!(ids(&r), [3, 1, 2]);
        sort_rows(
            &mut r,
            Sort {
                key: SortKey::Artist,
                ascending: true,
            },
        );
        assert_eq!(ids(&r), [3, 2, 1]);
        // Unknown BPM/key/duration sort last in both directions.
        for ascending in [true, false] {
            sort_rows(
                &mut r,
                Sort {
                    key: SortKey::Bpm,
                    ascending,
                },
            );
            assert_eq!(ids(&r), if ascending { [3, 1, 2] } else { [1, 3, 2] });
            sort_rows(
                &mut r,
                Sort {
                    key: SortKey::Key,
                    ascending,
                },
            );
            assert_eq!(ids(&r), if ascending { [3, 1, 2] } else { [1, 3, 2] });
            sort_rows(
                &mut r,
                Sort {
                    key: SortKey::Duration,
                    ascending,
                },
            );
            assert_eq!(ids(&r), if ascending { [3, 1, 2] } else { [1, 3, 2] });
        }
        assert!(
            !Sort::default()
                .clicked(SortKey::Bpm)
                .clicked(SortKey::Added)
                .ascending
        );
    }

    #[test]
    fn cell_text_is_formatted_once() {
        let r = Row::new(track(1, "x", Some(127.96), Some("8A"), 185_400, 0));
        assert_eq!(
            (r.bpm.as_str(), r.key.as_str(), r.duration.as_str()),
            ("128.0", "8A", "3:05")
        );
        assert_eq!(r.added, "1970-01-01");
        let mut t = track(2, "y", None, None, 0, 0);
        t.analysis_status = AnalysisStatus::Pending;
        let r = Row::new(t);
        assert_eq!(
            (r.bpm.as_str(), r.key.as_str()),
            ("analysing…", "analysing…")
        );
        assert!(r.analysing);
    }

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

    #[test]
    fn speed_estimate() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::default();
        m.update(t0, 0);
        assert_eq!(m.bytes_per_s(), None);
        m.update(t0 + Duration::from_millis(10), 50_000); // too soon: ignored
        assert_eq!(m.bytes_per_s(), None);
        m.update(t0 + Duration::from_secs(1), 1_000_000);
        assert!((m.bytes_per_s().unwrap() - 1_000_000.0).abs() < 1.0);
        m.update(t0 + Duration::from_millis(1500), 1_250_000); // 500 KB/s for 0.5 s
        let v = m.bytes_per_s().unwrap();
        assert!(v > 500_000.0 && v < 1_000_000.0, "{v}");
        assert_eq!(m.text(), format_speed(v));
    }

    #[test]
    fn finished_rows_expire_but_failures_stay() {
        let now = Instant::now();
        let mut r = DownloadRow::new(1, "u".into(), "x".into());
        assert!(r.visible(now + FINISHED_ROW_TTL * 2));
        r.state = DownloadState::Done("A – B".into());
        r.finished_at = Some(now);
        assert!(r.visible(now));
        assert!(!r.visible(now + FINISHED_ROW_TTL));
        r.state = DownloadState::Failed("nope".into());
        assert!(r.visible(now + FINISHED_ROW_TTL * 5));
        assert_eq!(r.status_text(), "failed · nope");
        assert!(r.state.finished() && !DownloadState::Converting.finished());
    }

    #[test]
    fn instant_play_note_and_retry() {
        let mut r = DownloadRow::new(1, "https://youtu.be/dQw4w9WgXcQ".into(), "x".into());
        assert!(!r.retryable());
        r.note = Some("deck A · streaming · download 40%".into());
        assert_eq!(r.status_text(), "deck A · streaming · download 40%");
        r.state = DownloadState::Cancelled;
        assert!(r.retryable());
        r.state = DownloadState::Failed("x".into());
        assert!(r.retryable());
        r.state = DownloadState::Done("t".into());
        assert!(!r.retryable());
        // Cancelling the token of a plain download is seen by the worker's clone.
        let c = r.cancel.clone();
        r.cancel.cancel();
        assert!(c.is_cancelled());
    }
}
