//! Headphone cue stream (PROTOCOL.md §10): cuts the engine's cue mix into `CueAudio`
//! packets of signed 16-bit little-endian PCM.

use std::time::Duration;
use wheelsync_audio::{CueBlock, CueTap, TapClosed};
use wheelsync_core::protocol::{CueCodec, CueStreamConfig, Message};

/// How often a session collects rendered audio. One device block is about 5 ms.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// 10 ms at 48 kHz.
pub(crate) const FRAMES_PER_PACKET: usize = 480;

/// Did the client ask for PCM, or say it can take it?
pub(crate) fn pcm_acceptable(codec: CueCodec, accept_codecs: u8) -> bool {
    codec == CueCodec::PcmS16 || accept_codecs & CueCodec::PcmS16.accept_bit() != 0
}

/// Packs blocks of stereo float audio into fixed-size PCM packets.
struct Packetizer {
    stream_id: u32,
    channels: u8,
    seq: u32,
    /// Engine frame counter at the start of the stream.
    origin: Option<u64>,
    /// Engine frame expected next.
    next_frame: u64,
    /// Bytes of the packet being filled.
    pending: Vec<u8>,
}

impl Packetizer {
    fn frame_bytes(&self) -> usize {
        self.channels as usize * 2
    }

    fn push(&mut self, block: &CueBlock, out: &mut Vec<Message>) {
        let origin = *self.origin.get_or_insert_with(|| {
            self.next_frame = block.start_frame;
            block.start_frame
        });
        if block.start_frame != self.next_frame {
            // Blocks were dropped because the client is too slow. Throw the partial packet
            // away and skip `seq` so the client conceals roughly the missing time; `pts`
            // stays exact.
            let partial = (self.pending.len() / self.frame_bytes()) as u64;
            let lost = block.start_frame - self.next_frame + partial;
            let skipped = (lost / FRAMES_PER_PACKET as u64).max(1);
            self.seq = self.seq.wrapping_add(skipped as u32);
            self.pending.clear();
            self.next_frame = block.start_frame;
        }
        let packet_bytes = FRAMES_PER_PACKET * self.frame_bytes();
        let to_i16 = |x: f32| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        for f in block.samples().as_chunks::<2>().0 {
            if self.channels == 1 {
                let mono = to_i16(0.5 * (f[0] + f[1]));
                self.pending.extend_from_slice(&mono.to_le_bytes());
            } else {
                self.pending.extend_from_slice(&to_i16(f[0]).to_le_bytes());
                self.pending.extend_from_slice(&to_i16(f[1]).to_le_bytes());
            }
            self.next_frame += 1;
            if self.pending.len() == packet_bytes {
                let payload =
                    std::mem::replace(&mut self.pending, Vec::with_capacity(packet_bytes));
                out.push(Message::CueAudio {
                    stream_id: self.stream_id,
                    seq: self.seq,
                    pts_samples: self.next_frame - origin - FRAMES_PER_PACKET as u64,
                    payload,
                });
                self.seq = self.seq.wrapping_add(1);
            }
        }
    }
}

/// A running stream of one session. Dropping it stops the engine's feed.
pub(crate) struct CueStream {
    tap: CueTap,
    sample_rate: u32,
    packetizer: Packetizer,
}

impl CueStream {
    /// `sample_rate` is the engine's; the stream is never resampled (the config tells the
    /// client the rate). `requested_channels` other than 1 gives stereo.
    pub fn new(stream_id: u32, tap: CueTap, sample_rate: u32, requested_channels: u8) -> Self {
        CueStream {
            tap,
            sample_rate,
            packetizer: Packetizer {
                stream_id,
                channels: if requested_channels == 1 { 1 } else { 2 },
                seq: 0,
                origin: None,
                next_frame: 0,
                pending: Vec::new(),
            },
        }
    }

    pub fn config(&self) -> CueStreamConfig {
        let channels = self.packetizer.channels;
        let kbps = self.sample_rate as u64 * channels as u64 * 16 / 1000;
        CueStreamConfig {
            accepted: true,
            stream_id: self.packetizer.stream_id,
            codec: CueCodec::PcmS16,
            sample_rate: self.sample_rate,
            channels,
            bitrate_kbps: kbps.min(u16::MAX as u64) as u16,
            frames_per_packet: FRAMES_PER_PACKET as u16,
            codec_config: vec![],
            reason: String::new(),
        }
    }

    /// Append the packets completed since the last call.
    pub fn poll(&mut self, out: &mut Vec<Message>) -> Result<(), TapClosed> {
        while let Some(block) = self.tap.try_next()? {
            self.packetizer.push(&block, out);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packetizer(channels: u8) -> Packetizer {
        Packetizer {
            stream_id: 7,
            channels,
            seq: 0,
            origin: None,
            next_frame: 0,
            pending: vec![],
        }
    }

    /// (seq, pts, payload) of every packet.
    fn push(p: &mut Packetizer, start: u64, samples: &[f32]) -> Vec<(u32, u64, Vec<u8>)> {
        let mut out = vec![];
        p.push(&CueBlock::new(start, samples), &mut out);
        out.into_iter()
            .map(|m| match m {
                Message::CueAudio {
                    stream_id: 7,
                    seq,
                    pts_samples,
                    payload,
                } => (seq, pts_samples, payload),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn packs_little_endian_stereo_and_mono() {
        let block = [0.5, -1.0].repeat(480);
        let got = push(&mut packetizer(2), 1000, &block);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].0, got[0].1, got[0].2.len()), (0, 0, 480 * 4));
        // 0.5 → 16384 = 0x4000, −1.0 → −32767 = 0x8001.
        assert_eq!(got[0].2[..4], [0x00, 0x40, 0x01, 0x80]);

        let got = push(&mut packetizer(1), 0, &block);
        assert_eq!(got[0].2.len(), 480 * 2);
        // (0.5 − 1.0) / 2 → −8192 (−8191.75) = 0xE000.
        assert_eq!(got[0].2[..2], [0x00, 0xE0]);
    }

    #[test]
    fn packets_span_blocks_and_gaps_skip_seq() {
        let mut p = packetizer(2);
        let block = [0.0; 256 * 2];
        let mut headers = vec![];
        // Contiguous blocks: 1024 frames → 2 packets + 64 frames pending.
        for i in 0..4 {
            headers.extend(push(&mut p, 500 + i * 256, &block));
        }
        // 1920 frames (7.5 blocks) are lost: 64 + 1920 frames ≈ 4 packets.
        for i in 0..2 {
            headers.extend(push(&mut p, 500 + 1024 + 1920 + i * 256, &block));
        }
        let headers: Vec<_> = headers.iter().map(|h| (h.0, h.1)).collect();
        assert_eq!(headers, vec![(0, 0), (1, 480), (6, 2944)]);
    }

    #[test]
    fn pcm_is_used_only_when_the_client_allows_it() {
        assert!(pcm_acceptable(CueCodec::PcmS16, 0));
        assert!(!pcm_acceptable(CueCodec::Opus, 0));
        assert!(!pcm_acceptable(
            CueCodec::AacLc,
            CueCodec::Opus.accept_bit()
        ));
        assert!(pcm_acceptable(
            CueCodec::Opus,
            CueCodec::PcmS16.accept_bit()
        ));
    }
}
