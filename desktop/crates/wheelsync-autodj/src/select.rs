//! Picking the next track: a deterministic score over key, tempo and energy, with hard
//! limits that are relaxed step by step only when nothing passes them.
//!
//! * **Key** (Camelot wheel). The incoming track is tempo-synced to the playing one, which
//!   also shifts its pitch (no key lock in the engine): ±6 % of tempo is about a semitone.
//!   So the key compared is the one the track will *sound* in at the synced tempo.
//!   Allowed moves by strictness — exact: same key or relative major/minor; normal: also
//!   ±1 on the wheel (a perfect fifth); loose: also ±2 and the ±1 diagonal ("energy boost",
//!   e.g. 8A → 9B). Unknown keys are neither rewarded nor excluded.
//! * **Tempo**: the tempo change sync must make, as a percentage, within ±window; smaller
//!   is better. No half/double-time matching (the sync engine doesn't do it either).
//! * **Energy**: closeness to the set arc's target at the time the track would start. The
//!   energy is the analysed profile (loudness, brightness, onset density), ranked within
//!   the pool; unmeasured tracks score neutral.
//! * **Recently played** tracks (at least the last 20 this session), and those already
//!   queued or skipped, are never picked. **Artists** heard recently are penalised: −0.2
//!   within the last 4 tracks, −0.08 within the last 20 (played or planned before it).
//!
//! Relaxation order when no candidate passes: any key → unknown tempos (and, only with
//! *allow tempo jumps*, a doubled tempo window) → (only with tempo jumps) any tempo.
//! Without tempo jumps a successor is never more than the tempo window away.

use crate::settings::{AutoDjSettings, KeyStrictness, SetArc};
use std::collections::HashSet;
use wheelsync_core::MusicalKey;

/// A track the picker can choose.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub bpm: Option<f32>,
    pub key: Option<MusicalKey>,
    /// Energy rank in the pool, 0..1 (see [`crate::energy`]).
    pub energy: Option<f32>,
    pub duration_s: f64,
}

/// What is playing (or will be) when the candidate comes in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seed {
    /// Tempo the candidate will be synced to.
    pub bpm: Option<f32>,
    /// Key as it sounds at that tempo.
    pub key: Option<MusicalKey>,
    pub energy: Option<f32>,
}

/// Score breakdown, each part 0..1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    pub total: f32,
    pub key: f32,
    pub tempo: f32,
    pub energy: f32,
    /// Tempo ratio sync will apply (1.0 when unknown).
    pub ratio: f32,
    /// Relaxation stage that admitted it (0 = all limits met).
    pub relaxed: u8,
    /// Whether the key is within the strictness setting.
    pub key_ok: bool,
    /// Penalty applied for a recently heard artist (0 = none).
    pub artist_penalty: f32,
}

/// Artists heard within this many tracks get [`ARTIST_PENALTY_NEAR`], within the ring
/// ([`crate::conductor::HISTORY_RING`]) [`ARTIST_PENALTY_FAR`].
pub const ARTIST_NEAR: usize = 4;
pub const ARTIST_PENALTY_NEAR: f32 = 0.2;
pub const ARTIST_PENALTY_FAR: f32 = 0.08;

/// Penalty for `artist` given recently heard artists (oldest first).
pub fn artist_penalty(artist: &str, recent_artists: &[String]) -> f32 {
    let a = artist.trim();
    if a.is_empty() {
        return 0.0;
    }
    let ring = crate::conductor::HISTORY_RING;
    let recent = &recent_artists[recent_artists.len().saturating_sub(ring)..];
    match recent
        .iter()
        .rev()
        .position(|r| r.trim().eq_ignore_ascii_case(a))
    {
        Some(i) if i < ARTIST_NEAR => ARTIST_PENALTY_NEAR,
        Some(_) => ARTIST_PENALTY_FAR,
        None => 0.0,
    }
}

/// The key a track sounds in when played at `ratio` × its tempo (nearest semitone).
pub fn pitched_key(key: MusicalKey, ratio: f32) -> MusicalKey {
    if !(ratio.is_finite() && ratio > 0.0) {
        return key;
    }
    let semis = (12.0 * ratio.log2()).round() as i32;
    // One semitone up is seven steps around the Camelot wheel.
    let n = (key.number() as i32 - 1 + 7 * semis).rem_euclid(12) + 1;
    MusicalKey::new(n as u8, key.is_major()).unwrap_or(key)
}

/// Harmonic score of moving from `from` to `to`, `None` if strictness forbids it.
pub fn key_score(from: MusicalKey, to: MusicalKey, strictness: KeyStrictness) -> Option<f32> {
    let d = (to.number() as i32 - from.number() as i32).rem_euclid(12);
    let steps = d.min(12 - d); // 0..=6 around the wheel
    let same_mode = from.is_major() == to.is_major();
    let (score, needs) = match (steps, same_mode) {
        (0, true) => (1.0, KeyStrictness::Exact),
        (0, false) => (0.9, KeyStrictness::Exact),
        (1, true) => (0.85, KeyStrictness::Normal),
        (1, false) => (0.55, KeyStrictness::Loose),
        (2, true) => (0.5, KeyStrictness::Loose),
        _ => return None,
    };
    let rank = |k: KeyStrictness| k as u8; // Exact < Normal < Loose
    (rank(needs) <= rank(strictness)).then_some(score)
}

/// Score `c` as the track after `seed`, aiming at `target_energy`. `relax` is the
/// relaxation stage (0..=3); `None` if the candidate is not admissible at that stage.
/// `recent_artists`: artists heard before it, oldest first.
pub fn score(
    seed: &Seed,
    c: &Candidate,
    target_energy: Option<f32>,
    s: &AutoDjSettings,
    relax: u8,
    recent_artists: &[String],
) -> Option<Score> {
    let ratio = match (seed.bpm, c.bpm) {
        (Some(a), Some(b)) if a > 0.0 && b > 0.0 => Some(a / b),
        _ => None,
    };
    let jumps = s.allow_tempo_jumps;
    let window = s.bpm_window_pct * if relax >= 2 && jumps { 2.0 } else { 1.0 };
    let tempo = match ratio {
        Some(r) => {
            let delta = (r - 1.0).abs() * 100.0;
            // The tempo-jump guard: past the window only when the owner allows jumps.
            if delta > window && (relax < 3 || !jumps) {
                return None;
            }
            (1.0 - delta / window).max(0.0)
        }
        None if relax >= 2 => 0.3,
        None => return None,
    };
    let (key, key_ok) = match (seed.key, c.key) {
        (Some(from), Some(to)) => {
            let heard = pitched_key(to, ratio.unwrap_or(1.0));
            match key_score(from, heard, s.key_strictness) {
                Some(k) => (k, true),
                None if relax >= 1 => (0.0, false),
                None => return None,
            }
        }
        _ => (0.5, true),
    };
    let energy = match (target_energy, c.energy) {
        (Some(t), Some(e)) => 1.0 - (t - e).abs(),
        _ => 0.5,
    };
    let wsum = (s.weight_key + s.weight_bpm + s.weight_energy).max(1e-6);
    let penalty = artist_penalty(&c.artist, recent_artists);
    let total =
        (s.weight_key * key + s.weight_bpm * tempo + s.weight_energy * energy) / wsum - penalty;
    Some(Score {
        artist_penalty: penalty,
        total,
        key,
        tempo,
        energy,
        ratio: ratio.unwrap_or(1.0),
        relaxed: relax,
        key_ok,
    })
}

/// Best next track, or `None` if every candidate is excluded. Deterministic: ties go to
/// the lower track id.
pub fn pick_next<'a>(
    seed: &Seed,
    pool: &'a [Candidate],
    exclude: &HashSet<i64>,
    target_energy: Option<f32>,
    s: &AutoDjSettings,
    recent_artists: &[String],
) -> Option<(&'a Candidate, Score)> {
    for relax in 0..=3u8 {
        let best = pool
            .iter()
            .filter(|c| !exclude.contains(&c.id))
            .filter_map(|c| {
                score(seed, c, target_energy, s, relax, recent_artists).map(|sc| (c, sc))
            })
            .max_by(|(a, sa), (b, sb)| sa.total.total_cmp(&sb.total).then(b.id.cmp(&a.id)));
        if best.is_some() {
            return best;
        }
    }
    None
}

/// Energy the set should be at, `progress` (0..1) of the way through. `current` is the
/// energy of what's playing (used by [`SetArc::Steady`]).
pub fn target_energy(s: &AutoDjSettings, progress: f64, current: Option<f32>) -> Option<f32> {
    let p = progress.clamp(0.0, 1.0) as f32;
    Some(match s.arc {
        SetArc::WarmUp => 0.25 + 0.6 * p,
        SetArc::Peak => {
            if p < 0.2 {
                0.55 + 1.75 * p
            } else if p < 0.85 {
                0.9
            } else {
                0.9 - (p - 0.85) / 0.15 * 0.2
            }
        }
        SetArc::Chill => 0.5 - 0.3 * p,
        SetArc::Steady => return current,
        SetArc::Custom => curve_at(&s.custom_arc, p)?,
    })
}

/// Piecewise-linear curve through points spread evenly over 0..1.
pub fn curve_at(points: &[f32], p: f32) -> Option<f32> {
    match points {
        [] => None,
        [v] => Some(*v),
        _ => {
            let x = p.clamp(0.0, 1.0) * (points.len() - 1) as f32;
            let i = (x.floor() as usize).min(points.len() - 2);
            let f = x - i as f32;
            Some(points[i] + (points[i + 1] - points[i]) * f)
        }
    }
}

/// A planned queue entry with the reason it was picked.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub candidate: Candidate,
    pub score: Score,
    /// e.g. "8A→9A · tempo +1.8% · energy 0.62→0.66".
    pub why: String,
}

/// Plan `count` tracks after `seed`, greedily: each pick seeds the next. `elapsed_s` is
/// how far into the set the first one starts; the arc target advances with each track.
/// `recent_artists`: artists played before the seed's successor, oldest first.
pub fn plan_chain(
    seed: Seed,
    pool: &[Candidate],
    exclude: &HashSet<i64>,
    s: &AutoDjSettings,
    elapsed_s: f64,
    count: usize,
    recent_artists: &[String],
) -> Vec<Planned> {
    let set_s = s.set_minutes.max(1) as f64 * 60.0;
    let mut out = vec![];
    let mut exclude = exclude.clone();
    let mut artists = recent_artists.to_vec();
    let mut seed = seed;
    let mut t = elapsed_s;
    for _ in 0..count {
        let target = target_energy(s, t / set_s, seed.energy);
        let Some((c, sc)) = pick_next(&seed, pool, &exclude, target, s, &artists) else {
            break;
        };
        exclude.insert(c.id);
        artists.push(c.artist.clone());
        out.push(Planned {
            why: explain(&seed, c, &sc, target),
            candidate: c.clone(),
            score: sc,
        });
        // With a tempo return the next blend happens at this track's own tempo; without
        // one, the set stays at the tempo it was synced to.
        let tempo = if s.tempo_return_bars > 0 {
            c.bpm.or(seed.bpm)
        } else {
            seed.bpm.or(c.bpm)
        };
        let heard_key = c.key.map(|k| {
            let r = match (tempo, c.bpm) {
                (Some(t), Some(b)) => t / b,
                _ => 1.0,
            };
            pitched_key(k, r)
        });
        seed = Seed {
            bpm: tempo,
            key: heard_key.or(seed.key),
            energy: c.energy.or(seed.energy),
        };
        // Arc progress moves on by the time the track plays (minus a blend, roughly).
        t += (c.duration_s - 30.0).max(30.0);
    }
    out
}

fn explain(seed: &Seed, c: &Candidate, sc: &Score, target: Option<f32>) -> String {
    let mut parts = vec![];
    match (seed.key, c.key) {
        (Some(a), Some(b)) => {
            let heard = pitched_key(b, sc.ratio);
            let shift = if heard == b {
                String::new()
            } else {
                format!(" (plays as {})", heard.camelot())
            };
            let clash = if sc.key_ok { "" } else { ", key clash" };
            parts.push(format!("{}→{}{shift}{clash}", a.camelot(), b.camelot()));
        }
        _ => parts.push("key unknown".into()),
    }
    if c.bpm.is_some() && seed.bpm.is_some() {
        parts.push(format!("tempo {:+.1}%", (sc.ratio - 1.0) * 100.0));
    } else {
        parts.push("tempo unknown".into());
    }
    if let (Some(t), Some(e)) = (target, c.energy) {
        parts.push(format!("energy {e:.2} (aim {t:.2})"));
    }
    if sc.artist_penalty > 0.0 {
        parts.push("artist heard recently".into());
    }
    if sc.relaxed > 0 {
        parts.push("limits relaxed".into());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> MusicalKey {
        MusicalKey::parse_camelot(s).unwrap()
    }

    fn cand(id: i64, bpm: f32, key: &str, energy: f32) -> Candidate {
        Candidate {
            id,
            title: format!("T{id}"),
            artist: format!("Artist {}", id % 7),
            bpm: Some(bpm),
            key: Some(k(key)),
            energy: Some(energy),
            duration_s: 300.0,
        }
    }

    /// Deterministic LCG for synthetic libraries.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn unit(&mut self) -> f32 {
            (self.next() % 10_000) as f32 / 10_000.0
        }
    }

    fn synthetic_library(n: i64, seed: u64) -> Vec<Candidate> {
        let mut r = Lcg(seed);
        (1..=n)
            .map(|id| {
                let key =
                    MusicalKey::new((r.next() % 12) as u8 + 1, r.next().is_multiple_of(2)).unwrap();
                let bpm = 118.0 + r.unit() * 14.0;
                let mut c = cand(id, bpm, "1A", r.unit());
                c.key = Some(key);
                c
            })
            .collect()
    }

    #[test]
    fn camelot_rules_by_strictness() {
        use KeyStrictness::*;
        let from = k("8A");
        assert_eq!(key_score(from, k("8A"), Exact), Some(1.0));
        assert_eq!(key_score(from, k("8B"), Exact), Some(0.9));
        assert_eq!(key_score(from, k("9A"), Exact), None);
        assert_eq!(key_score(from, k("9A"), Normal), Some(0.85));
        assert_eq!(key_score(from, k("7A"), Normal), Some(0.85));
        assert_eq!(key_score(from, k("9B"), Normal), None);
        assert_eq!(key_score(from, k("9B"), Loose), Some(0.55));
        assert_eq!(key_score(from, k("10A"), Loose), Some(0.5));
        assert_eq!(key_score(from, k("2A"), Loose), None);
        assert_eq!(key_score(k("12A"), k("1A"), Normal), Some(0.85), "wraps");
    }

    #[test]
    fn pitch_shift_moves_the_key_around_the_wheel() {
        assert_eq!(pitched_key(k("8B"), 1.0), k("8B"));
        assert_eq!(pitched_key(k("8B"), 1.02), k("8B"), "under half a semitone");
        // +1 semitone (≈ +5.9 %): C major (8B) → C♯ major (3B).
        assert_eq!(pitched_key(k("8B"), 2f32.powf(1.0 / 12.0)), k("3B"));
        assert_eq!(pitched_key(k("8A"), 2f32.powf(-1.0 / 12.0)), k("1A"));
    }

    #[test]
    fn tempo_window_and_relaxation() {
        let s = AutoDjSettings {
            allow_tempo_jumps: true, // ±6 %, relaxations may go past it
            ..Default::default()
        };
        let seed = Seed {
            bpm: Some(124.0),
            key: Some(k("8A")),
            energy: Some(0.5),
        };
        let near = cand(1, 125.0, "8A", 0.5);
        let far = cand(2, 150.0, "8A", 0.5); // −17 %: outside even the doubled window
        assert!(score(&seed, &near, Some(0.5), &s, 0, &[]).unwrap().tempo > 0.8);
        assert!(score(&seed, &far, Some(0.5), &s, 0, &[]).is_none());
        assert!(score(&seed, &far, Some(0.5), &s, 3, &[]).is_some());
        // Only the far one is available: it's picked, marked as relaxed.
        let pool = [far.clone()];
        let (c, sc) = pick_next(&seed, &pool, &HashSet::new(), Some(0.5), &s, &[]).unwrap();
        assert_eq!((c.id, sc.relaxed), (2, 3));
        // Excluded (recently played) tracks are never picked, whatever the relaxation.
        assert!(pick_next(&seed, &pool, &HashSet::from([2]), None, &s, &[]).is_none());
    }

    #[test]
    fn harmonic_pick_beats_random() {
        let s = AutoDjSettings::default();
        let pool = synthetic_library(300, 42);
        let start = &pool[0];
        let seed = Seed {
            bpm: start.bpm,
            key: start.key,
            energy: start.energy,
        };
        let chain = plan_chain(seed, &pool, &HashSet::from([start.id]), &s, 0.0, 30, &[]);
        assert_eq!(chain.len(), 30);
        // Every transition in the chain is harmonic (as heard) and within the tempo window.
        let mut prev = (start.key.unwrap(), start.bpm.unwrap());
        let mut harmonic = 0;
        for p in &chain {
            let c = &p.candidate;
            let r = prev.1 / c.bpm.unwrap();
            let heard = pitched_key(c.key.unwrap(), r);
            if key_score(prev.0, heard, s.key_strictness).is_some() {
                harmonic += 1;
            }
            assert!(((r - 1.0) * 100.0).abs() <= s.bpm_window_pct, "{}", p.why);
            prev = (c.key.unwrap(), c.bpm.unwrap()); // tempo returns home after each blend
        }
        // A random walk through the same library, for comparison.
        let mut rng = Lcg(7);
        let mut random_harmonic = 0;
        let mut prev = start.key.unwrap();
        for _ in 0..30 {
            let c = &pool[(rng.next() % pool.len() as u64) as usize];
            if key_score(prev, c.key.unwrap(), s.key_strictness).is_some() {
                random_harmonic += 1;
            }
            prev = c.key.unwrap();
        }
        assert_eq!(harmonic, 30, "{chain:#?}");
        assert!(random_harmonic < 15, "random walk: {random_harmonic}/30");
        // No repeats.
        let ids: HashSet<i64> = chain.iter().map(|p| p.candidate.id).collect();
        assert_eq!(ids.len(), 30);
        // Deterministic.
        let again = plan_chain(seed, &pool, &HashSet::from([start.id]), &s, 0.0, 30, &[]);
        assert_eq!(chain, again);
    }

    #[test]
    fn arc_steers_energy() {
        let pool: Vec<Candidate> = (0..11)
            .map(|i| cand(i + 1, 124.0, "8A", i as f32 / 10.0))
            .collect();
        let seed = Seed {
            bpm: Some(124.0),
            key: Some(k("8A")),
            energy: Some(0.5),
        };
        let mut s = AutoDjSettings::default();
        let pick_at = |s: &AutoDjSettings, progress: f64| {
            let t = target_energy(s, progress, seed.energy);
            pick_next(&seed, &pool, &HashSet::new(), t, s, &[])
                .unwrap()
                .0
                .energy
                .unwrap()
        };
        s.arc = SetArc::WarmUp;
        assert!(pick_at(&s, 0.0) < 0.35 && pick_at(&s, 1.0) > 0.75);
        s.arc = SetArc::Chill;
        assert!(pick_at(&s, 1.0) < 0.25);
        s.arc = SetArc::Peak;
        assert!(pick_at(&s, 0.5) >= 0.9);
        s.arc = SetArc::Steady;
        assert_eq!(pick_at(&s, 0.7), 0.5);
        s.arc = SetArc::Custom;
        s.custom_arc = vec![0.1, 0.9];
        assert_eq!(pick_at(&s, 0.0), 0.1);
        assert_eq!(pick_at(&s, 1.0), 0.9);
        assert_eq!(curve_at(&[0.0, 1.0, 0.0], 0.25), Some(0.5));
    }

    #[test]
    fn tempo_jump_guard_never_exceeds_the_window_unless_allowed() {
        let mut s = AutoDjSettings::default(); // ±6 %, no jumps
        let seed = Seed {
            bpm: Some(124.0),
            key: Some(k("8A")),
            energy: Some(0.5),
        };
        // Only far tracks: 7 % and 20 % away, perfect key and energy.
        let pool = [cand(1, 133.3, "8A", 0.5), cand(2, 155.0, "8A", 0.5)];
        for relax in 0..=3 {
            assert!(score(&seed, &pool[0], Some(0.5), &s, relax, &[]).is_none());
        }
        assert!(pick_next(&seed, &pool, &HashSet::new(), Some(0.5), &s, &[]).is_none());
        assert!(plan_chain(seed, &pool, &HashSet::new(), &s, 0.0, 3, &[]).is_empty());
        // The owner's window is what counts: widen it and the 7 % one qualifies.
        s.bpm_window_pct = 8.0;
        // (Synced 7 % faster it sounds a semitone higher: a key clash, so the key limit is
        // the one relaxed — never the tempo window.)
        let (c, sc) = pick_next(&seed, &pool, &HashSet::new(), Some(0.5), &s, &[]).unwrap();
        assert_eq!((c.id, sc.relaxed, sc.key_ok), (1, 1, false));
        // With jumps allowed, relaxation may go past it.
        s.bpm_window_pct = 6.0;
        s.allow_tempo_jumps = true;
        let (c, sc) = pick_next(&seed, &pool, &HashSet::new(), Some(0.5), &s, &[]).unwrap();
        assert_eq!((c.id, sc.relaxed), (1, 2));
        // Unknown tempos are allowed (they can't be checked) only after known ones fail.
        let mut unknown = cand(3, 0.0, "8A", 0.5);
        unknown.bpm = None;
        let pool = [unknown, cand(4, 126.0, "3B", 0.1)];
        s.allow_tempo_jumps = false;
        let (c, _) = pick_next(&seed, &pool, &HashSet::new(), Some(0.5), &s, &[]).unwrap();
        assert_eq!(
            c.id, 4,
            "a known tempo in the window (key relaxed) beats an unknown one"
        );
    }

    #[test]
    fn recent_artists_are_avoided_and_picks_stay_deterministic() {
        let s = AutoDjSettings::default();
        let seed = Seed {
            bpm: Some(124.0),
            key: Some(k("8A")),
            energy: Some(0.5),
        };
        let mut a = cand(1, 124.0, "8A", 0.5);
        a.artist = "Same Artist".into();
        let mut b = cand(2, 124.5, "8A", 0.48);
        b.artist = "Other".into();
        let pool = [a, b];
        // Without history the closer match (1) wins; heard just before, 2 wins.
        let pick = |recent: &[String]| {
            pick_next(&seed, &pool, &HashSet::new(), Some(0.5), &s, recent)
                .unwrap()
                .0
                .id
        };
        assert_eq!(pick(&[]), 1);
        assert_eq!(pick(&["same artist ".into()]), 2, "case and spaces ignored");
        assert_eq!(
            artist_penalty("Same Artist", &["Same Artist".into()]),
            ARTIST_PENALTY_NEAR
        );
        let far: Vec<String> = std::iter::once("Same Artist".to_string())
            .chain((0..10).map(|i| format!("X{i}")))
            .collect();
        assert_eq!(artist_penalty("Same Artist", &far), ARTIST_PENALTY_FAR);
        let gone: Vec<String> = std::iter::once("Same Artist".to_string())
            .chain((0..20).map(|i| format!("X{i}")))
            .collect();
        assert_eq!(
            artist_penalty("Same Artist", &gone),
            0.0,
            "out of the 20-track ring"
        );
        assert_eq!(artist_penalty("", &["".into()]), 0.0);

        // A chain over a library where artists repeat: no artist twice within 4 tracks
        // when there is a choice, deterministic, and history exclusions hold.
        let pool = synthetic_library(200, 9);
        let start = &pool[0];
        let seed = Seed {
            bpm: start.bpm,
            key: start.key,
            energy: start.energy,
        };
        let played: HashSet<i64> = (1..=20).collect();
        let recent: Vec<String> = pool[..20].iter().map(|c| c.artist.clone()).collect();
        let chain = plan_chain(seed, &pool, &played, &s, 0.0, 12, &recent);
        assert_eq!(chain.len(), 12);
        assert!(chain.iter().all(|p| !played.contains(&p.candidate.id)));
        let again = plan_chain(seed, &pool, &played, &s, 0.0, 12, &recent);
        assert_eq!(chain, again);
        let artists: Vec<&str> = chain.iter().map(|p| p.candidate.artist.as_str()).collect();
        for w in artists.windows(2) {
            assert_ne!(w[0], w[1], "{artists:?}");
        }
    }
}
