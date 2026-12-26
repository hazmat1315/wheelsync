//! Feed of the **master** output from the audio thread to a recorder (Mix Coach practice
//! recordings), with the per-deck mixer state of every block alongside the audio.
//!
//! Same discipline as [`crate::cue_tap`]: the channel's storage is allocated when the tap
//! is created, the audio thread only `try_send`s a `Copy` block and never waits. A recorder
//! that falls behind loses blocks; [`MasterBlock::start_frame`] lets it see (and mark) the
//! gap instead of silently shortening the recording. The queue is much deeper than the cue
//! tap's because a recording must not drop audio when its writer thread hiccups on disk I/O.

use crate::engine::MAX_BLOCK;
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded};
use wheelsync_core::NUM_DECKS;

/// Blocks buffered per recorder: ≈ 2.7 s of 256-frame callbacks at 48 kHz (more with larger
/// blocks). Each block is ≈ 4.3 KB, so a tap reserves ≈ 4.4 MB while it exists.
pub const MASTER_QUEUE_BLOCKS: usize = 1024;

/// What one deck was doing during a block, as the mixer saw it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DeckFrame {
    /// Library track id, `None` when the deck is empty.
    pub track_id: Option<u64>,
    pub playing: bool,
    /// Playhead at the first frame of the block, seconds of track time.
    pub position_s: f64,
    /// Effective tempo multiplier (pitch fader).
    pub tempo_ratio: f32,
    /// Channel gain into the master bus: fader taper × crossfader side (0..=1).
    pub gain: f32,
    pub trim_db: f32,
    /// Low-band EQ gain, dB (−26 = kill).
    pub eq_low_db: f32,
    /// Peak |sample| this deck contributed to the master in the block (post fader).
    pub peak: f32,
}

/// One rendered master block (interleaved stereo, after master volume and the soft
/// clipper) plus the deck states it was rendered from.
#[derive(Clone, Copy)]
pub struct MasterBlock {
    /// Engine frame counter at the first frame of this block.
    pub start_frame: u64,
    frames: u16,
    data: [f32; MAX_BLOCK * 2],
    pub decks: [DeckFrame; NUM_DECKS],
}

impl MasterBlock {
    /// `samples`: interleaved stereo, at most [`MAX_BLOCK`] frames.
    pub fn new(start_frame: u64, samples: &[f32], decks: [DeckFrame; NUM_DECKS]) -> MasterBlock {
        let mut data = [0.0; MAX_BLOCK * 2];
        data[..samples.len()].copy_from_slice(samples);
        MasterBlock {
            start_frame,
            frames: (samples.len() / 2) as u16,
            data,
            decks,
        }
    }

    pub fn frames(&self) -> usize {
        self.frames as usize
    }

    pub fn samples(&self) -> &[f32] {
        &self.data[..self.frames as usize * 2]
    }
}

/// Audio-thread end.
pub struct MasterSender(Sender<MasterBlock>);

impl MasterSender {
    /// Returns false once the recorder is gone.
    pub(crate) fn push(
        &self,
        start_frame: u64,
        samples: &[f32],
        decks: [DeckFrame; NUM_DECKS],
    ) -> bool {
        !matches!(
            self.0
                .try_send(MasterBlock::new(start_frame, samples, decks)),
            Err(TrySendError::Disconnected(_))
        )
    }
}

/// Recorder end; drop it to stop.
pub struct MasterTap(Receiver<MasterBlock>);

/// The engine stopped, or had no room for another recorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasterTapClosed;

impl MasterTap {
    /// Next block, or `None` if nothing is ready. Never blocks.
    pub fn try_next(&self) -> Result<Option<MasterBlock>, MasterTapClosed> {
        match self.0.try_recv() {
            Ok(b) => Ok(Some(b)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(MasterTapClosed),
        }
    }
}

pub(crate) fn master_tap() -> (MasterSender, MasterTap) {
    let (tx, rx) = bounded(MASTER_QUEUE_BLOCKS);
    (MasterSender(tx), MasterTap(rx))
}
