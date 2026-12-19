//! Operations shared by the Link server and the desktop UI.

use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use thiserror::Error;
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
fn save_hot_cues(engine: &EngineHandle, library: &Mutex<Library>) {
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

/// Decode a library track and load it onto `deck` with its stored hot cues (blocking; call
/// from a worker thread). The first load analyses the beat grid and key and stores them;
/// later loads reuse them.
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
    let mut prepared = prepare_track(&track.path, track_id, &track.title, &track.artist, source)?;
    // Cues may have been edited (on the other deck, say) while we were decoding.
    save_hot_cues(engine, library);
    {
        let lib = library.lock().unwrap();
        if track.analysis.is_none() {
            lib.update_analysis(track.id, &prepared.meta.analysis())?;
        }
        prepared.hot_cues = lib.hot_cues(track.id)?;
    }
    let meta = prepared.meta.clone();
    if !engine.load(deck, prepared) {
        return Err(LoadError::Engine);
    }
    Ok(meta)
}
