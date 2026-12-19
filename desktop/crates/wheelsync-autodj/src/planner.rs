//! The planner thread: reads candidate tracks from the library, ranks their energy, runs
//! the selection engine and answers [`PlanRequest`]s by message. It never touches the
//! engine. While idle it measures the energy of tracks it hasn't measured yet (one at a
//! time), so energy-aware picks get better the longer Auto-DJ has been in use.

use crate::energy::{self, EnergyCache};
use crate::select::{self, Candidate, Seed};
use crate::settings::{AutoDjSettings, QueueSource};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wheelsync_core::MusicalKey;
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanReply {
    pub id: u64,
    pub items: Vec<QueueItem>,
    /// Candidate pool size (0 = nothing playable in the chosen source).
    pub pool_size: usize,
}

pub enum PlannerMsg {
    Plan(PlanRequest),
    /// Energy measured from a deck's waveform (free: the deck already analysed it).
    Observed {
        track_id: i64,
        energy: f32,
    },
}

/// Pause between background energy measurements.
const SCAN_INTERVAL: Duration = Duration::from_millis(400);
/// How long the pool read from the library stays fresh.
const POOL_TTL: Duration = Duration::from_secs(10);
/// Tracks read from a crate or the library at most.
const MAX_POOL: u32 = 50_000;

pub struct Planner {
    library: Arc<Mutex<Library>>,
    cache: EnergyCache,
    pool: Vec<Track>,
    pool_source: Option<QueueSource>,
    pool_read: Option<std::time::Instant>,
    /// Tracks whose energy couldn't be measured (not retried this session).
    unmeasurable: HashSet<i64>,
}

impl Planner {
    pub fn new(library: Arc<Mutex<Library>>, cache_file: Option<PathBuf>) -> Planner {
        Planner {
            library,
            cache: EnergyCache::load(cache_file),
            pool: vec![],
            pool_source: None,
            pool_read: None,
            unmeasurable: HashSet::new(),
        }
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
                            PlannerMsg::Observed { track_id, energy } => {
                                self.cache.insert(track_id, energy)
                            }
                        }
                    }
                    if reply.send(self.plan(&req)).is_err() {
                        break;
                    }
                }
                Ok(PlannerMsg::Observed { track_id, energy }) => {
                    self.cache.insert(track_id, energy)
                }
                Err(RecvTimeoutError::Timeout) => self.measure_one(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.cache.save();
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

    /// Candidates with pool-relative energy ranks.
    fn candidates(&self) -> Vec<Candidate> {
        let mut sorted_measured: Vec<f32> = self
            .pool
            .iter()
            .filter_map(|t| self.cache.get(t.id))
            .collect();
        sorted_measured.sort_by(f32::total_cmp);
        // Unmeasured tracks: tempo percentile within the pool as a stand-in.
        let bpms: Vec<f32> = self.pool.iter().filter_map(|t| t.bpm).collect();
        let mut sorted_bpm = bpms.clone();
        sorted_bpm.sort_by(f32::total_cmp);
        let rank_in = |sorted: &[f32], v: f32| {
            if sorted.len() <= 1 {
                0.5
            } else {
                sorted.partition_point(|x| *x < v) as f32 / (sorted.len() - 1) as f32
            }
        };
        self.pool
            .iter()
            .map(|t| {
                let energy = match self.cache.get(t.id) {
                    Some(e) => Some(rank_in(&sorted_measured, e)),
                    None => t.bpm.map(|b| rank_in(&sorted_bpm, b)),
                };
                Candidate {
                    id: t.id,
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    bpm: t.analysis.and_then(|a| a.bpm).or(t.bpm),
                    key: t.analysis.and_then(|a| a.key).or(t.key),
                    energy,
                    duration_s: t.duration_ms as f64 / 1000.0,
                }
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
        let planned = select::plan_chain(
            seed,
            &pool,
            &exclude,
            &req.settings,
            req.elapsed_s,
            req.count,
        );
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
        }
    }

    /// Measure the energy of one pool track that hasn't been measured.
    fn measure_one(&mut self) {
        let Some(t) = self
            .pool
            .iter()
            .find(|t| !self.cache.contains(t.id) && !self.unmeasurable.contains(&t.id))
        else {
            self.cache.save();
            return;
        };
        let (id, path) = (t.id, t.path.clone());
        match std::panic::catch_unwind(|| energy::measure_file(&path)) {
            Ok(Some(e)) => self.cache.insert(id, e),
            _ => {
                self.unmeasurable.insert(id);
            }
        }
        if self.cache.len().is_multiple_of(20) {
            self.cache.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let planner = Planner::new(library, None);
        let thread = std::thread::spawn(move || planner.run(rx, reply_tx));
        let mut req = PlanRequest {
            id: 1,
            seed_track: Some(now),
            seed_bpm: None,
            exclude: vec![now],
            count: 2,
            settings: AutoDjSettings::default(),
            elapsed_s: 0.0,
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
}
