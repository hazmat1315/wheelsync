//! The planner thread: reads candidate tracks and their analysed features from the
//! library, ranks their energy, runs the selection engine and answers [`PlanRequest`]s by
//! message. It never touches the engine.
//!
//! While **active** (Auto-DJ on, or its panel open — see [`PlannerMsg::Active`]) and idle,
//! it backfills features (meter, energy) of pool tracks analysed before they existed, one
//! track at a time. Inactive, it decodes nothing.

use crate::energy;
use crate::select::{self, Candidate, Seed};
use crate::settings::{AutoDjSettings, QueueSource};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wheelsync_core::{MusicalKey, TrackFeatures};
use wheelsync_library::{DownloadStatus, Library, Track};

/// One upcoming track as shown in the queue.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueItem {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub bpm: Option<f32>,
    pub key: Option<MusicalKey>,
    pub energy: Option<f32>,
    pub duration_s: f64,
    /// Why it was picked.
    pub why: String,
    /// Placed by the user (moved in the queue): kept when the queue is re-planned.
    pub pinned: bool,
}

impl QueueItem {
    pub fn label(&self) -> String {
        if self.artist.trim().is_empty() {
            self.title.clone()
        } else {
            format!("{} – {}", self.artist, self.title)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanRequest {
    pub id: u64,
    /// Track the plan continues from (what's playing, or the last queued track).
    pub seed_track: Option<i64>,
    /// Tempo the next track will be synced to, if known (else the seed's own tempo).
    pub seed_bpm: Option<f32>,
    /// Played, queued, skipped and on-deck tracks.
    pub exclude: Vec<i64>,
    pub count: usize,
    pub settings: AutoDjSettings,
    /// How far into the set the first planned track starts.
    pub elapsed_s: f64,
    /// The last tracks played (at most [`crate::conductor::HISTORY_RING`]), oldest first:
    /// their artists are avoided.
    pub recent: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanReply {
    pub id: u64,
    pub items: Vec<QueueItem>,
    /// Candidate pool size (0 = nothing playable in the chosen source).
    pub pool_size: usize,
    /// Fewer picks than asked although unplayed, unexcluded tracks remain: the limits
    /// (the tempo window, without tempo jumps) kept them out.
    pub limited: bool,
}

pub enum PlannerMsg {
    Plan(PlanRequest),
    /// Whether background feature measurement may run (Auto-DJ on or its panel open).
    /// Turned off, nothing more is decoded (a decode already running finishes).
    Active(bool),
}

/// Pause between background feature measurements.
const SCAN_INTERVAL: Duration = Duration::from_millis(400);
/// How long the pool read from the library stays fresh.
const POOL_TTL: Duration = Duration::from_secs(10);
/// Tracks read from a crate or the library at most.
const MAX_POOL: u32 = 50_000;

pub struct Planner {
    library: Arc<Mutex<Library>>,
    /// Stored features by track id (read with the pool).
    features: HashMap<i64, TrackFeatures>,
    pool: Vec<Track>,
    pool_source: Option<QueueSource>,
    pool_read: Option<std::time::Instant>,
    /// Tracks whose features couldn't be measured (not retried this session).
    unmeasurable: HashSet<i64>,
    active: bool,
    /// Background measurements made (for tests and logs).
    measured: usize,
}

impl Planner {
    pub fn new(library: Arc<Mutex<Library>>) -> Planner {
        Planner {
            library,
            features: HashMap::new(),
            pool: vec![],
            pool_source: None,
            pool_read: None,
            unmeasurable: HashSet::new(),
            active: false,
            measured: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn measured(&self) -> usize {
        self.measured
    }

    pub fn set_active(&mut self, active: bool) {
        if active != self.active {
            tracing::debug!(
                "Auto-DJ background analysis {}",
                if active { "on" } else { "off" }
            );
        }
        self.active = active;
    }

    /// Run until `rx` disconnects.
    pub fn run(mut self, rx: Receiver<PlannerMsg>, reply: Sender<PlanReply>) {
        loop {
            match rx.recv_timeout(SCAN_INTERVAL) {
                Ok(PlannerMsg::Plan(req)) => {
                    // Only the newest request matters.
                    let mut req = req;
                    while let Ok(m) = rx.try_recv() {
                        match m {
                            PlannerMsg::Plan(r) => req = r,
                            PlannerMsg::Active(a) => self.set_active(a),
                        }
                    }
                    if reply.send(self.plan(&req)).is_err() {
                        break;
                    }
                }
                Ok(PlannerMsg::Active(a)) => self.set_active(a),
                Err(RecvTimeoutError::Timeout) => self.idle(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn refresh_pool(&mut self, source: QueueSource) {
        let fresh = self.pool_source == Some(source)
            && self.pool_read.is_some_and(|t| t.elapsed() < POOL_TTL);
        if fresh {
            return;
        }
        let lib = self.library.lock().unwrap();
        let tracks = match source {
            QueueSource::Library => lib.list_tracks(0, MAX_POOL),
            QueueSource::Crate(id) => lib.playlist_tracks(id, 0, MAX_POOL).map(|(t, _)| t),
        };
        match lib.all_track_features() {
            Ok(f) => self.features = f,
            Err(e) => tracing::warn!("Auto-DJ: could not read track features: {e}"),
        }
        drop(lib);
        self.pool = match tracks {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("Auto-DJ: could not read the library: {e}");
                vec![]
            }
        };
        // Playable only: fully downloaded (crates can list tracks still downloading).
        self.pool
            .retain(|t| t.download_status == DownloadStatus::Complete);
        let mut seen = HashSet::new();
        self.pool.retain(|t| seen.insert(t.id)); // crates may repeat a track
        self.pool_source = Some(source);
        self.pool_read = Some(std::time::Instant::now());
    }

    /// The stored features of `t`, if computed on its current grid.
    fn current_features(&self, t: &Track) -> Option<&TrackFeatures> {
        let f = self.features.get(&t.id)?;
        let a = t.analysis?;
        f.matches_grid(a.bpm, a.beat_offset_s).then_some(f)
    }

    /// Candidates with pool-relative energy ranks (`None` = not measured yet).
    fn candidates(&self) -> Vec<Candidate> {
        let raw: Vec<Option<f32>> = self
            .pool
            .iter()
            .map(|t| self.current_features(t)?.energy.map(|e| e.energy))
            .collect();
        let measured: Vec<f32> = raw.iter().flatten().copied().collect();
        let ranks = energy::percentiles(&measured);
        let mut ranks = ranks.into_iter();
        self.pool
            .iter()
            .zip(raw)
            .map(|(t, e)| Candidate {
                id: t.id,
                title: t.title.clone(),
                artist: t.artist.clone(),
                bpm: t.analysis.and_then(|a| a.bpm).or(t.bpm),
                key: t.analysis.and_then(|a| a.key).or(t.key),
                energy: e.and_then(|_| ranks.next()),
                duration_s: t.duration_ms as f64 / 1000.0,
            })
            .collect()
    }

    pub fn plan(&mut self, req: &PlanRequest) -> PlanReply {
        self.refresh_pool(req.settings.source);
        let pool = self.candidates();
        let seed = req.seed_track.and_then(|id| {
            pool.iter().find(|c| c.id == id).cloned().or_else(|| {
                // The playing track may be outside the chosen crate.
                let t = self.library.lock().unwrap().get_track(id).ok().flatten()?;
                Some(Candidate {
                    id,
                    title: t.title,
                    artist: t.artist,
                    bpm: t.analysis.and_then(|a| a.bpm).or(t.bpm),
                    key: t.analysis.and_then(|a| a.key).or(t.key),
                    energy: None,
                    duration_s: t.duration_ms as f64 / 1000.0,
                })
            })
        });
        let seed = Seed {
            bpm: req.seed_bpm.or(seed.as_ref().and_then(|c| c.bpm)),
            key: seed.as_ref().and_then(|c| {
                let k = c.key?;
                let r = match (req.seed_bpm, c.bpm) {
                    (Some(t), Some(b)) => t / b,
                    _ => 1.0,
                };
                Some(select::pitched_key(k, r))
            }),
            energy: seed.as_ref().and_then(|c| c.energy),
        };
        let exclude: HashSet<i64> = req.exclude.iter().copied().collect();
        let recent_artists: Vec<String> = req
            .recent
            .iter()
            .filter_map(|id| match pool.iter().find(|c| c.id == *id) {
                Some(c) => Some(c.artist.clone()),
                None => Some(self.library.lock().unwrap().get_track(*id).ok()??.artist),
            })
            .collect();
        let planned = select::plan_chain(
            seed,
            &pool,
            &exclude,
            &req.settings,
            req.elapsed_s,
            req.count,
            &recent_artists,
        );
        let picked: HashSet<i64> = planned.iter().map(|p| p.candidate.id).collect();
        let limited = planned.len() < req.count
            && pool
                .iter()
                .any(|c| !exclude.contains(&c.id) && !picked.contains(&c.id));
        PlanReply {
            id: req.id,
            items: planned
                .into_iter()
                .map(|p| QueueItem {
                    id: p.candidate.id,
                    title: p.candidate.title,
                    artist: p.candidate.artist,
                    bpm: p.candidate.bpm,
                    key: p.candidate.key,
                    energy: p.candidate.energy,
                    duration_s: p.candidate.duration_s,
                    why: p.why,
                    pinned: false,
                })
                .collect(),
            pool_size: pool.len(),
            limited,
        }
    }

    /// Nothing to answer: backfill one track's features, only while active.
    pub fn idle(&mut self) {
        if self.active {
            self.measure_one();
        }
    }

    /// Compute the features of one pool track that is analysed but has none (or only
    /// ones computed on an older grid). Returns whether there was one.
    pub fn measure_one(&mut self) -> bool {
        let Some(t) = self.pool.iter().find(|t| {
            t.analysis.is_some()
                && self.current_features(t).is_none()
                && !self.unmeasurable.contains(&t.id)
        }) else {
            return false;
        };
        let (id, path, analysis) = (t.id, t.path.clone(), t.analysis.unwrap());
        self.measured += 1;
        match std::panic::catch_unwind(|| {
            wheelsync_audio::features::features_of_file(&path, &analysis)
        }) {
            Ok(Ok(f)) => {
                if let Err(e) = self.library.lock().unwrap().store_features(id, &f) {
                    tracing::warn!("Auto-DJ: could not store features of track {id}: {e}");
                }
                self.features.insert(id, f);
            }
            _ => {
                self.unmeasurable.insert(id);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use wheelsync_core::{TrackAnalysis, TrackSource};
    use wheelsync_library::NewTrack;

    fn add(lib: &Library, title: &str, bpm: f32, key: &str) -> i64 {
        let id = lib
            .add_track(&NewTrack {
                title: title.into(),
                artist: "A".into(),
                duration_ms: 240_000,
                bpm: Some(bpm),
                key: MusicalKey::parse_camelot(key),
                path: PathBuf::from(format!("/nonexistent/{title}.wav")),
                source: TrackSource::Local,
                source_id: None,
            })
            .unwrap();
        lib.update_analysis(
            id,
            &TrackAnalysis {
                bpm: Some(bpm),
                beat_offset_s: 0.0,
                key: MusicalKey::parse_camelot(key),
                start_offset_s: None,
            },
        )
        .unwrap();
        id
    }

    #[test]
    fn plans_from_library_and_crates_by_message() {
        let lib = Library::open_in_memory().unwrap();
        let now = add(&lib, "now", 124.0, "8A");
        let good = add(&lib, "good", 125.0, "9A");
        let clash = add(&lib, "clash", 124.0, "3B");
        let other = add(&lib, "other", 123.0, "8A");
        let crate_id = lib.create_playlist("Warm").unwrap();
        lib.add_to_playlist(crate_id, clash).unwrap();
        lib.add_to_playlist(crate_id, other).unwrap();
        lib.add_to_playlist(crate_id, other).unwrap();
        let library = Arc::new(Mutex::new(lib));

        let (tx, rx) = std::sync::mpsc::channel();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let planner = Planner::new(library);
        let thread = std::thread::spawn(move || planner.run(rx, reply_tx));
        let mut req = PlanRequest {
            id: 1,
            seed_track: Some(now),
            seed_bpm: None,
            exclude: vec![now],
            count: 2,
            settings: AutoDjSettings::default(),
            elapsed_s: 0.0,
            recent: vec![],
        };
        tx.send(PlannerMsg::Plan(req.clone())).unwrap();
        let r = reply_rx.recv().unwrap();
        assert_eq!(r.id, 1);
        let ids: Vec<i64> = r.items.iter().map(|i| i.id).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids[0] == other || ids[0] == good, "{ids:?}");
        assert!(
            !ids.contains(&clash),
            "harmonic options exist: {:?}",
            r.items
        );

        // From a crate: only its tracks, each once.
        req.id = 2;
        req.settings.source = QueueSource::Crate(crate_id);
        req.count = 5;
        tx.send(PlannerMsg::Plan(req)).unwrap();
        let r = reply_rx.recv().unwrap();
        let ids: Vec<i64> = r.items.iter().map(|i| i.id).collect();
        assert_eq!(ids, vec![other, clash]);
        assert!(r.items[1].why.contains("key clash"), "{}", r.items[1].why);
        assert_eq!(r.pool_size, 2);
        drop(tx);
        thread.join().unwrap();
    }

    #[test]
    fn background_measurement_runs_only_while_active() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        // A real file (a kick every beat at 120 BPM) analysed before features existed.
        let path = dir.path().join("kick.wav");
        let sr = 22_050u32;
        let samples: Vec<f32> = (0..sr as usize * 20)
            .flat_map(|i| {
                let t = (i % (sr as usize / 2)) as f32 / sr as f32;
                let v = 0.8 * (-t / 0.05).exp() * (std::f32::consts::TAU * 55.0 * t).sin();
                [v, v]
            })
            .collect();
        wheelsync_audio::decode::write_wav_pcm16(
            &path,
            &wheelsync_audio::AudioBuffer {
                sample_rate: sr,
                samples,
            },
        )
        .unwrap();
        let id = lib
            .add_track(&NewTrack {
                title: "kick".into(),
                artist: "A".into(),
                duration_ms: 20_000,
                bpm: Some(120.0),
                key: None,
                path,
                source: TrackSource::Local,
                source_id: None,
            })
            .unwrap();
        let analysis = TrackAnalysis {
            bpm: Some(120.0),
            beat_offset_s: 0.0,
            key: None,
            start_offset_s: Some(0.0),
        };
        lib.update_analysis(id, &analysis).unwrap();
        let library = Arc::new(Mutex::new(lib));
        let mut p = Planner::new(library.clone());
        let req = PlanRequest {
            id: 1,
            seed_track: None,
            seed_bpm: None,
            exclude: vec![],
            count: 1,
            settings: AutoDjSettings::default(),
            elapsed_s: 0.0,
            recent: vec![],
        };
        let r = p.plan(&req);
        assert_eq!(r.items[0].energy, None, "not measured yet");
        // Off (Auto-DJ off, panel closed): idle ticks decode nothing.
        assert!(!p.is_active());
        for _ in 0..5 {
            p.idle();
        }
        assert_eq!(p.measured(), 0);
        assert_eq!(library.lock().unwrap().track_features(id).unwrap(), None);
        // On: one track per idle tick, stored in the library, then nothing left to do.
        p.set_active(true);
        p.idle();
        assert_eq!(p.measured(), 1);
        let f = library.lock().unwrap().track_features(id).unwrap().unwrap();
        assert!(f.matches_grid(Some(120.0), 0.0) && f.energy.is_some());
        assert_eq!(f.meter.unwrap().beats_per_bar, 4);
        p.idle();
        assert_eq!(p.measured(), 1, "nothing left to measure");
        // Measured energy now ranks the track (a pool of one: the middle).
        assert_eq!(p.plan(&req).items[0].energy, Some(0.5));
        // Off again: stays off.
        p.set_active(false);
        p.idle();
        assert_eq!(p.measured(), 1);
    }
}
