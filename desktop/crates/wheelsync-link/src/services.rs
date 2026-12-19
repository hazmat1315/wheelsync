//! Operations shared by the Link server and the desktop UI.

use std::panic::catch_unwind;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use thiserror::Error;
use wheelsync_audio::features::{self, analyse_file_with_features};
use wheelsync_audio::{AnalysisSource, DecodeError, EngineHandle, TrackMeta, prepare_track};
use wheelsync_core::DeckId;
use wheelsync_library::{Library, LibraryError};

#[derive(Debug, Error)]
pub enum LoadError {
    #[error("track {0} not found")]
    NotFound(u64),
    #[error(transparent)]
    Library(#[from] LibraryError),
    #[error("could not decode track: {0}")]
    Decode(#[from] DecodeError),
    #[error("audio engine is not running")]
    Engine,
}

/// Write hot cues edited on the decks to the library.
pub(crate) fn save_hot_cues(engine: &EngineHandle, library: &Mutex<Library>) {
    if !engine.has_hot_cue_changes() {
        return;
    }
    // Take the edits under the library lock: whoever locks it next sees them stored.
    let lib = library.lock().unwrap();
    while let Some(c) = engine.next_hot_cue_change() {
        match lib.set_hot_cue(c.track_id as i64, c.index, c.position_s) {
            Ok(()) | Err(LibraryError::NotFound) => {} // track deleted while on a deck
            Err(e) => tracing::warn!("could not save hot cue {}: {e}", c.index + 1),
        }
    }
}

/// Background thread that keeps the library's hot cues up to date with the decks, whoever
/// edits them (desktop UI or a controller). Dropping it saves what is left.
pub struct HotCueSaver {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl HotCueSaver {
    const INTERVAL: Duration = Duration::from_millis(100);

    pub fn start(engine: EngineHandle, library: Arc<Mutex<Library>>) -> HotCueSaver {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("wheelsync-hot-cues".into())
            .spawn(move || {
                loop {
                    let timeout = stopped.recv_timeout(Self::INTERVAL);
                    save_hot_cues(&engine, &library);
                    if timeout != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                }
            })
            .expect("spawn hot cue saver thread");
        HotCueSaver {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for HotCueSaver {
    fn drop(&mut self) {
        self.stop = None; // disconnects the channel, which ends the thread
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Background thread that finds the beat grid and key of imported tracks, one at a time and
/// newest first. The library itself is the queue (tracks with a pending analysis), so every
/// kind of import is covered and work that was cut short resumes at the next start.
///
/// Dropping it stops the thread after the current track, without waiting for it.
pub struct AnalysisQueue {
    _stop: mpsc::Sender<()>,
}

impl AnalysisQueue {
    /// How often to look for new imports when there is nothing to do.
    const INTERVAL: Duration = Duration::from_millis(500);

    pub fn start(library: Arc<Mutex<Library>>) -> AnalysisQueue {
        let (stop, stopped) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("wheelsync-analysis".into())
            .spawn(move || {
                loop {
                    let wait = match analyse_next(&library) {
                        Ok(true) => Duration::ZERO,
                        Ok(false) => Self::INTERVAL,
                        Err(e) => {
                            tracing::warn!("background analysis: {e}");
                            Self::INTERVAL
                        }
                    };
                    if stopped.recv_timeout(wait) != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                }
            })
            .expect("spawn analysis thread");
        AnalysisQueue { _stop: stop }
    }
}

/// Analyse one pending track and store the result. `false` if none is pending.
fn analyse_next(library: &Mutex<Library>) -> Result<bool, LibraryError> {
    let Some(track) = library.lock().unwrap().next_pending_analysis()? else {
        return Ok(false);
    };
    // The library stays unlocked while this runs. A decoder panic on a broken file must not
    // end the queue.
    // One decode gives the grid, key and the Auto-DJ features (meter, energy).
    let result = catch_unwind(|| analyse_file_with_features(&track.path, track.bpm, track.key));
    let lib = library.lock().unwrap();
    if lib.get_track(track.id)?.as_ref() != Some(&track) {
        // Deleted, edited or analysed by a deck load meanwhile. If it is still pending, it
        // comes up again.
        return Ok(true);
    }
    let reason = match result {
        Ok(Ok((analysis, feats))) => match lib.update_analysis(track.id, &analysis) {
            Err(LibraryError::Invalid(e)) => e.to_owned(),
            Ok(()) => {
                if let Err(e) = lib.store_features(track.id, &feats) {
                    tracing::warn!("could not store features of {}: {e}", track.path.display());
                }
                return Ok(true);
            }
            stored => return stored.map(|()| true),
        },
        Ok(Err(e)) => e.to_string(),
        Err(_) => "the decoder crashed".to_owned(),
    };
    tracing::warn!("could not analyse {}: {reason}", track.path.display());
    lib.mark_analysis_failed(track.id)?;
    Ok(true)
}

/// Decode a library track and load it onto `deck` with its stored hot cues (blocking; call
/// from a worker thread). Uses the stored beat grid and key; a track that [`AnalysisQueue`]
/// hasn't reached yet is analysed here and the result stored.
pub fn load_library_track(
    engine: &EngineHandle,
    library: &Mutex<Library>,
    deck: DeckId,
    track_id: u64,
) -> Result<Arc<TrackMeta>, LoadError> {
    let track = library
        .lock()
        .unwrap()
        .get_track(track_id as i64)?
        .ok_or(LoadError::NotFound(track_id))?;
    let source = track.analysis.map_or(
        AnalysisSource::Detect {
            bpm: track.bpm,
            key: track.key,
        },
        AnalysisSource::Stored,
    );
    let stored_features = library.lock().unwrap().track_features(track.id)?;
    let mut prepared = prepare_track(&track.path, track_id, &track.title, &track.artist, source)?;
    // Meter / energy for the Auto-DJ, if missing or computed on another grid: the audio is
    // decoded already, so this is the cheap moment (lazy backfill).
    let analysis = prepared.meta.analysis();
    let new_features = stored_features
        .is_none_or(|f| !f.matches_grid(analysis.bpm, analysis.beat_offset_s))
        .then(|| features::compute(&prepared.audio, &analysis));
    // Cues may have been edited (on the other deck, say) while we were decoding.
    save_hot_cues(engine, library);
    {
        let lib = library.lock().unwrap();
        if let Some(f) = &new_features
            && let Err(e) = lib.store_features(track.id, f)
        {
            tracing::warn!("could not store features of track {}: {e}", track.id);
        }
        match track.analysis {
            None => lib.update_analysis(track.id, &prepared.meta.analysis())?,
            // Analysed before start offsets existed (or the grid was edited since): keep
            // the start computed from the stored grid during preparation.
            Some(a) if a.start_offset_s.is_none() => {
                lib.fill_start_offset(track.id, &prepared.meta.analysis())?;
            }
            Some(_) => {}
        }
        prepared.hot_cues = lib.hot_cues(track.id)?;
    }
    let meta = prepared.meta.clone();
    if !engine.load(deck, prepared) {
        return Err(LoadError::Engine);
    }
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use wheelsync_audio::AudioBuffer;
    use wheelsync_audio::decode::write_wav_pcm16;
    use wheelsync_core::{TrackAnalysis, TrackSource};
    use wheelsync_library::{AnalysisStatus, NewTrack, Track};

    /// Two seconds of silence: decodes fine, has no beat and no key.
    fn silence(dir: &Path) -> PathBuf {
        let path = dir.join("silence.wav");
        let audio = AudioBuffer {
            sample_rate: 44_100,
            samples: vec![0.0; 2 * 2 * 44_100],
        };
        write_wav_pcm16(&path, &audio).unwrap();
        path
    }

    fn add(library: &Mutex<Library>, path: PathBuf, bpm: Option<f32>) -> i64 {
        let new = NewTrack {
            title: "T".into(),
            artist: String::new(),
            duration_ms: 0,
            bpm,
            key: None,
            path,
            source: TrackSource::Local,
            source_id: None,
        };
        library.lock().unwrap().add_track(&new).unwrap()
    }

    fn get(library: &Mutex<Library>, id: i64) -> Track {
        library.lock().unwrap().get_track(id).unwrap().unwrap()
    }

    #[test]
    fn analysis_queue_survives_bad_files_and_keeps_known_values() {
        let dir = tempfile::tempdir().unwrap();
        let library = Mutex::new(Library::open_in_memory().unwrap());
        assert!(!analyse_next(&library).unwrap(), "nothing to do");
        let good = add(&library, silence(dir.path()), Some(100.0));
        let garbage = dir.path().join("garbage.m4a");
        std::fs::write(&garbage, b"not audio").unwrap();
        let garbage = add(&library, garbage, Some(90.0));
        let missing = add(&library, dir.path().join("missing.wav"), None);

        for _ in 0..3 {
            assert!(analyse_next(&library).unwrap());
        }
        assert!(!analyse_next(&library).unwrap(), "failures are not retried");
        for id in [garbage, missing] {
            assert_eq!(get(&library, id).analysis_status, AnalysisStatus::Failed);
        }
        assert_eq!(get(&library, garbage).bpm, Some(90.0));
        let good = get(&library, good);
        assert_eq!(good.analysis_status, AnalysisStatus::Done);
        assert_eq!((good.bpm, good.key), (Some(100.0), None));
        // The same decode stored the Auto-DJ features, on the stored grid (silence: no
        // energy, and a meter only from the grid).
        let f = library
            .lock()
            .unwrap()
            .track_features(good.id)
            .unwrap()
            .unwrap();
        let a = good.analysis.unwrap();
        assert!(f.matches_grid(a.bpm, a.beat_offset_s));
        assert_eq!(f.energy, None);
    }

    #[test]
    fn analysis_queue_leaves_finished_tracks_alone() {
        let dir = tempfile::tempdir().unwrap();
        let library = Mutex::new(Library::open_in_memory().unwrap());
        let id = add(&library, silence(dir.path()), None);
        let edited = TrackAnalysis {
            bpm: Some(93.0),
            beat_offset_s: 0.5,
            key: None,
            start_offset_s: None,
        };
        library
            .lock()
            .unwrap()
            .update_analysis(id, &edited)
            .unwrap();
        assert!(!analyse_next(&library).unwrap());
        assert_eq!(get(&library, id).analysis, Some(edited));
    }

    /// `lead_s` of silence, then a kick every half second (120 BPM) until `seconds`.
    fn late_start(dir: &Path, lead_s: f64, seconds: f64) -> PathBuf {
        let sr = 44_100usize;
        let mut samples = vec![0.0f32; (seconds * sr as f64) as usize * 2];
        let mut t = lead_s;
        while t < seconds {
            let start = (t * sr as f64) as usize;
            for i in 0..sr / 20 {
                let Some(f) = samples.get_mut((start + i) * 2..(start + i) * 2 + 2) else {
                    break;
                };
                let env = (-(i as f32) / (sr as f32 * 0.01)).exp();
                let v =
                    0.8 * env * (2.0 * std::f32::consts::PI * 60.0 * i as f32 / sr as f32).sin();
                f.fill(v);
            }
            t += 0.5;
        }
        let path = dir.join("late.wav");
        write_wav_pcm16(
            &path,
            &AudioBuffer {
                sample_rate: sr as u32,
                samples,
            },
        )
        .unwrap();
        path
    }

    #[test]
    fn loading_a_pre_v5_track_computes_and_stores_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let library = Mutex::new(Library::open_in_memory().unwrap());
        let id = add(&library, late_start(dir.path(), 3.0, 12.0), None);
        // Analysed before start offsets existed: grid known (lines at 0.25 + k·0.5, so the
        // kick at 3.0 s is between lines and the start must snap to 3.25), start unknown.
        let legacy = TrackAnalysis {
            bpm: Some(120.0),
            beat_offset_s: 0.25,
            key: None,
            start_offset_s: None,
        };
        library
            .lock()
            .unwrap()
            .update_analysis(id, &legacy)
            .unwrap();
        let (mut engine, handle) = wheelsync_audio::Engine::new(44_100);
        let meta = load_library_track(&handle, &library, DeckId::A, id as u64).unwrap();
        assert!(
            (meta.start_offset_s - 3.25).abs() < 1e-9,
            "{}",
            meta.start_offset_s
        );
        let stored = get(&library, id).analysis.unwrap();
        assert_eq!(stored.start_offset_s, Some(meta.start_offset_s));
        assert_eq!((stored.bpm, stored.beat_offset_s), (Some(120.0), 0.25));
        // Features were backfilled on load, on the stored grid, with bar 1 on a grid line.
        let f = library.lock().unwrap().track_features(id).unwrap().unwrap();
        assert!(f.matches_grid(Some(120.0), 0.25));
        let m = f.meter.unwrap();
        assert_eq!(m.beats_per_bar, 4);
        assert!((((m.downbeat_offset_s - 0.25) / 0.5).fract()).abs() < 1e-9);
        assert!(f.energy.is_some());
        // A grid edit makes them stale: the next load recomputes them on the new grid.
        let edited = TrackAnalysis {
            beat_offset_s: 0.0,
            ..stored
        };
        library
            .lock()
            .unwrap()
            .update_analysis(id, &edited)
            .unwrap();
        load_library_track(&handle, &library, DeckId::A, id as u64).unwrap();
        let f = library.lock().unwrap().track_features(id).unwrap().unwrap();
        assert!(f.matches_grid(Some(120.0), 0.0));

        // The deck is parked on the start; JumpToStart returns to it, Seek 0 still reaches 0.
        let pos = |engine: &mut wheelsync_audio::Engine| {
            engine.render(&mut [0.0; 128]);
            handle.snapshot().decks[DeckId::A.index()].position_s
        };
        assert!((pos(&mut engine) - 3.25).abs() < 1e-4);
        handle.control(wheelsync_core::ControlEvent::Seek {
            deck: DeckId::A,
            position_s: 0.0,
        });
        assert_eq!(pos(&mut engine), 0.0);
        handle.control(wheelsync_core::ControlEvent::Transport {
            deck: DeckId::A,
            action: wheelsync_core::TransportAction::JumpToStart,
        });
        assert!((pos(&mut engine) - 3.25).abs() < 1e-4);

        // Never analysed at all: the load analyses and stores the start with the grid.
        let other = dir.path().join("other.wav");
        std::fs::copy(late_start(dir.path(), 2.0, 12.0), &other).unwrap();
        let other = add(&library, other, None);
        let meta = load_library_track(&handle, &library, DeckId::B, other as u64).unwrap();
        assert!(
            (meta.start_offset_s - 2.0).abs() < 0.015,
            "{}",
            meta.start_offset_s
        );
        let stored = get(&library, other).analysis.unwrap();
        assert_eq!(stored.start_offset_s, Some(meta.start_offset_s));
    }
}
