//! Whole-file decode into memory.
//!
//! DJ playback needs instant random access (hot cues, scratching, loops), so tracks are
//! fully decoded into RAM as interleaved stereo `f32` at their native sample rate
//! (~21 MB per stereo minute at 44.1 kHz). Sample-rate conversion to the device rate is
//! folded into the deck's playback rate, so no separate resampling pass is needed.

use std::path::Path;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use thiserror::Error;

/// Interleaved stereo `f32` audio.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    /// Interleaved L/R, `len == frames * 2`.
    pub samples: Vec<f32>,
}

impl AudioBuffer {
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }

    pub fn duration_s(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Build from interleaved data with any channel count (mono is duplicated, channels
    /// beyond the first two are dropped).
    pub fn from_interleaved(sample_rate: u32, channels: usize, data: &[f32]) -> Self {
        let channels = channels.max(1);
        let frames = data.len() / channels;
        let mut samples = Vec::with_capacity(frames * 2);
        for f in data.chunks_exact(channels) {
            let l = f[0];
            let r = if channels > 1 { f[1] } else { f[0] };
            samples.push(l);
            samples.push(r);
        }
        AudioBuffer {
            sample_rate,
            samples,
        }
    }
}

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported or corrupt media: {0}")]
    Format(String),
    #[error("file contains no decodable audio")]
    NoAudio,
}

/// Decode an entire audio file (wav, mp3, flac, ogg/vorbis, m4a/aac).
pub fn decode_file(path: &Path) -> Result<AudioBuffer, DecodeError> {
    let mut out: Vec<f32> = Vec::new();
    let rate = decode_file_chunked(path, |b| out.extend_from_slice(&b.samples))?;
    Ok(AudioBuffer {
        sample_rate: rate,
        samples: out,
    })
}

/// Decode a file a packet at a time, handing each decoded block (interleaved stereo; mono
/// duplicated) to `f`, so a file of any length can be converted or measured in bounded
/// memory (an hour-long imported DJ mix is ≈ 1.4 GB as `f32`). Returns the sample rate.
pub fn decode_file_chunked(
    path: &Path,
    mut f: impl FnMut(&AudioBuffer),
) -> Result<u32, DecodeError> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| DecodeError::Format(e.to_string()))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(DecodeError::NoAudio)?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(DecodeError::NoAudio)?
        .clone();
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| DecodeError::Format(e.to_string()))?;

    let mut scratch: Vec<f32> = Vec::new();
    let mut block = AudioBuffer {
        sample_rate: params.sample_rate.unwrap_or(0),
        samples: Vec::new(),
    };
    let mut any = false;
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(DecodeError::Format(e.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                let channels = buf.spec().channels().count().max(1);
                block.sample_rate = buf.spec().rate();
                scratch.resize(buf.samples_interleaved(), 0.0);
                buf.copy_to_slice_interleaved(&mut scratch);
                block.samples.clear();
                for fr in scratch.chunks_exact(channels) {
                    block.samples.push(fr[0]);
                    block.samples.push(if channels > 1 { fr[1] } else { fr[0] });
                }
                if !block.samples.is_empty() && block.sample_rate > 0 {
                    any = true;
                    f(&block);
                }
            }
            // Corrupt packet: skip it, keep going (standard symphonia practice).
            Err(SymError::DecodeError(_)) | Err(SymError::IoError(_)) => continue,
            Err(e) => return Err(DecodeError::Format(e.to_string())),
        }
    }
    if !any || block.sample_rate == 0 {
        return Err(DecodeError::NoAudio);
    }
    Ok(block.sample_rate)
}

/// Write a 16-bit PCM WAV (used by tests and fixtures; avoids a dev-dependency).
pub fn write_wav_pcm16(path: &Path, buf: &AudioBuffer) -> std::io::Result<()> {
    std::fs::write(path, wav_pcm16_bytes(buf))
}

/// The bytes of a 16-bit PCM stereo WAV holding `buf`.
pub fn wav_pcm16_bytes(buf: &AudioBuffer) -> Vec<u8> {
    let data_len = (buf.samples.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + data_len as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // PCM
    v.extend_from_slice(&2u16.to_le_bytes()); // channels
    v.extend_from_slice(&buf.sample_rate.to_le_bytes());
    v.extend_from_slice(&(buf.sample_rate * 4).to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in &buf.samples {
        v.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_roundtrip_through_symphonia() {
        let dir = std::env::temp_dir().join(format!("ws-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.wav");
        let src = AudioBuffer {
            sample_rate: 44_100,
            samples: (0..44_100)
                .flat_map(|i| [(i as f32 * 0.01).sin() * 0.5, -0.25])
                .collect(),
        };
        write_wav_pcm16(&path, &src).unwrap();
        let got = decode_file(&path).unwrap();
        assert_eq!(got.sample_rate, 44_100);
        assert_eq!(got.frames(), 44_100);
        for (a, b) in got.samples.iter().zip(&src.samples) {
            assert!((a - b).abs() < 1.0 / 16_000.0);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mono_is_duplicated() {
        let b = AudioBuffer::from_interleaved(8000, 1, &[0.1, 0.2]);
        assert_eq!(b.samples, vec![0.1, 0.1, 0.2, 0.2]);
        let b = AudioBuffer::from_interleaved(8000, 3, &[1.0, 2.0, 3.0]);
        assert_eq!(b.samples, vec![1.0, 2.0]);
    }

    #[test]
    fn garbage_file_is_an_error() {
        let path = std::env::temp_dir().join(format!("ws-garbage-{}.mp3", std::process::id()));
        std::fs::write(&path, b"definitely not audio").unwrap();
        assert!(decode_file(&path).is_err());
        std::fs::remove_file(&path).ok();
    }

    /// Downloads are stored as M4A/AAC (see wheelsync-library); make sure symphonia can
    /// decode what ffmpeg produces. Skipped when ffmpeg is not installed.
    #[test]
    fn decodes_ffmpeg_aac_m4a() {
        let dir = std::env::temp_dir().join(format!("ws-m4a-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.m4a");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-ac",
                "2",
            ])
            .args(["-c:a", "aac", "-b:a", "128k"])
            .arg(&path)
            .status();
        let Ok(status) = status else {
            eprintln!("ffmpeg not installed; skipping");
            return;
        };
        assert!(status.success());
        let buf = decode_file(&path).unwrap();
        assert_eq!(buf.sample_rate, 44_100);
        assert!(
            (buf.duration_s() - 2.0).abs() < 0.1,
            "duration {}",
            buf.duration_s()
        );
        let peak = buf.samples.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.05, "decoded silence");
        std::fs::remove_dir_all(&dir).ok();
    }
}
