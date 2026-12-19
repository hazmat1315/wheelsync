//! Feed of the headphone cue mix from the audio thread to a listener (the Link server's
//! cue stream).
//!
//! The audio thread copies each rendered block into a bounded channel whose storage is
//! allocated up front. It never waits: when a listener falls behind, blocks are dropped,
//! and [`CueBlock::start_frame`] lets the listener see the gap. Listeners must poll with
//! [`CueTap::try_next`]; a blocking receive would make the audio thread take the channel's
//! wake-up lock.

use crate::engine::MAX_BLOCK;
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded};

/// Blocks buffered per listener: ≈ 340 ms of 256-frame device callbacks at 48 kHz.
const QUEUE_BLOCKS: usize = 64;

/// One rendered block of the cue mix, interleaved stereo.
#[derive(Clone, Copy)]
pub struct CueBlock {
    /// Engine frame counter at the first frame of this block.
    pub start_frame: u64,
    frames: u16,
    data: [f32; MAX_BLOCK * 2],
}

impl CueBlock {
    /// `samples`: interleaved stereo, at most [`MAX_BLOCK`] frames.
    pub fn new(start_frame: u64, samples: &[f32]) -> CueBlock {
        let mut data = [0.0; MAX_BLOCK * 2];
        data[..samples.len()].copy_from_slice(samples);
        CueBlock {
            start_frame,
            frames: (samples.len() / 2) as u16,
            data,
        }
    }

    pub fn samples(&self) -> &[f32] {
        &self.data[..self.frames as usize * 2]
    }
}

/// Audio-thread end.
pub struct CueSender(Sender<CueBlock>);

impl CueSender {
    /// Returns false once the listener is gone.
    pub(crate) fn push(&self, start_frame: u64, samples: &[f32]) -> bool {
        !matches!(
            self.0.try_send(CueBlock::new(start_frame, samples)),
            Err(TrySendError::Disconnected(_))
        )
    }
}

/// Listener end; drop it to stop.
pub struct CueTap(Receiver<CueBlock>);

/// The engine stopped, or had no room for another listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapClosed;

impl CueTap {
    /// Next block, or `None` if nothing is ready. Never blocks.
    pub fn try_next(&self) -> Result<Option<CueBlock>, TapClosed> {
        match self.0.try_recv() {
            Ok(b) => Ok(Some(b)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(TapClosed),
        }
    }
}

pub(crate) fn cue_tap() -> (CueSender, CueTap) {
    let (tx, rx) = bounded(QUEUE_BLOCKS);
    (CueSender(tx), CueTap(rx))
}
