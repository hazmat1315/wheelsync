//! Per-deck insert effects. All buffers are allocated up front in `new()`; `process` is
//! allocation-free. Echo and reverb "spill over": switching them off stops feeding input
//! but lets the tail decay naturally, like hardware DJ mixers.

use crate::dsp::{BiquadCoeffs, StereoBiquad};
use wheelsync_core::{FxKind, FxSlotState};

const FALLBACK_BPM: f32 = 120.0;
const SPILLOVER_SECONDS: f32 = 4.0;

/// Tempo-synced stereo echo with feedback.
pub struct Echo {
    line: Vec<[f32; 2]>,
    write: usize,
    feedback: f32,
    tail: u32,
}

impl Echo {
    pub const MAX_SECONDS: f32 = 2.0;

    pub fn new(sr: u32) -> Self {
        Echo {
            line: vec![[0.0; 2]; (sr as f32 * Self::MAX_SECONDS) as usize + 1],
            write: 0,
            feedback: 0.45,
            tail: 0,
        }
    }

    pub fn delay_frames(beats: f32, bpm: f32, sr: u32) -> usize {
        let secs = (beats.max(1.0 / 16.0) * 60.0 / bpm.max(1.0)).min(Self::MAX_SECONDS);
        ((secs * sr as f32) as usize).max(1)
    }

    pub fn process(&mut self, buf: &mut [f32], on: bool, amount: f32, delay: usize, sr: u32) {
        if on {
            self.tail = (SPILLOVER_SECONDS * sr as f32) as u32;
        } else if self.tail == 0 {
            return;
        }
        let len = self.line.len();
        let delay = delay.min(len - 1);
        let input_gain = if on { 1.0 } else { 0.0 };
        for fr in buf.as_chunks_mut::<2>().0 {
            let read = (self.write + len - delay) % len;
            let d = self.line[read];
            for ch in 0..2 {
                let x = fr[ch];
                self.line[self.write][ch] = x * input_gain + d[ch] * self.feedback;
                fr[ch] = x + d[ch] * amount;
            }
            self.write = (self.write + 1) % len;
        }
        if !on {
            self.tail = self.tail.saturating_sub((buf.len() / 2) as u32);
            if self.tail == 0 {
                self.line.iter_mut().for_each(|f| *f = [0.0; 2]);
            }
        }
    }
}

struct Comb {
    buf: Vec<f32>,
    idx: usize,
    store: f32,
}

impl Comb {
    fn tick(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let y = self.buf[self.idx];
        self.store = y * (1.0 - damp) + self.store * damp;
        self.buf[self.idx] = x + self.store * feedback;
        self.idx = (self.idx + 1) % self.buf.len();
        y
    }
}

struct Allpass {
    buf: Vec<f32>,
    idx: usize,
}

impl Allpass {
    fn tick(&mut self, x: f32) -> f32 {
        let b = self.buf[self.idx];
        let y = -x + b;
        self.buf[self.idx] = x + b * 0.5;
        self.idx = (self.idx + 1) % self.buf.len();
        y
    }
}

/// Schroeder/Moorer reverb in the Freeverb arrangement (4 damped combs + 2 allpasses per
/// channel, right channel offset for stereo width).
pub struct Reverb {
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
    tail: u32,
}

impl Reverb {
    const COMB_TUNING: [usize; 4] = [1116, 1188, 1277, 1356];
    const ALLPASS_TUNING: [usize; 2] = [556, 441];
    const STEREO_SPREAD: usize = 23;
    const ROOM: f32 = 0.84;
    const DAMP: f32 = 0.2;
    const INPUT_GAIN: f32 = 0.015 * 2.0;

    pub fn new(sr: u32) -> Self {
        let scale = sr as f32 / 44_100.0;
        let len =
            |n: usize, ch: usize| (((n + ch * Self::STEREO_SPREAD) as f32 * scale) as usize).max(1);
        let combs = [0, 1].map(|ch| {
            Self::COMB_TUNING
                .iter()
                .map(|&n| Comb {
                    buf: vec![0.0; len(n, ch)],
                    idx: 0,
                    store: 0.0,
                })
                .collect()
        });
        let allpasses = [0, 1].map(|ch| {
            Self::ALLPASS_TUNING
                .iter()
                .map(|&n| Allpass {
                    buf: vec![0.0; len(n, ch)],
                    idx: 0,
                })
                .collect()
        });
        Reverb {
            combs,
            allpasses,
            tail: 0,
        }
    }

    pub fn process(&mut self, buf: &mut [f32], on: bool, amount: f32, sr: u32) {
        if on {
            self.tail = (SPILLOVER_SECONDS * sr as f32) as u32;
        } else if self.tail == 0 {
            return;
        }
        let in_gain = if on { Self::INPUT_GAIN } else { 0.0 };
        for fr in buf.as_chunks_mut::<2>().0 {
            let input = (fr[0] + fr[1]) * in_gain;
            for ch in 0..2 {
                let mut out = 0.0;
                for c in self.combs[ch].iter_mut() {
                    out += c.tick(input, Self::ROOM, Self::DAMP);
                }
                for a in self.allpasses[ch].iter_mut() {
                    out = a.tick(out);
                }
                fr[ch] += out * amount;
            }
        }
        if !on {
            self.tail = self.tail.saturating_sub((buf.len() / 2) as u32);
            if self.tail == 0 {
                for ch in 0..2 {
                    self.combs[ch].iter_mut().for_each(|c| {
                        c.buf.fill(0.0);
                        c.store = 0.0
                    });
                    self.allpasses[ch].iter_mut().for_each(|a| a.buf.fill(0.0));
                }
            }
        }
    }
}

/// Resonant low-pass swept by a tempo-synced raised-cosine LFO (300 Hz ↔ 8 kHz).
pub struct FilterSweep {
    filt: StereoBiquad,
    phase: f64,
}

impl Default for FilterSweep {
    fn default() -> Self {
        FilterSweep {
            filt: StereoBiquad::default(),
            phase: 0.0,
        }
    }
}

impl FilterSweep {
    pub fn cutoff_at(phase: f64) -> f64 {
        let x = (1.0 - (2.0 * std::f64::consts::PI * phase).cos()) / 2.0;
        300.0 * (8000.0f64 / 300.0).powf(1.0 - x)
    }

    pub fn process(
        &mut self,
        buf: &mut [f32],
        on: bool,
        amount: f32,
        beats: f32,
        bpm: f32,
        sr: u32,
    ) {
        if !on {
            self.phase = 0.0;
            self.filt.reset();
            return;
        }
        let period_frames = (beats.max(0.25) * 60.0 / bpm.max(1.0)) as f64 * sr as f64;
        let inc = 1.0 / period_frames;
        for (i, fr) in buf.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if i % 32 == 0 {
                self.filt.coeffs =
                    BiquadCoeffs::low_pass(Self::cutoff_at(self.phase), 1.5, sr as f64);
            }
            for (ch, x) in fr.iter_mut().enumerate() {
                let dry = *x;
                let wet = self.filt.tick(ch, dry);
                *x = dry + (wet - dry) * amount;
            }
            self.phase = (self.phase + inc).fract();
        }
    }
}

/// The three insert effects of one deck (beat-loop is implemented by the deck itself).
pub struct DeckFx {
    pub echo: Echo,
    pub reverb: Reverb,
    pub sweep: FilterSweep,
}

impl DeckFx {
    pub fn new(sr: u32) -> Self {
        DeckFx {
            echo: Echo::new(sr),
            reverb: Reverb::new(sr),
            sweep: FilterSweep::default(),
        }
    }

    /// `bpm` is the deck's effective tempo (falls back to 120 when unknown).
    pub fn process(
        &mut self,
        buf: &mut [f32],
        slots: &[FxSlotState; 4],
        bpm: Option<f32>,
        sr: u32,
    ) {
        let bpm = bpm.filter(|b| *b > 0.0).unwrap_or(FALLBACK_BPM);
        let s = slots[FxKind::FilterSweep as usize];
        self.sweep
            .process(buf, s.enabled, s.amount, s.beats, bpm, sr);
        let s = slots[FxKind::Echo as usize];
        self.echo.process(
            buf,
            s.enabled,
            s.amount,
            Echo::delay_frames(s.beats, bpm, sr),
            sr,
        );
        let s = slots[FxKind::Reverb as usize];
        self.reverb.process(buf, s.enabled, s.amount, sr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_repeats_impulse_at_beat_synced_delay() {
        let sr = 48_000;
        let delay = Echo::delay_frames(1.0, 120.0, sr);
        assert_eq!(delay, 24_000); // one beat at 120 BPM = 0.5 s
        let mut e = Echo::new(sr);
        let mut buf = vec![0.0f32; 2 * 60_000];
        buf[0] = 1.0;
        buf[1] = 1.0;
        e.process(&mut buf, true, 0.5, delay, sr);
        assert_eq!(buf[0], 1.0);
        assert!(
            (buf[2 * delay] - 0.5).abs() < 1e-6,
            "first repeat {}",
            buf[2 * delay]
        );
        assert!(
            (buf[2 * 2 * delay] - 0.5 * 0.45).abs() < 1e-6,
            "second repeat"
        );
        assert_eq!(buf[2 * (delay - 1)], 0.0);
    }

    #[test]
    fn echo_spills_over_then_goes_silent() {
        let sr = 1000;
        let mut e = Echo::new(sr);
        let mut buf = vec![0.0f32; 2 * 100];
        buf[0] = 1.0;
        e.process(&mut buf, true, 1.0, 50, sr);
        // Turned off: tail still audible.
        let mut buf2 = vec![0.0f32; 2 * 100];
        e.process(&mut buf2, false, 1.0, 50, sr);
        assert!(buf2.iter().any(|x| *x != 0.0));
        // After the spillover window the effect is fully silent.
        let mut big = vec![0.0f32; 2 * 5000];
        e.process(&mut big, false, 1.0, 50, sr);
        let mut after = vec![0.0f32; 2 * 100];
        e.process(&mut after, false, 1.0, 50, sr);
        assert!(after.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn reverb_produces_decaying_tail() {
        let sr = 44_100;
        let mut r = Reverb::new(sr);
        let mut buf = vec![0.0f32; 2 * sr as usize];
        buf[0] = 1.0;
        buf[1] = 1.0;
        r.process(&mut buf, true, 1.0, sr);
        let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>();
        let early = energy(&buf[2 * 2000..2 * 12000]);
        let late = energy(&buf[2 * 30000..2 * 40000]);
        assert!(
            early > 0.0 && late > 0.0 && late < early,
            "early {early} late {late}"
        );
        // Stereo decorrelation.
        assert!(
            buf[2 * 5000..2 * 6000]
                .chunks(2)
                .any(|f| (f[0] - f[1]).abs() > 1e-6)
        );
    }

    #[test]
    fn filter_sweep_lfo_shape() {
        assert!((FilterSweep::cutoff_at(0.0) - 8000.0).abs() < 1e-6);
        assert!((FilterSweep::cutoff_at(0.5) - 300.0).abs() < 1e-6);
        let mut s = FilterSweep::default();
        let orig: Vec<f32> = (0..2000).map(|i| ((i as f32) * 0.37).sin()).collect();
        let mut b = orig.clone();
        s.process(&mut b, false, 1.0, 1.0, 120.0, 48_000);
        assert_eq!(b, orig, "off = bypass");
        s.process(&mut b, true, 1.0, 1.0, 120.0, 48_000);
        assert_ne!(b, orig);
    }
}
