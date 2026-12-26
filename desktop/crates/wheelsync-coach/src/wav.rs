//! Reading recorded practice mixes back, a region at a time.
//!
//! An hour at 48 kHz is ≈ 1.4 GB as `f32`, so the coach never decodes a whole recording:
//! it streams it once in chunks (loudness) and reads only the regions around transitions.
//! Handles the 16/24-bit stereo PCM files [`wheelsync_audio::output::WavWriter`] writes,
//! including one whose header was never patched (the app stopped mid-recording).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use wheelsync_audio::AudioBuffer;

#[derive(Debug, thiserror::Error)]
pub enum WavError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("not a WAV file this recorder wrote: {0}")]
    Format(&'static str),
}

pub struct WavReader {
    file: BufReader<File>,
    pub sample_rate: u32,
    pub bits: u16,
    data_offset: u64,
    frames: u64,
}

impl WavReader {
    pub fn open(path: &Path) -> Result<WavReader, WavError> {
        let mut file = BufReader::new(File::open(path)?);
        let file_len = file.get_ref().metadata()?.len();
        let mut riff = [0u8; 12];
        file.read_exact(&mut riff)?;
        if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(WavError::Format("missing RIFF/WAVE header"));
        }
        let (mut sample_rate, mut bits, mut channels, mut format) = (0u32, 0u16, 0u16, 0u16);
        loop {
            let mut head = [0u8; 8];
            file.read_exact(&mut head)?;
            let len = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
            match &head[0..4] {
                b"fmt " => {
                    let mut fmt = vec![0u8; len as usize];
                    file.read_exact(&mut fmt)?;
                    if fmt.len() < 16 {
                        return Err(WavError::Format("short fmt chunk"));
                    }
                    format = u16::from_le_bytes([fmt[0], fmt[1]]);
                    channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                    sample_rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
                    bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                }
                b"data" => {
                    if format != 1 || channels != 2 || !matches!(bits, 16 | 24) || sample_rate == 0
                    {
                        return Err(WavError::Format("expected 16/24-bit stereo PCM"));
                    }
                    let data_offset = file.stream_position()?;
                    let align = 2 * bits as u64 / 8;
                    let on_disk = (file_len - data_offset) / align;
                    // An unpatched header says 0: trust the file length instead.
                    let declared = len / align;
                    let frames = if declared == 0 || declared > on_disk {
                        on_disk
                    } else {
                        declared
                    };
                    return Ok(WavReader {
                        file,
                        sample_rate,
                        bits,
                        data_offset,
                        frames,
                    });
                }
                _ => {
                    file.seek(SeekFrom::Current(len as i64 + (len & 1) as i64))?;
                }
            }
        }
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn duration_s(&self) -> f64 {
        self.frames as f64 / self.sample_rate as f64
    }

    /// Frames `[start, start + count)` (clamped to the file) as stereo `f32`.
    pub fn read_frames(&mut self, start: u64, count: u64) -> Result<AudioBuffer, WavError> {
        let start = start.min(self.frames);
        let count = count.min(self.frames - start);
        let bytes_per = self.bits as u64 / 8;
        self.file
            .seek(SeekFrom::Start(self.data_offset + start * 2 * bytes_per))?;
        let mut raw = vec![0u8; (count * 2 * bytes_per) as usize];
        self.file.read_exact(&mut raw)?;
        let samples = match self.bits {
            16 => raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b) as f32 / 32768.0)
                .collect(),
            _ => raw
                .as_chunks::<3>()
                .0
                .iter()
                .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0)
                .collect(),
        };
        Ok(AudioBuffer {
            sample_rate: self.sample_rate,
            samples,
        })
    }

    /// Seconds `[start_s, end_s)` (clamped to the file).
    pub fn read_region(&mut self, start_s: f64, end_s: f64) -> Result<AudioBuffer, WavError> {
        let sr = self.sample_rate as f64;
        let a = (start_s.max(0.0) * sr) as u64;
        let b = (end_s.max(0.0) * sr) as u64;
        self.read_frames(a, b.saturating_sub(a))
    }

    /// Visit the whole file in chunks of `chunk_frames`, in order.
    pub fn for_each_chunk(
        &mut self,
        chunk_frames: u64,
        mut f: impl FnMut(&AudioBuffer),
    ) -> Result<(), WavError> {
        let mut at = 0;
        while at < self.frames {
            let buf = self.read_frames(at, chunk_frames)?;
            f(&buf);
            at += chunk_frames;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wheelsync_audio::output::{AudioSink, BitDepth, WavWriter};

    #[test]
    fn reads_regions_of_both_depths_and_unpatched_files() {
        let dir = tempfile::tempdir().unwrap();
        let src: Vec<f32> = (0..48_000)
            .flat_map(|i| [(i as f32 * 0.001).sin() * 0.7, -0.3])
            .collect();
        for bits in [BitDepth::Pcm16, BitDepth::Pcm24] {
            let path = dir.path().join(format!("{}.wav", bits.bits()));
            let mut w = WavWriter::create(&path, 48_000, bits).unwrap();
            w.write(&src);
            w.finish().unwrap();
            let mut r = WavReader::open(&path).unwrap();
            assert_eq!(
                (r.frames(), r.sample_rate, r.bits),
                (48_000, 48_000, bits.bits())
            );
            let region = r.read_region(0.5, 0.6).unwrap();
            assert_eq!(region.frames(), 4800);
            let tol = if bits == BitDepth::Pcm16 { 1e-4 } else { 1e-6 };
            for (i, s) in region.samples.iter().enumerate() {
                assert!((s - src[24_000 * 2 + i]).abs() < tol);
            }
            let mut seen = 0;
            r.for_each_chunk(10_000, |b| seen += b.frames()).unwrap();
            assert_eq!(seen, 48_000);
            assert_eq!(r.read_region(0.99, 5.0).unwrap().frames(), 480);
        }
        // Crash before finish(): header sizes are still 0.
        let path = dir.path().join("crash.wav");
        let mut w = WavWriter::create(&path, 44_100, BitDepth::Pcm16).unwrap();
        w.write(&src[..2000]);
        drop(w); // BufWriter flushes on drop; header never patched
        let r = WavReader::open(&path).unwrap();
        assert_eq!(r.frames(), 1000);
        std::fs::write(dir.path().join("x.wav"), b"nope").unwrap();
        assert!(WavReader::open(&dir.path().join("x.wav")).is_err());
    }
}
