//! Operations shared by the Link server and the desktop UI.

use std::sync::{Arc, Mutex};
use thiserror::Error;
use wheelsync_audio::{DecodeError, EngineHandle, TrackMeta, prepare_track};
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

/// Decode + analyse a library track and load it onto `deck` (blocking; call from a
/// worker thread). Stores a newly detected BPM back into the library.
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
    let prepared = prepare_track(
        &track.path,
        track_id,
        &track.title,
        &track.artist,
        track.bpm,
        track.key,
    )?;
    if track.bpm.is_none()
        && let Some(bpm) = prepared.meta.bpm
    {
        library
            .lock()
            .unwrap()
            .update_analysis(track.id, Some(bpm), track.key)?;
    }
    let meta = prepared.meta.clone();
    if !engine.load(deck, prepared) {
        return Err(LoadError::Engine);
    }
    Ok(meta)
}
