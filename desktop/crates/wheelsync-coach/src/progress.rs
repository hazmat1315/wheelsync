//! The progress dashboard's numbers, computed from what the library stores: per-axis
//! trend lines (one point per analysed session), best and recent scores, the weakest
//! axis lately, practice streaks (consecutive days with a kept session) and per-track-
//! pair history. Pure functions over library rows, so all of it is unit-tested.
//!
//! Days are UTC days shifted by `utc_offset_s` (the app's dates are UTC today).

use crate::report::Axis;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use wheelsync_library::{ScoredTransition, SessionRow, SessionStatus};

/// How many of the latest sessions "recent" averages over.
pub const RECENT_SESSIONS: usize = 5;

/// One analysed session on the trend chart.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionPoint {
    pub session_id: i64,
    pub started_at: i64,
    pub kind: String,
    /// Mean of the session's transition overall scores.
    pub overall: Option<f32>,
    /// Mean per axis over the session's transitions ([`Axis::ALL`] order).
    pub axes: [Option<f32>; 5],
    pub transitions: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Streak {
    /// Consecutive days up to today (or yesterday, if today has no session yet).
    pub current: u32,
    pub longest: u32,
    pub days_practised: u32,
}

/// One direction-free track pair and how it has gone.
#[derive(Debug, Clone, PartialEq)]
pub struct PairStats {
    /// Lower id first.
    pub a: i64,
    pub b: i64,
    pub label_a: String,
    pub label_b: String,
    pub transitions: u32,
    pub sessions: u32,
    pub best: Option<f32>,
    pub last: Option<f32>,
    pub mean: Option<f32>,
    pub last_at: i64,
}

/// One transition of a pair, for its deep dive.
#[derive(Debug, Clone, PartialEq)]
pub struct PairPoint {
    pub session_id: i64,
    pub started_at: i64,
    pub kind: String,
    /// The pair was mixed lower-id → higher-id.
    pub forward: bool,
    pub overall: Option<f32>,
    pub axes: [Option<f32>; 5],
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Progress {
    /// Oldest first.
    pub points: Vec<SessionPoint>,
    /// Best session overall and its id.
    pub best: Option<(i64, f32)>,
    /// Best per-axis session mean and its session id.
    pub best_axes: [Option<(i64, f32)>; 5],
    /// Mean of the last [`RECENT_SESSIONS`] sessions.
    pub recent: Option<f32>,
    pub recent_axes: [Option<f32>; 5],
    /// The lowest recent axis ("your weakest is phrase alignment").
    pub weakest: Option<Axis>,
    pub streak: Streak,
    /// Most practised first.
    pub pairs: Vec<PairStats>,
}

fn mean(v: impl IntoIterator<Item = f32>) -> Option<f32> {
    let (mut s, mut n) = (0.0f32, 0u32);
    for x in v {
        s += x;
        n += 1;
    }
    (n > 0).then(|| s / n as f32)
}

fn axes_of(t: &ScoredTransition) -> [Option<f32>; 5] {
    let mut a = [None; 5];
    for (k, s) in &t.axes {
        if let Some(ax) = Axis::from_key(k) {
            a[ax.index()] = *s;
        }
    }
    a
}

/// Per-session points, oldest first.
pub fn session_points(trans: &[ScoredTransition]) -> Vec<SessionPoint> {
    let mut by: BTreeMap<(i64, i64), Vec<&ScoredTransition>> = BTreeMap::new();
    for t in trans {
        by.entry((t.started_at, t.session_id)).or_default().push(t);
    }
    by.into_iter()
        .map(|((started_at, session_id), ts)| {
            let mut axes = [None; 5];
            for a in Axis::ALL {
                axes[a.index()] = mean(ts.iter().filter_map(|t| axes_of(t)[a.index()]));
            }
            SessionPoint {
                session_id,
                started_at,
                kind: ts[0].kind.clone(),
                overall: mean(ts.iter().filter_map(|t| t.overall_score)),
                axes,
                transitions: ts.len() as u32,
            }
        })
        .collect()
}

/// Day number of a unix time.
pub fn day_of(unix_s: i64, utc_offset_s: i64) -> i64 {
    (unix_s + utc_offset_s).div_euclid(86_400)
}

/// Streaks over the days that have at least one kept session (recorded or analysed).
pub fn streak(sessions: &[SessionRow], now_s: i64, utc_offset_s: i64) -> Streak {
    let days: BTreeSet<i64> = sessions
        .iter()
        .filter(|s| matches!(s.status, SessionStatus::Recorded | SessionStatus::Analysed))
        .map(|s| day_of(s.started_at, utc_offset_s))
        .collect();
    let mut longest = 0u32;
    let mut run = 0u32;
    let mut prev: Option<i64> = None;
    for &d in &days {
        run = if prev == Some(d - 1) { run + 1 } else { 1 };
        longest = longest.max(run);
        prev = Some(d);
    }
    let today = day_of(now_s, utc_offset_s);
    let mut current = 0u32;
    let mut d = if days.contains(&today) {
        today
    } else {
        today - 1
    };
    while days.contains(&d) {
        current += 1;
        d -= 1;
    }
    Streak {
        current,
        longest,
        days_practised: days.len() as u32,
    }
}

fn labels(t: &ScoredTransition) -> (String, String) {
    let d: Value = serde_json::from_str(&t.details_json).unwrap_or(Value::Null);
    let s = |k: &str| d[k].as_str().unwrap_or("").to_owned();
    (s("from_label"), s("to_label"))
}

/// Every pair of known tracks mixed, most transitions first.
pub fn pairs(trans: &[ScoredTransition]) -> Vec<PairStats> {
    let mut by: BTreeMap<(i64, i64), Vec<&ScoredTransition>> = BTreeMap::new();
    for t in trans {
        if let (Some(f), Some(to)) = (t.from_track_id, t.to_track_id)
            && f != to
        {
            by.entry((f.min(to), f.max(to))).or_default().push(t);
        }
    }
    let mut out: Vec<PairStats> = by
        .into_iter()
        .map(|((a, b), ts)| {
            let (mut la, mut lb) = (String::new(), String::new());
            for t in &ts {
                let (fl, tl) = labels(t);
                let (x, y) = if t.from_track_id == Some(a) {
                    (fl, tl)
                } else {
                    (tl, fl)
                };
                if !x.is_empty() {
                    la = x;
                }
                if !y.is_empty() {
                    lb = y;
                }
            }
            let scores: Vec<f32> = ts.iter().filter_map(|t| t.overall_score).collect();
            let sessions: BTreeSet<i64> = ts.iter().map(|t| t.session_id).collect();
            PairStats {
                a,
                b,
                label_a: la,
                label_b: lb,
                transitions: ts.len() as u32,
                sessions: sessions.len() as u32,
                best: scores.iter().copied().reduce(f32::max),
                last: ts.iter().rev().find_map(|t| t.overall_score),
                mean: mean(scores.iter().copied()),
                last_at: ts.iter().map(|t| t.started_at).max().unwrap_or(0),
            }
        })
        .collect();
    out.sort_by(|x, y| {
        y.transitions
            .cmp(&x.transitions)
            .then(y.last_at.cmp(&x.last_at))
            .then((x.a, x.b).cmp(&(y.a, y.b)))
    });
    out
}

/// One pair's history (either direction), oldest first.
pub fn pair_history(trans: &[ScoredTransition], a: i64, b: i64) -> Vec<PairPoint> {
    let (lo, hi) = (a.min(b), a.max(b));
    let mut v: Vec<PairPoint> = trans
        .iter()
        .filter(|t| {
            matches!((t.from_track_id, t.to_track_id), (Some(f), Some(to))
                if (f, to) == (lo, hi) || (f, to) == (hi, lo))
        })
        .map(|t| PairPoint {
            session_id: t.session_id,
            started_at: t.started_at,
            kind: t.kind.clone(),
            forward: t.from_track_id == Some(lo),
            overall: t.overall_score,
            axes: axes_of(t),
        })
        .collect();
    v.sort_by_key(|p| (p.started_at, p.session_id));
    v
}

/// One session's attempts at a pair, against the first session on that pair.
#[derive(Debug, Clone, PartialEq)]
pub struct PairSession {
    pub session_id: i64,
    pub started_at: i64,
    pub kind: String,
    /// Transitions on this pair in the session (either direction).
    pub transitions: u32,
    pub forward: u32,
    /// Session means over those transitions.
    pub overall: Option<f32>,
    pub axes: [Option<f32>; 5],
    /// Versus the first attempt (the earliest session with a value), `None` on the first
    /// attempt itself or when either side has no value.
    pub delta: Option<f32>,
    pub delta_axes: [Option<f32>; 5],
    /// The best overall on this pair so far (ties: the earliest).
    pub personal_best: bool,
}

/// Every session on one track pair, oldest first, each with its change since the first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PairDeepDive {
    /// Lower id first.
    pub a: i64,
    pub b: i64,
    pub label_a: String,
    pub label_b: String,
    pub sessions: Vec<PairSession>,
    /// The first attempt's overall and per-axis baselines.
    pub first: Option<f32>,
    pub first_axes: [Option<f32>; 5],
    /// Latest session's change since the first.
    pub latest_delta: Option<f32>,
}

fn delta(now: Option<f32>, base: Option<f32>, is_base: bool) -> Option<f32> {
    if is_base {
        return None;
    }
    Some(now? - base?)
}

/// The per-pair deep dive: every analysed session that mixed `a` and `b` (either
/// direction), with session means and the change versus the first attempt.
pub fn pair_deep_dive(trans: &[ScoredTransition], a: i64, b: i64) -> PairDeepDive {
    let (lo, hi) = (a.min(b), a.max(b));
    let on_pair: Vec<&ScoredTransition> = trans
        .iter()
        .filter(|t| {
            matches!((t.from_track_id, t.to_track_id), (Some(f), Some(to))
                if (f, to) == (lo, hi) || (f, to) == (hi, lo))
        })
        .collect();
    let mut by: BTreeMap<(i64, i64), Vec<&ScoredTransition>> = BTreeMap::new();
    for t in &on_pair {
        by.entry((t.started_at, t.session_id)).or_default().push(t);
    }
    let mut sessions: Vec<PairSession> = by
        .into_iter()
        .map(|((started_at, session_id), ts)| {
            let mut axes = [None; 5];
            for ax in Axis::ALL {
                axes[ax.index()] = mean(ts.iter().filter_map(|t| axes_of(t)[ax.index()]));
            }
            PairSession {
                session_id,
                started_at,
                kind: ts[0].kind.clone(),
                transitions: ts.len() as u32,
                forward: ts.iter().filter(|t| t.from_track_id == Some(lo)).count() as u32,
                overall: mean(ts.iter().filter_map(|t| t.overall_score)),
                axes,
                delta: None,
                delta_axes: [None; 5],
                personal_best: false,
            }
        })
        .collect();
    // Baselines: the earliest session that has a value.
    let first_ix = sessions.iter().position(|s| s.overall.is_some());
    let first = first_ix.and_then(|i| sessions[i].overall);
    let mut first_axes = [None; 5];
    let mut first_axes_ix = [None; 5];
    for ax in Axis::ALL {
        let i = ax.index();
        first_axes_ix[i] = sessions.iter().position(|s| s.axes[i].is_some());
        first_axes[i] = first_axes_ix[i].and_then(|j| sessions[j].axes[i]);
    }
    let mut best: Option<f32> = None;
    for (j, s) in sessions.iter_mut().enumerate() {
        s.delta = delta(s.overall, first, Some(j) == first_ix);
        for ax in Axis::ALL {
            let i = ax.index();
            s.delta_axes[i] = delta(s.axes[i], first_axes[i], Some(j) == first_axes_ix[i]);
        }
        if let Some(o) = s.overall
            && best.is_none_or(|b| o > b)
        {
            best = Some(o);
            s.personal_best = true;
        }
    }
    // Only the current best keeps the flag.
    if let Some(b) = best
        && let Some(keep) = sessions.iter().position(|s| s.overall == Some(b))
    {
        for (j, s) in sessions.iter_mut().enumerate() {
            s.personal_best = j == keep;
        }
    }
    let (mut label_a, mut label_b) = (String::new(), String::new());
    for t in &on_pair {
        let (fl, tl) = labels(t);
        let (x, y) = if t.from_track_id == Some(lo) {
            (fl, tl)
        } else {
            (tl, fl)
        };
        if !x.is_empty() {
            label_a = x;
        }
        if !y.is_empty() {
            label_b = y;
        }
    }
    PairDeepDive {
        a: lo,
        b: hi,
        label_a,
        label_b,
        latest_delta: sessions.last().and_then(|s| s.delta),
        sessions,
        first,
        first_axes,
    }
}

/// The whole dashboard.
pub fn progress(
    trans: &[ScoredTransition],
    sessions: &[SessionRow],
    now_s: i64,
    utc_offset_s: i64,
) -> Progress {
    let points = session_points(trans);
    let best = points
        .iter()
        .filter_map(|p| p.overall.map(|o| (p.session_id, o)))
        .fold(None::<(i64, f32)>, |b, x| match b {
            Some(b) if b.1 >= x.1 => Some(b),
            _ => Some(x),
        });
    let mut best_axes = [None; 5];
    let mut recent_axes = [None; 5];
    let recent_pts = &points[points.len().saturating_sub(RECENT_SESSIONS)..];
    for a in Axis::ALL {
        let i = a.index();
        best_axes[i] = points
            .iter()
            .filter_map(|p| p.axes[i].map(|s| (p.session_id, s)))
            .fold(None::<(i64, f32)>, |b, x| match b {
                Some(b) if b.1 >= x.1 => Some(b),
                _ => Some(x),
            });
        recent_axes[i] = mean(recent_pts.iter().filter_map(|p| p.axes[i]));
    }
    let weakest = Axis::ALL
        .into_iter()
        .filter_map(|a| recent_axes[a.index()].map(|s| (a, s)))
        .min_by(|x, y| x.1.total_cmp(&y.1))
        .map(|(a, _)| a);
    Progress {
        recent: mean(recent_pts.iter().filter_map(|p| p.overall)),
        best,
        best_axes,
        recent_axes,
        weakest,
        streak: streak(sessions, now_s, utc_offset_s),
        pairs: pairs(trans),
        points,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const DAY: i64 = 86_400;

    fn st(
        session: i64,
        at: i64,
        pair: (i64, i64),
        overall: f32,
        axes: [Option<f32>; 5],
    ) -> ScoredTransition {
        ScoredTransition {
            session_id: session,
            started_at: at,
            kind: "free".into(),
            idx: 0,
            from_track_id: Some(pair.0),
            to_track_id: Some(pair.1),
            overall_score: Some(overall),
            details_json: format!(
                "{{\"from_label\":\"T{}\",\"to_label\":\"T{}\"}}",
                pair.0, pair.1
            ),
            axes: Axis::ALL
                .into_iter()
                .map(|a| (a.key().to_owned(), axes[a.index()]))
                .collect(),
        }
    }

    fn row(id: i64, at: i64, status: SessionStatus) -> SessionRow {
        SessionRow {
            id,
            started_at: at,
            dir: PathBuf::new(),
            duration_s: 200.0,
            sample_rate: 48_000,
            bit_depth: 16,
            status,
            scoring_version: None,
            overall_score: None,
            transition_count: 0,
            analysed_at: None,
            summary_json: None,
            kind: "free".into(),
            drill_json: None,
            lesson_id: None,
        }
    }

    #[test]
    fn sessions_become_trend_points_with_axis_means() {
        let t = vec![
            st(
                1,
                100,
                (1, 2),
                60.0,
                [Some(100.0), Some(50.0), None, Some(40.0), Some(80.0)],
            ),
            st(
                1,
                100,
                (2, 3),
                80.0,
                [Some(80.0), Some(70.0), None, None, Some(60.0)],
            ),
            st(
                2,
                200,
                (1, 2),
                90.0,
                [Some(100.0), Some(90.0), Some(100.0), Some(80.0), Some(90.0)],
            ),
        ];
        let p = session_points(&t);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].overall, Some(70.0));
        assert_eq!(
            p[0].axes,
            [Some(90.0), Some(60.0), None, Some(40.0), Some(70.0)]
        );
        assert_eq!(p[0].transitions, 2);
        let pr = progress(&t, &[], 300, 0);
        assert_eq!(pr.best, Some((2, 90.0)));
        assert_eq!(pr.best_axes[Axis::BeatDrift.index()], Some((2, 80.0)));
        assert_eq!(pr.recent, Some(80.0));
        // Recent beat drift (40, 80 → 60) is the weakest recent axis.
        assert_eq!(pr.recent_axes[Axis::BeatDrift.index()], Some(60.0));
        assert_eq!(pr.weakest, Some(Axis::BeatDrift));
        assert!(progress(&[], &[], 0, 0).weakest.is_none());
    }

    #[test]
    fn streaks_count_consecutive_practice_days() {
        let now = 100 * DAY + 3600;
        let s = vec![
            row(1, 90 * DAY, SessionStatus::Analysed),
            row(2, 91 * DAY + 5, SessionStatus::Recorded),
            row(3, 92 * DAY, SessionStatus::Analysed),
            row(4, 92 * DAY + 60, SessionStatus::Analysed), // same day twice
            row(5, 98 * DAY, SessionStatus::Analysed),
            row(6, 99 * DAY, SessionStatus::Analysed),
            row(7, 100 * DAY, SessionStatus::Failed), // failed sessions don't count
        ];
        let k = streak(&s, now, 0);
        assert_eq!(
            k,
            Streak {
                current: 2,
                longest: 3,
                days_practised: 5
            }
        );
        // Practised today: today counts.
        let mut s2 = s.clone();
        s2.push(row(8, 100 * DAY + 10, SessionStatus::Recorded));
        assert_eq!(streak(&s2, now, 0).current, 3);
        // Two days without: streak over.
        assert_eq!(streak(&s, now + 2 * DAY, 0).current, 0);
        // A +10 h offset moves a 20:00 UTC session onto the next local day.
        let late = vec![
            row(1, 50 * DAY + 20 * 3600, SessionStatus::Analysed),
            row(2, 52 * DAY + 3600, SessionStatus::Analysed),
        ];
        assert_eq!(streak(&late, 52 * DAY + 7200, 0).longest, 1);
        assert_eq!(streak(&late, 52 * DAY + 7200, 10 * 3600).longest, 2);
        assert_eq!(streak(&late, 52 * DAY + 7200, 10 * 3600).current, 2);
        assert_eq!(day_of(-1, 0), -1);
    }

    #[test]
    fn pairs_merge_both_directions_and_keep_their_history() {
        let t = vec![
            st(1, 100, (2, 1), 50.0, [Some(50.0); 5]),
            st(2, 200, (1, 2), 70.0, [Some(70.0); 5]),
            st(2, 200, (3, 4), 99.0, [Some(99.0); 5]),
            st(3, 300, (1, 2), 65.0, [Some(65.0); 5]),
        ];
        let ps = pairs(&t);
        assert_eq!(ps.len(), 2);
        let p = &ps[0];
        assert_eq!((p.a, p.b, p.transitions, p.sessions), (1, 2, 3, 3));
        assert_eq!((p.label_a.as_str(), p.label_b.as_str()), ("T1", "T2"));
        assert_eq!((p.best, p.last), (Some(70.0), Some(65.0)));
        assert!((p.mean.unwrap() - 61.666).abs() < 0.01);
        let h = pair_history(&t, 2, 1);
        assert_eq!(h.len(), 3);
        assert_eq!(
            h.iter().map(|x| x.forward).collect::<Vec<_>>(),
            vec![false, true, true]
        );
        assert_eq!(h[2].overall, Some(65.0));
        assert!(pair_history(&t, 1, 9).is_empty());
    }

    #[test]
    fn pair_deep_dive_shows_every_session_against_the_first() {
        let mut d = [None; 5];
        d[Axis::BeatDrift.index()] = Some(60.0);
        let mut d2 = [None; 5];
        d2[Axis::BeatDrift.index()] = Some(90.0);
        let trans = vec![
            // Session 1: one attempt (the first), plus an unrelated pair.
            st(1, DAY, (1, 2), 50.0, d),
            st(1, DAY, (3, 4), 99.0, d2),
            // Session 2: two attempts, one each direction.
            st(2, 2 * DAY, (1, 2), 70.0, d2),
            st(2, 2 * DAY, (2, 1), 80.0, d2),
            // Session 3: worse than session 2, still better than the first.
            st(3, 3 * DAY, (2, 1), 60.0, [None; 5]),
        ];
        let dd = pair_deep_dive(&trans, 2, 1);
        assert_eq!(
            (dd.a, dd.b, dd.label_a.as_str(), dd.label_b.as_str()),
            (1, 2, "T1", "T2")
        );
        assert_eq!(dd.sessions.len(), 3);
        assert_eq!(dd.first, Some(50.0));
        let s: Vec<_> = dd
            .sessions
            .iter()
            .map(|s| {
                (
                    s.session_id,
                    s.transitions,
                    s.forward,
                    s.overall,
                    s.delta,
                    s.personal_best,
                )
            })
            .collect();
        assert_eq!(
            s,
            vec![
                (1, 1, 1, Some(50.0), None, false),
                (2, 2, 1, Some(75.0), Some(25.0), true),
                (3, 1, 0, Some(60.0), Some(10.0), false),
            ]
        );
        let bd = Axis::BeatDrift.index();
        assert_eq!(dd.first_axes[bd], Some(60.0));
        assert_eq!(dd.sessions[1].delta_axes[bd], Some(30.0));
        // Axis not measured in session 3: no delta rather than a made-up one.
        assert_eq!(dd.sessions[2].delta_axes[bd], None);
        assert_eq!(dd.latest_delta, Some(10.0));
        assert_eq!(
            pair_deep_dive(&trans, 7, 8),
            PairDeepDive {
                a: 7,
                b: 8,
                ..Default::default()
            }
        );
    }

    #[test]
    fn pair_deep_dive_baseline_skips_unscored_sessions() {
        let mut first = st(1, DAY, (1, 2), 0.0, [None; 5]);
        first.overall_score = None;
        let trans = vec![
            first,
            st(2, 2 * DAY, (1, 2), 70.0, [None; 5]),
            st(3, 3 * DAY, (1, 2), 65.0, [None; 5]),
        ];
        let dd = pair_deep_dive(&trans, 1, 2);
        assert_eq!(dd.first, Some(70.0));
        assert_eq!(dd.sessions[0].delta, None);
        assert_eq!(dd.sessions[1].delta, None, "the baseline itself");
        assert_eq!(dd.sessions[2].delta, Some(-5.0));
        assert!(dd.sessions[1].personal_best && !dd.sessions[2].personal_best);
    }
}
