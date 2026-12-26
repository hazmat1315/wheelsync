//! Live practice recording: a worker thread drains the engine's master tap into
//! `mix.wav` + timeline, copies the control-event log (human vs Auto-DJ) and notes every
//! track that gets loaded. Nothing here runs on the audio thread.

use crate::session::{Session, SessionError, TrackRef};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;
use wheelsync_audio::output::{BitDepth, RecordingTap};
use wheelsync_audio::{EngineHandle, LoggedEvent};
use wheelsync_core::{DeckId, TrackFeatures};

/// Shortest session worth analysing, seconds (Phase 0: 2 min).
pub const MIN_SESSION_S: f64 = 120.0;
const POLL: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecorderOptions {
    pub bits: BitDepth,
    /// Stop by itself after this long.
    pub max_seconds: f64,
}

/// Stored features (meter) of a track, for bar/phrase counting.
pub type FeatureLookup = Box<dyn Fn(u64) -> Option<TrackFeatures> + Send>;

pub struct Recorder {
    thread: Option<JoinHandle<Result<Session, SessionError>>>,
    stop: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
    sample_rate: u32,
    dir: PathBuf,
}

/// A fresh directory under `root` for a session (`session-<unix seconds>[-n]`).
pub fn new_session_dir(root: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base = root.join(format!("session-{secs}"));
    let mut dir = base.clone();
    let mut n = 2;
    while dir.exists() {
        dir = PathBuf::from(format!("{}-{n}", base.display()));
        n += 1;
    }
    dir
}

impl Recorder {
    /// Start recording into `dir` (created). Fails if the engine has no room for a
    /// recorder or the file can't be created.
    pub fn start(
        engine: EngineHandle,
        dir: PathBuf,
        opts: RecorderOptions,
        features: FeatureLookup,
    ) -> Result<Recorder, SessionError> {
        let tap = engine.tap_master().ok_or_else(|| {
            SessionError::Io(std::io::Error::other("audio engine is busy; try again"))
        })?;
        let sr = engine.sample_rate();
        let max_frames = (opts.max_seconds.max(1.0) * sr as f64) as u64;
        std::fs::create_dir_all(&dir)?;
        let mut rec = RecordingTap::new(
            tap,
            &dir.join(crate::session::WAV_FILE),
            sr,
            opts.bits,
            Some(max_frames),
        )?;
        let log = engine.log_events();
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let (stop2, frames2, done2, dir2) =
            (stop.clone(), frames.clone(), done.clone(), dir.clone());
        let thread = std::thread::Builder::new()
            .name("wheelsync-coach-rec".into())
            .spawn(move || {
                let mut events: Vec<LoggedEvent> = Vec::new();
                let mut tracks: Vec<TrackRef> = Vec::new();
                let mut polls = 0u32;
                let note_tracks = |tracks: &mut Vec<TrackRef>| {
                    for d in DeckId::ALL {
                        if let Some(m) = engine.track_meta(d)
                            && !tracks.iter().any(|t| t.track_id == m.track_id)
                        {
                            tracks.push(TrackRef::from_meta(&m, features(m.track_id).as_ref()));
                        }
                    }
                };
                note_tracks(&mut tracks);
                while !stop2.load(Ordering::Relaxed) {
                    rec.drain();
                    frames2.store(rec.frames(), Ordering::Relaxed);
                    events.extend(log.try_iter());
                    polls += 1;
                    if polls.is_multiple_of(20) {
                        note_tracks(&mut tracks);
                    }
                    if rec.is_done() {
                        done2.store(true, Ordering::Relaxed);
                        break;
                    }
                    std::thread::sleep(POLL);
                }
                engine.stop_event_log();
                events.extend(log.try_iter());
                note_tracks(&mut tracks);
                let recording = rec.finish()?;
                let session = Session::from_recording(&dir2, recording, tracks, &events);
                session.save()?;
                Ok(session)
            })
            .map_err(SessionError::Io)?;
        Ok(Recorder {
            thread: Some(thread),
            stop,
            frames,
            done,
            sample_rate: sr,
            dir,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn elapsed_s(&self) -> f64 {
        self.frames.load(Ordering::Relaxed) as f64 / self.sample_rate.max(1) as f64
    }

    /// The length limit was reached and recording has stopped by itself; call
    /// [`Recorder::stop`] to collect the session.
    pub fn finished_by_itself(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }

    /// Stop and return the saved session.
    pub fn stop(mut self) -> Result<Session, SessionError> {
        self.stop.store(true, Ordering::Relaxed);
        match self.thread.take().map(|t| t.join()) {
            Some(Ok(r)) => r,
            _ => Err(SessionError::Io(std::io::Error::other(
                "recorder thread panicked",
            ))),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit;
    use wheelsync_audio::output::NullOutput;
    use wheelsync_core::{ControlEvent, TransportAction};

    #[test]
    fn records_live_from_a_running_engine_with_events_and_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, h) = wheelsync_audio::Engine::new(testkit::SR);
        let out = NullOutput::start(engine, 256);
        h.load(
            DeckId::A,
            testkit::synth_track(5, "Five", &testkit::Synth::new(124.0, 10.0)),
        );
        let session_dir = new_session_dir(dir.path());
        let rec = Recorder::start(
            h.clone(),
            session_dir.clone(),
            RecorderOptions {
                bits: BitDepth::Pcm16,
                max_seconds: 60.0,
            },
            Box::new(|_| None),
        )
        .unwrap();
        h.control(ControlEvent::Transport {
            deck: DeckId::A,
            action: TransportAction::Play,
        });
        std::thread::sleep(Duration::from_millis(300));
        h.control_automation(ControlEvent::Crossfader { position: 0.2 });
        std::thread::sleep(Duration::from_millis(200));
        assert!(rec.elapsed_s() > 0.2, "{}", rec.elapsed_s());
        assert!(!rec.finished_by_itself());
        let s = rec.stop().unwrap();
        drop(out);
        assert!(s.duration_s > 0.3 && s.duration_s < 5.0, "{}", s.duration_s);
        assert_eq!(s.tracks.len(), 1);
        assert_eq!(s.tracks[0].title, "Five");
        let kinds: Vec<(&str, bool)> = s
            .events
            .iter()
            .map(|e| (e.kind.as_str(), e.human))
            .collect();
        assert!(kinds.contains(&("transport", true)), "{kinds:?}");
        assert!(kinds.contains(&("crossfader", false)), "{kinds:?}");
        assert!(s.timeline.iter().any(|f| f.decks[0].playing));
        // Saved and loadable.
        assert_eq!(Session::load(&session_dir).unwrap(), s);
        assert!(session_dir.join("mix.wav").is_file());
        // A second dir from the same second gets a suffix.
        std::fs::create_dir_all(new_session_dir(dir.path())).unwrap();
        let again = new_session_dir(dir.path());
        assert_ne!(again, session_dir);
    }

    #[test]
    fn stops_by_itself_at_the_length_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, h) = wheelsync_audio::Engine::new(testkit::SR);
        let out = NullOutput::start(engine, 256);
        let rec = Recorder::start(
            h,
            dir.path().join("s"),
            RecorderOptions {
                bits: BitDepth::Pcm16,
                max_seconds: 1.0,
            },
            Box::new(|_| None),
        )
        .unwrap();
        let t = std::time::Instant::now();
        while !rec.finished_by_itself() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rec.finished_by_itself());
        let s = rec.stop().unwrap();
        drop(out);
        assert!(s.reached_limit);
        assert!((s.duration_s - 1.0).abs() < 1e-9, "{}", s.duration_s);
    }
}
