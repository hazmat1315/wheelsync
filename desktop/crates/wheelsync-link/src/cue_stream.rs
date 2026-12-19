//! Headphone cue stream (PROTOCOL.md §10): cuts the engine's cue mix into `CueAudio`
//! packets of signed 16-bit little-endian PCM or Opus.

use crate::resample::Resampler;
use std::time::{Duration, Instant};
use wheelsync_audio::{CueBlock, CueTap, TapClosed};
use wheelsync_core::protocol::{CueCodec, CueStreamConfig, Message};

/// How often a session collects rendered audio. One device block is about 5 ms.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// The engine renders all the time, even with both decks stopped, so this long without a block
/// means the sound card has stopped calling it (unplugged, switched, asleep). The stream is
/// then ended with a reason instead of leaving the client listening to nothing.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(1);
/// 10 ms at 48 kHz.
pub(crate) const FRAMES_PER_PACKET: usize = 480;
/// Opus streams always run at this rate (§10.3).
const OPUS_RATE: u32 = 48_000;
/// Largest Opus packet with one frame: the TOC byte and 1275 bytes of data.
const MAX_OPUS_PACKET: usize = 1276;

/// The codecs a request allows, best first: the preferred one, then Opus, then PCM.
fn acceptable(codec: CueCodec, accept_codecs: u8) -> impl Iterator<Item = CueCodec> {
    let others = [CueCodec::Opus, CueCodec::PcmS16]
        .into_iter()
        .filter(move |c| *c != codec && accept_codecs & c.accept_bit() != 0);
    std::iter::once(codec).chain(others)
}

/// The codec of one stream with its parameters. Takes frames at `input_rate` and produces
/// packets on a timeline at `sample_rate`.
pub(crate) struct Encoder {
    input_rate: u32,
    sample_rate: u32,
    channels: u8,
    format: Format,
}

enum Format {
    Pcm,
    Opus {
        encoder: opus::Encoder,
        /// `None` if the engine runs at 48 kHz already.
        resampler: Option<Resampler>,
        pre_skip: u16,
        kbps: u16,
    },
}

impl Encoder {
    /// Set up the first codec of the request that works. Never one the client didn't name.
    /// `requested_channels` other than 1 gives stereo.
    pub fn negotiate(
        codec: CueCodec,
        accept_codecs: u8,
        engine_rate: u32,
        requested_channels: u8,
        kbps: u16,
    ) -> Result<Encoder, String> {
        let mut failure = None;
        for candidate in acceptable(codec, accept_codecs) {
            match Self::new(candidate, engine_rate, requested_channels, kbps) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    tracing::warn!("cue stream: {e}");
                    failure.get_or_insert(e);
                }
            }
        }
        Err(failure.unwrap_or_default())
    }

    fn new(
        codec: CueCodec,
        engine_rate: u32,
        requested_channels: u8,
        kbps: u16,
    ) -> Result<Encoder, String> {
        let channels = if requested_channels == 1 { 1 } else { 2 };
        let (sample_rate, format) = match codec {
            // PCM is never resampled; the config tells the client the rate.
            CueCodec::PcmS16 => (engine_rate, Format::Pcm),
            CueCodec::Opus => {
                let format = Self::opus(engine_rate, channels, kbps)
                    .map_err(|e| format!("the Opus encoder failed to start: {e}"))?;
                (OPUS_RATE, format)
            }
        };
        Ok(Encoder {
            input_rate: engine_rate,
            sample_rate,
            channels,
            format,
        })
    }

    fn opus(engine_rate: u32, channels: u8, kbps: u16) -> opus::Result<Format> {
        let layout = if channels == 1 {
            opus::Channels::Mono
        } else {
            opus::Channels::Stereo
        };
        let mut encoder = opus::Encoder::new(OPUS_RATE, layout, opus::Application::Audio)?;
        let kbps = if kbps == 0 { 128 } else { kbps.clamp(32, 256) };
        encoder.set_bitrate(opus::Bitrate::Bits(kbps as i32 * 1000))?;
        encoder.set_dtx(false)?;
        let pre_skip = encoder.get_lookahead()? as u16;
        Ok(Format::Opus {
            encoder,
            resampler: (engine_rate != OPUS_RATE).then(|| Resampler::new(engine_rate, OPUS_RATE)),
            pre_skip,
            kbps,
        })
    }

    fn codec(&self) -> CueCodec {
        match self.format {
            Format::Pcm => CueCodec::PcmS16,
            Format::Opus { .. } => CueCodec::Opus,
        }
    }

    fn bitrate_kbps(&self) -> u16 {
        match self.format {
            Format::Pcm => {
                let kbps = self.sample_rate as u64 * self.channels as u64 * 16 / 1000;
                kbps.min(u16::MAX as u64) as u16
            }
            Format::Opus { kbps, .. } => kbps,
        }
    }

    /// `OpusHead` (RFC 7845 §5.1) for Opus, empty for PCM.
    fn codec_config(&self) -> Vec<u8> {
        let Format::Opus { pre_skip, .. } = self.format else {
            return vec![];
        };
        let mut head = b"OpusHead\x01".to_vec();
        head.push(self.channels);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&self.input_rate.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]); // output gain, channel mapping family
        head
    }

    /// Convert stereo engine frames to the stream's rate.
    fn resample(&mut self, frames: &[[f32; 2]], mut out: impl FnMut([f32; 2])) {
        match &mut self.format {
            Format::Opus {
                resampler: Some(r), ..
            } => r.push(frames, out),
            _ => frames.iter().for_each(|f| out(*f)),
        }
    }

    /// The input is about to jump.
    fn discontinuity(&mut self) {
        if let Format::Opus {
            resampler: Some(r), ..
        } = &mut self.format
        {
            r.reset();
        }
    }

    /// Encode one packet's worth of interleaved samples.
    fn encode(&mut self, samples: &[f32]) -> opus::Result<Vec<u8>> {
        match &mut self.format {
            Format::Pcm => Ok(samples
                .iter()
                .flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes())
                .collect()),
            Format::Opus { encoder, .. } => encoder.encode_vec_float(samples, MAX_OPUS_PACKET),
        }
    }
}

/// Cuts blocks of stereo float audio into packets of [`FRAMES_PER_PACKET`].
struct Packetizer {
    stream_id: u32,
    encoder: Encoder,
    seq: u32,
    /// Engine frame counter at the start of the stream.
    origin: Option<u64>,
    /// Engine frame expected next.
    next_frame: u64,
    /// Interleaved samples of the packet being filled.
    pending: Vec<f32>,
    /// Position of the first pending frame on the stream's timeline.
    pending_pts: u64,
}

impl Packetizer {
    fn new(stream_id: u32, encoder: Encoder) -> Packetizer {
        Packetizer {
            stream_id,
            encoder,
            seq: 0,
            origin: None,
            next_frame: 0,
            pending: vec![],
            pending_pts: 0,
        }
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
            let elapsed = (block.start_frame - origin) as u128;
            let pts = elapsed * self.encoder.sample_rate as u128 / self.encoder.input_rate as u128;
            let pts = pts as u64;
            let lost = pts.saturating_sub(self.pending_pts);
            let skipped = (lost / FRAMES_PER_PACKET as u64).max(1);
            self.seq = self.seq.wrapping_add(skipped as u32);
            self.pending.clear();
            self.pending_pts = pts;
            self.next_frame = block.start_frame;
            self.encoder.discontinuity();
        }
        let frames = block.samples().as_chunks::<2>().0;
        self.next_frame += frames.len() as u64;
        let (pending, mono) = (&mut self.pending, self.encoder.channels == 1);
        self.encoder.resample(frames, |f| {
            if mono {
                pending.push(0.5 * (f[0] + f[1]));
            } else {
                pending.extend_from_slice(&f);
            }
        });
        let packet = FRAMES_PER_PACKET * self.encoder.channels as usize;
        while self.pending.len() >= packet {
            match self.encoder.encode(&self.pending[..packet]) {
                Ok(payload) => out.push(Message::CueAudio {
                    stream_id: self.stream_id,
                    seq: self.seq,
                    pts_samples: self.pending_pts,
                    payload,
                }),
                // The client sees the skipped `seq` and conceals it.
                Err(e) => tracing::warn!("cue stream: {e}"),
            }
            self.pending.drain(..packet);
            self.pending_pts += FRAMES_PER_PACKET as u64;
            self.seq = self.seq.wrapping_add(1);
        }
    }
}

/// Why a running stream ended on the server's side. Sent to the client as the `reason` of a
/// CueStreamConfig with `accepted = false` (PROTOCOL.md §10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// The engine dropped the tap: it stopped, or had no room for another listener.
    EngineGone,
    /// No audio for [`STALL_TIMEOUT`].
    Stalled,
}

impl StreamEnd {
    pub fn reason(self) -> &'static str {
        match self {
            StreamEnd::EngineGone => "too many headphone streams, or the audio engine stopped",
            StreamEnd::Stalled => {
                "the desktop's sound output stopped; check its audio device, then try again"
            }
        }
    }
}

impl From<TapClosed> for StreamEnd {
    fn from(_: TapClosed) -> Self {
        StreamEnd::EngineGone
    }
}

/// A running stream of one session. Dropping it stops the engine's feed.
pub(crate) struct CueStream {
    tap: CueTap,
    packetizer: Packetizer,
    /// The client's id for the request that started this stream.
    request_id: u32,
    /// When the engine last delivered audio (or the stream started).
    last_audio: Instant,
}

impl CueStream {
    pub fn new(stream_id: u32, request_id: u32, tap: CueTap, encoder: Encoder) -> Self {
        CueStream {
            tap,
            packetizer: Packetizer::new(stream_id, encoder),
            request_id,
            last_audio: Instant::now(),
        }
    }

    pub fn config(&self) -> CueStreamConfig {
        let encoder = &self.packetizer.encoder;
        CueStreamConfig {
            accepted: true,
            stream_id: self.packetizer.stream_id,
            codec: encoder.codec(),
            sample_rate: encoder.sample_rate,
            channels: encoder.channels,
            bitrate_kbps: encoder.bitrate_kbps(),
            frames_per_packet: FRAMES_PER_PACKET as u16,
            codec_config: encoder.codec_config(),
            reason: String::new(),
            request_id: self.request_id,
        }
    }

    /// Append the packets completed since the last call. Fails once the stream can't go on.
    pub fn poll(&mut self, out: &mut Vec<Message>, now: Instant) -> Result<(), StreamEnd> {
        let mut got_audio = false;
        while let Some(block) = self.tap.try_next()? {
            self.packetizer.push(&block, out);
            got_audio = true;
        }
        if got_audio {
            self.last_audio = now;
        } else if now.saturating_duration_since(self.last_audio) > STALL_TIMEOUT {
            return Err(StreamEnd::Stalled);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packetizer(channels: u8) -> Packetizer {
        Packetizer::new(
            7,
            Encoder::new(CueCodec::PcmS16, 48_000, channels, 0).unwrap(),
        )
    }

    fn opus(rate: u32, channels: u8, kbps: u16) -> Packetizer {
        Packetizer::new(
            7,
            Encoder::new(CueCodec::Opus, rate, channels, kbps).unwrap(),
        )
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

    /// A sound card that stops calling the engine must end the stream with a reason, not leave
    /// the client listening to nothing.
    #[test]
    fn a_stream_without_audio_ends_with_a_reason() {
        let (mut engine, handle) = wheelsync_audio::Engine::new(48_000);
        let tap = handle.tap_cue().unwrap();
        let encoder = Encoder::new(CueCodec::PcmS16, 48_000, 2, 0).unwrap();
        let mut stream = CueStream::new(1, 9, tap, encoder);
        let start = stream.last_audio;
        let mut out = vec![];
        assert_eq!(stream.poll(&mut out, start + STALL_TIMEOUT / 2), Ok(()));
        assert!(out.is_empty());
        assert_eq!(
            stream.poll(&mut out, start + STALL_TIMEOUT * 2),
            Err(StreamEnd::Stalled)
        );

        // Audio flowing again counts from the time it arrived.
        let later = start + STALL_TIMEOUT * 3;
        engine.render(&mut [0.0; 960 * 2]);
        assert_eq!(stream.poll(&mut out, later), Ok(()));
        assert_eq!(out.len(), 2, "960 frames make two packets");
        assert_eq!(stream.poll(&mut out, later + STALL_TIMEOUT / 2), Ok(()));

        // The engine going away is reported as such.
        drop(engine);
        assert_eq!(stream.poll(&mut out, later), Err(StreamEnd::EngineGone));
        assert!(StreamEnd::Stalled.reason().contains("sound output"));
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
    fn only_codecs_the_client_named_are_used() {
        let list = |codec, accept| acceptable(codec, accept).collect::<Vec<_>>();
        let (pcm, opus) = (CueCodec::PcmS16, CueCodec::Opus);
        assert_eq!(list(pcm, 0), [pcm]);
        assert_eq!(list(opus, 0), [opus]);
        assert_eq!(list(opus, opus.accept_bit()), [opus]);
        assert_eq!(list(opus, pcm.accept_bit()), [opus, pcm]);
        assert_eq!(list(pcm, 0xFF), [pcm, opus]);
    }

    #[test]
    fn opus_parameters_and_head() {
        let e = Encoder::new(CueCodec::Opus, 44_100, 0, 128).unwrap();
        assert_eq!(
            (e.sample_rate, e.channels, e.bitrate_kbps()),
            (48_000, 2, 128)
        );
        // The §10.3 example, with this engine's rate.
        assert_eq!(
            e.codec_config(),
            b"OpusHead\x01\x02\x38\x01\x44\xAC\0\0\0\0\0"
        );
        for (asked, used) in [(0, 128), (1, 32), (1536, 256)] {
            let e = Encoder::new(CueCodec::Opus, 48_000, 1, asked).unwrap();
            assert_eq!((e.channels, e.bitrate_kbps()), (1, used));
        }
    }

    /// Stereo tones (left 440 Hz, right 1 kHz), amplitude 0.5.
    fn tones(rate: u32, start: usize, frames: usize) -> Vec<f32> {
        (start..start + frames)
            .flat_map(|i| {
                [440.0, 1000.0].map(|hz| {
                    (0.5 * (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin()) as f32
                })
            })
            .collect()
    }

    #[test]
    fn opus_decodes_to_the_input_at_any_engine_rate() {
        for rate in [48_000u32, 44_100, 96_000] {
            let mut p = opus(rate, 2, 128);
            let mut packets = vec![];
            for i in 0..(rate as usize / 2 / 256) {
                let start = i * 256;
                packets.extend(push(&mut p, start as u64, &tones(rate, start, 256)));
            }
            assert!((48..=50).contains(&packets.len()), "{}", packets.len());
            let mut decoder = opus::Decoder::new(48_000, opus::Channels::Stereo).unwrap();
            let mut audio = vec![];
            for (i, (seq, pts, payload)) in packets.iter().enumerate() {
                assert_eq!((*seq as usize, *pts as usize), (i, i * 480));
                assert!((2..=MAX_OPUS_PACKET).contains(&payload.len()));
                assert_eq!(payload[0] & 3, 0, "one frame per packet");
                let mut pcm = [0.0; 960];
                assert_eq!(decoder.decode_float(payload, &mut pcm, false).unwrap(), 480);
                audio.extend_from_slice(&pcm);
            }
            // After `pre_skip` the output lines up with the input, sample by sample.
            let Format::Opus { pre_skip, .. } = p.encoder.format else {
                unreachable!()
            };
            let audio = &audio[pre_skip as usize * 2..];
            let want = tones(48_000, 0, audio.len() / 2);
            let (a, w) = (&audio[4800..], &want[4800..]);
            let noise: f32 = a.iter().zip(w).map(|(a, w)| (a - w).powi(2)).sum();
            let signal: f32 = w.iter().map(|w| w * w).sum();
            assert!(noise < signal * 0.01, "{rate} Hz: {}", noise / signal);
        }
    }

    #[test]
    fn opus_sends_silence_and_gaps_keep_the_timeline() {
        let mut p = opus(44_100, 2, 128);
        let block = [0.0; 441 * 2];
        let mut headers = vec![];
        let blocks = (0..10).chain(30..40);
        for i in blocks {
            for (seq, pts, payload) in push(&mut p, 9000 + i * 441, &block) {
                assert!(payload.len() >= 2, "no DTX");
                headers.push((seq, pts));
            }
        }
        // 100 ms in, 200 ms lost, 100 ms in. The resampler holds back each end.
        let before = (0..9).map(|i| (i, i as u64 * 480));
        let after = (0..9).map(|i| (30 + i, 14_400 + i as u64 * 480));
        assert_eq!(headers, before.chain(after).collect::<Vec<_>>());
    }

    /// Prints `ipad/WheelsyncTests/OpusFixture.swift`:
    /// `cargo test -p wheelsync-link --lib -- --ignored --nocapture opus_fixture`
    #[test]
    #[ignore = "generator for the iPad tests"]
    fn opus_fixture() {
        let mut p = opus(48_000, 2, 64);
        println!(
            "// Generated by the desktop's Opus encoder; see `opus_fixture` in cue_stream.rs."
        );
        println!("enum OpusFixture {{");
        println!(
            "    /// 200 ms, 10 ms per packet: left 440 Hz, right 1 kHz, both at amplitude 0.5."
        );
        println!("    static let packets: [String] = [");
        for (_, _, payload) in push_all(&mut p, &tones(48_000, 0, 9600)) {
            let hex: String = payload.iter().map(|b| format!("{b:02x}")).collect();
            println!("        \"{hex}\",");
        }
        println!("    ]");
        println!("}}");
    }

    fn push_all(p: &mut Packetizer, samples: &[f32]) -> Vec<(u32, u64, Vec<u8>)> {
        let blocks = samples.chunks(512).enumerate();
        blocks
            .flat_map(|(i, b)| push(p, i as u64 * 256, b))
            .collect()
    }
}
