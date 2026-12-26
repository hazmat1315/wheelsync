//! Measurements behind the scores. Each function is plain maths over audio, the
//! loudness map or the mixer timeline, so it can be tested on synthetic input.

use wheelsync_audio::AudioBuffer;
use wheelsync_audio::analysis::{OnsetEnvelope, spectral_flux};
use wheelsync_audio::output::{TIMELINE_STEP_S, TimelineFrame};

// ------------------------------------------------------------------ loudness

/// ITU-R BS.1770-4 loudness of a whole recording in 100 ms windows (K-weighted, stereo
/// summed), built by streaming the WAV once.
#[derive(Debug, Clone, PartialEq)]
pub struct LoudnessMap {
    /// Mean power of each 100 ms window.
    pub windows: Vec<f32>,
}

/// Loudness of digital silence, LUFS (BS.1770's absolute gate is −70).
pub const SILENCE_LUFS: f32 = -100.0;
pub const WINDOW_S: f64 = 0.1;

fn power_to_lufs(p: f32) -> f32 {
    if p > 0.0 {
        (-0.691 + 10.0 * p.log10()).max(SILENCE_LUFS)
    } else {
        SILENCE_LUFS
    }
}

/// Feeds stereo chunks into two BS.1770 channel meters.
pub struct LoudnessMeter {
    l: bs1770::ChannelLoudnessMeter,
    r: bs1770::ChannelLoudnessMeter,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32) -> Self {
        LoudnessMeter {
            l: bs1770::ChannelLoudnessMeter::new(sample_rate),
            r: bs1770::ChannelLoudnessMeter::new(sample_rate),
        }
    }

    pub fn push(&mut self, buf: &AudioBuffer) {
        self.l.push(buf.samples.iter().step_by(2).copied());
        self.r.push(buf.samples.iter().skip(1).step_by(2).copied());
    }

    pub fn finish(self) -> LoudnessMap {
        let (l, r) = (self.l.into_100ms_windows(), self.r.into_100ms_windows());
        let s = bs1770::reduce_stereo(l.as_ref(), r.as_ref());
        LoudnessMap {
            windows: s.inner.iter().map(|p| p.0).collect(),
        }
    }
}

impl LoudnessMap {
    pub fn of(buf: &AudioBuffer) -> LoudnessMap {
        let mut m = LoudnessMeter::new(buf.sample_rate);
        m.push(buf);
        m.finish()
    }

    fn range(&self, t0: f64, t1: f64) -> &[f32] {
        let a = ((t0.max(0.0) / WINDOW_S).floor() as usize).min(self.windows.len());
        let b = ((t1.max(0.0) / WINDOW_S).ceil() as usize).clamp(a, self.windows.len());
        &self.windows[a..b]
    }

    /// Loudness of 100 ms window `i`, LUFS.
    pub fn window_lufs(&self, i: usize) -> f32 {
        power_to_lufs(self.windows.get(i).copied().unwrap_or(0.0))
    }

    /// Gated integrated loudness (BS.1770-4, both gates) of `[t0, t1)`, LUFS. `None` if
    /// shorter than one 400 ms gating block or entirely below the absolute gate.
    pub fn gated_lufs(&self, t0: f64, t1: f64) -> Option<f32> {
        let w = self.range(t0, t1);
        if w.len() < 4 {
            return None;
        }
        let powers: Vec<bs1770::Power> = w.iter().map(|p| bs1770::Power(*p)).collect();
        let g = bs1770::gated_mean(bs1770::Windows100ms { inner: &powers[..] });
        let l = g.loudness_lkfs();
        (l.is_finite() && l > -70.0).then_some(l)
    }

    /// Short-term (3 s, ungated) loudness curve every `step_s` over the whole recording.
    pub fn curve(&self, step_s: f64) -> Vec<(f64, f32)> {
        let n = self.windows.len();
        let per = (step_s / WINDOW_S).round().max(1.0) as usize;
        (0..n)
            .step_by(per)
            .map(|i| {
                let a = i.saturating_sub(15);
                let b = (i + 15).min(n);
                let p = self.windows[a..b].iter().sum::<f32>() / (b - a).max(1) as f32;
                (i as f64 * WINDOW_S, power_to_lufs(p))
            })
            .collect()
    }
}

// ------------------------------------------------------------------ dead air

/// A stretch of near-silence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dropout {
    pub start_s: f64,
    pub end_s: f64,
    /// Quietest window, LUFS.
    pub floor_lufs: f32,
}

impl Dropout {
    pub fn len_s(&self) -> f64 {
        self.end_s - self.start_s
    }
}

/// A window counts as dead when it is this far below the local baseline…
pub const DEAD_AIR_BELOW_LU: f32 = 20.0;
/// …or below this absolute level.
pub const DEAD_AIR_FLOOR_LUFS: f32 = -60.0;
/// Shortest reportable dropout.
pub const DEAD_AIR_MIN_S: f64 = 1.0;

/// Dropouts of at least [`DEAD_AIR_MIN_S`] in `[t0, t1)`: runs of 100 ms windows more than
/// [`DEAD_AIR_BELOW_LU`] under `baseline_lufs` (or under [`DEAD_AIR_FLOOR_LUFS`]). Runs
/// that touch a recorder gap (`ignore`) are not the DJ's and are skipped.
pub fn dropouts(
    map: &LoudnessMap,
    t0: f64,
    t1: f64,
    baseline_lufs: f32,
    ignore: &[(f64, f64)],
) -> Vec<Dropout> {
    let threshold = (baseline_lufs - DEAD_AIR_BELOW_LU).max(DEAD_AIR_FLOOR_LUFS);
    let a = (t0.max(0.0) / WINDOW_S).floor() as usize;
    let b = ((t1 / WINDOW_S).ceil() as usize).min(map.windows.len());
    let mut out = Vec::new();
    let mut run: Option<(usize, f32)> = None;
    let close = |start: usize, end: usize, floor: f32, out: &mut Vec<Dropout>| {
        let d = Dropout {
            start_s: start as f64 * WINDOW_S,
            end_s: end as f64 * WINDOW_S,
            floor_lufs: floor,
        };
        let ours = !ignore
            .iter()
            .any(|(g0, g1)| d.start_s < *g1 + 0.2 && *g0 - 0.2 < d.end_s);
        if d.len_s() >= DEAD_AIR_MIN_S - 1e-9 && ours {
            out.push(d);
        }
    };
    for i in a..b {
        let l = map.window_lufs(i);
        let dead = l < threshold;
        run = match (run, dead) {
            (None, true) => Some((i, l)),
            (Some((s, f)), true) => Some((s, f.min(l))),
            (Some((s, f)), false) => {
                close(s, i, f, &mut out);
                None
            }
            (None, false) => None,
        };
    }
    if let Some((s, f)) = run {
        close(s, b, f, &mut out);
    }
    out
}

// ------------------------------------------------------------------ clipping

/// The engine's master soft clipper is transparent below this |sample|
/// (`wheelsync_audio::dsp::soft_clip`); anything above it was being limited.
pub const LIMITER_KNEE: f32 = 0.9;
/// |sample| at or above this is full scale.
pub const FULL_SCALE: f32 = 0.999;
/// Consecutive full-scale samples that count as a hard clip.
pub const CLIP_RUN: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClipStats {
    /// Share of 10 ms blocks in which the master limiter was working.
    pub limiter_fraction: f32,
    pub limiter_s: f64,
    /// Runs of ≥ [`CLIP_RUN`] consecutive full-scale samples (either channel).
    pub hard_clips: u32,
    /// Highest inter-sample peak (4× oversampled), dBTP.
    pub true_peak_dbtp: f32,
    /// Sample peak, dBFS.
    pub sample_peak_dbfs: f32,
}

/// 4× oversampling interpolator: windowed-sinc FIR, 8 taps per phase.
fn true_peak(buf: &AudioBuffer) -> f32 {
    const TAPS: i32 = 8;
    const UP: usize = 4;
    let kernel: Vec<[f32; TAPS as usize]> = (0..UP)
        .map(|p| {
            let frac = p as f64 / UP as f64;
            std::array::from_fn(|k| {
                let x = (k as i32 - TAPS / 2 + 1) as f64 - frac;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let w = 0.5 + 0.5 * (std::f64::consts::PI * x / (TAPS as f64 / 2.0 + 1.0)).cos();
                (sinc * w) as f32
            })
        })
        .collect();
    let frames = buf.frames();
    let mut peak = 0.0f32;
    for ch in 0..2 {
        let s = |i: i64| -> f32 {
            if i < 0 || i as usize >= frames {
                0.0
            } else {
                buf.samples[i as usize * 2 + ch]
            }
        };
        for n in 0..frames as i64 {
            peak = peak.max(s(n).abs());
            for k in kernel.iter().skip(1) {
                let mut y = 0.0;
                for (j, c) in k.iter().enumerate() {
                    y += c * s(n + j as i64 - TAPS as i64 / 2 + 1);
                }
                peak = peak.max(y.abs());
            }
        }
    }
    peak
}

pub fn clip_stats(buf: &AudioBuffer) -> ClipStats {
    let block = (buf.sample_rate as usize / 100).max(1);
    let frames = buf.frames();
    if frames == 0 {
        return ClipStats {
            true_peak_dbtp: -120.0,
            sample_peak_dbfs: -120.0,
            ..ClipStats::default()
        };
    }
    let (mut limited, mut blocks) = (0usize, 0usize);
    for c in buf.samples.chunks(block * 2) {
        blocks += 1;
        if c.iter().any(|s| s.abs() > LIMITER_KNEE) {
            limited += 1;
        }
    }
    let mut hard = 0u32;
    for ch in 0..2 {
        let mut run = 0usize;
        for f in 0..frames {
            if buf.samples[f * 2 + ch].abs() >= FULL_SCALE {
                run += 1;
                if run == CLIP_RUN {
                    hard += 1;
                }
            } else {
                run = 0;
            }
        }
    }
    let sample_peak = buf.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let db = |v: f32| 20.0 * v.max(1e-6).log10();
    ClipStats {
        limiter_fraction: limited as f32 / blocks.max(1) as f32,
        limiter_s: limited as f64 * block as f64 / buf.sample_rate as f64,
        hard_clips: hard,
        true_peak_dbtp: db(true_peak(buf)),
        sample_peak_dbfs: db(sample_peak),
    }
}

// ------------------------------------------------------------------ beat grids

/// A deck's beat grid in track time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackGrid {
    pub bpm: f64,
    pub offset_s: f64,
}

impl TrackGrid {
    pub fn beat_at(&self, pos_s: f64) -> f64 {
        (pos_s - self.offset_s) * self.bpm / 60.0
    }
    pub fn time_of_beat(&self, beat: f64) -> f64 {
        self.offset_s + beat * 60.0 / self.bpm
    }
}

/// Is the deck playing `track` without a jump between frames `i` and `i + 1`?
fn smooth_step(tl: &[TimelineFrame], i: usize, deck: usize, track: Option<u64>) -> bool {
    let (a, b) = (&tl[i].decks[deck], &tl[i + 1].decks[deck]);
    let dt = tl[i + 1].t_s - tl[i].t_s;
    let dp = b.position_s - a.position_s;
    a.playing
        && b.playing
        && a.track_id == track
        && b.track_id == track
        && dp > 0.0
        && dp < 3.0 * dt * a.tempo_ratio.max(0.05) as f64 + 1e-6
}

/// Recording times at which the deck's grid beats played within `[t0, t1)`, found by
/// inverting the (piecewise linear) playhead of the timeline. Seeks, loops and stops are
/// skipped.
pub fn deck_beat_times(
    tl: &[TimelineFrame],
    deck: usize,
    track: Option<u64>,
    grid: TrackGrid,
    t0: f64,
    t1: f64,
) -> Vec<f64> {
    let mut out = Vec::new();
    for i in 0..tl.len().saturating_sub(1) {
        if tl[i + 1].t_s < t0 || tl[i].t_s >= t1 || !smooth_step(tl, i, deck, track) {
            continue;
        }
        let (p0, p1) = (
            tl[i].decks[deck].position_s,
            tl[i + 1].decks[deck].position_s,
        );
        let (b0, b1) = (grid.beat_at(p0), grid.beat_at(p1));
        let mut k = b0.ceil();
        if k == b0 && i > 0 && smooth_step(tl, i - 1, deck, track) {
            k += 1.0; // counted at the end of the previous step
        }
        while k <= b1 {
            let pos = grid.time_of_beat(k);
            let t = tl[i].t_s + (pos - p0) / (p1 - p0) * (tl[i + 1].t_s - tl[i].t_s);
            if (t0..t1).contains(&t) {
                out.push(t);
            }
            k += 1.0;
        }
    }
    out
}

/// How late a deck's audio onsets land relative to its own stored grid, ms (positive =
/// the audio is behind the grid). Measured on a spectral-flux onset envelope of `audio`
/// (which starts at recording time `audio_start_s`) by sliding the predicted beat times
/// over ±60 ms. `None` when the beats don't stand out of the envelope (no clear onsets
/// near the grid — then the grid can't be checked).
pub fn grid_fit_ms(audio: &AudioBuffer, audio_start_s: f64, beats: &[f64]) -> Option<f64> {
    if beats.len() < 4 {
        return None;
    }
    let (lo, hi) = (beats[0] - 0.2, beats[beats.len() - 1] + 0.2);
    let env = spectral_flux(audio, lo - audio_start_s, hi - audio_start_s);
    fit_envelope(&env, audio_start_s, beats)
}

pub(crate) fn fit_envelope(env: &OnsetEnvelope, env_offset_s: f64, beats: &[f64]) -> Option<f64> {
    let score = |lag_ms: f64| -> f32 {
        beats
            .iter()
            .map(|b| env.at(b - env_offset_s + lag_ms / 1000.0))
            .sum()
    };
    let lags: Vec<(f64, f32)> = (-60..=60).map(|l| (l as f64, score(l as f64))).collect();
    let (best, best_score) = lags.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1))?;
    // Salience: the best alignment against what the envelope gives at random phases.
    let mean = env.mean() * beats.len() as f32;
    if best_score <= 0.0 || best_score < 2.0 * mean {
        return None;
    }
    Some(best)
}

/// Inter-deck beat offset through a blend, from the engine's playheads: for each timeline
/// frame in `[t0, t1)` where both decks play their tracks, how far the incoming deck's
/// beat lags the outgoing deck's nearest beat, ms (positive = incoming late), unwrapped
/// so accumulating drift stays continuous. `None` when the tempos are not related by
/// 1×/2×/½× within 4% (they were never matched).
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseTrack {
    /// (recording time, offset ms).
    pub points: Vec<(f64, f64)>,
    /// Effective BPM of the outgoing and incoming decks (median over the blend).
    pub bpm_out: f64,
    pub bpm_in: f64,
    /// The incoming tempo was compared at this multiple (½, 1 or 2).
    pub multiple: f64,
}

pub enum PhaseResult {
    Tracked(PhaseTrack),
    Unmatched { bpm_out: f64, bpm_in: f64 },
    NoData,
}

#[allow(clippy::too_many_arguments)]
pub fn phase_track(
    tl: &[TimelineFrame],
    out_deck: usize,
    out_track: Option<u64>,
    out_grid: TrackGrid,
    in_deck: usize,
    in_track: Option<u64>,
    in_grid: TrackGrid,
    t0: f64,
    t1: f64,
) -> PhaseResult {
    let frames: Vec<&TimelineFrame> = tl
        .iter()
        .filter(|f| f.t_s >= t0 && f.t_s < t1)
        .filter(|f| {
            let (o, i) = (&f.decks[out_deck], &f.decks[in_deck]);
            o.playing && i.playing && o.track_id == out_track && i.track_id == in_track
        })
        .collect();
    if frames.len() < 2 {
        return PhaseResult::NoData;
    }
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let bpm_out = median(
        frames
            .iter()
            .map(|f| out_grid.bpm * f.decks[out_deck].tempo_ratio as f64)
            .collect(),
    );
    let bpm_in = median(
        frames
            .iter()
            .map(|f| in_grid.bpm * f.decks[in_deck].tempo_ratio as f64)
            .collect(),
    );
    let ratio = bpm_in / bpm_out;
    let multiple = [0.5, 1.0, 2.0]
        .into_iter()
        .min_by(|a, b| (ratio / a).ln().abs().total_cmp(&(ratio / b).ln().abs()))
        .unwrap();
    if ((ratio / multiple) - 1.0).abs() > 0.04 {
        return PhaseResult::Unmatched { bpm_out, bpm_in };
    }
    let mut points = Vec::with_capacity(frames.len());
    let mut prev: Option<f64> = None;
    for f in frames {
        let pa = out_grid.beat_at(f.decks[out_deck].position_s);
        let pb = in_grid.beat_at(f.decks[in_deck].position_s) / multiple;
        let mut d = (pb - pa).rem_euclid(1.0);
        if d >= 0.5 {
            d -= 1.0;
        }
        if let Some(p) = prev {
            d += ((p - d) + 0.5).floor().max(-1e9); // unwrap towards the previous value
        }
        prev = Some(d);
        let beat_ms = 60_000.0 / (out_grid.bpm * f.decks[out_deck].tempo_ratio as f64);
        // pb behind pa (d < 0) means the incoming beats arrive later.
        points.push((f.t_s, -d * beat_ms));
    }
    PhaseResult::Tracked(PhaseTrack {
        points,
        bpm_out,
        bpm_in,
        multiple,
    })
}

/// Percentile (0..=1) of `v` (copied and sorted).
pub fn percentile(v: &[f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[((s.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize]
}

/// Median of a timeline quantity over `[t0, t1)`.
pub fn timeline_median(
    tl: &[TimelineFrame],
    t0: f64,
    t1: f64,
    f: impl Fn(&TimelineFrame) -> f64,
) -> Option<f64> {
    let v: Vec<f64> = tl
        .iter()
        .filter(|x| x.t_s >= t0 && x.t_s < t1)
        .map(f)
        .collect();
    (!v.is_empty()).then(|| percentile(&v, 0.5))
}

/// Timeline frame at (or just before) `t`.
pub fn frame_at(tl: &[TimelineFrame], t: f64) -> Option<&TimelineFrame> {
    let i = ((t / TIMELINE_STEP_S).floor().max(0.0) as usize).min(tl.len().checked_sub(1)?);
    tl.get(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32, seconds: f64, sr: u32) -> AudioBuffer {
        AudioBuffer {
            sample_rate: sr,
            samples: (0..(seconds * sr as f64) as usize)
                .flat_map(|i| {
                    let v = amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin();
                    [v, v]
                })
                .collect(),
        }
    }

    #[test]
    fn loudness_of_a_1k_sine_matches_bs1770() {
        // BS.1770: a 0 dBFS 1 kHz sine reads −3.01 LKFS in one channel, so the same sine
        // in both channels (summed power) reads 0 LUFS.
        let m = LoudnessMap::of(&sine(1000.0, 1.0, 5.0, 48_000));
        let l = m.gated_lufs(0.0, 5.0).unwrap();
        assert!(l.abs() < 0.1, "{l}");
        let m = LoudnessMap::of(&sine(1000.0, 0.5, 5.0, 48_000));
        assert!((m.gated_lufs(1.0, 4.0).unwrap() + 6.02).abs() < 0.1);
        assert_eq!(m.gated_lufs(1.0, 1.2), None);
        let silent = LoudnessMap::of(&sine(1000.0, 0.0, 2.0, 48_000));
        assert_eq!(silent.gated_lufs(0.0, 2.0), None);
        assert_eq!(silent.window_lufs(3), SILENCE_LUFS);
    }

    #[test]
    fn dropouts_find_gaps_over_a_second_and_skip_recorder_gaps() {
        let sr = 48_000;
        let mut buf = sine(440.0, 0.3, 20.0, sr);
        let mut mute = |a: f64, b: f64| {
            for s in &mut buf.samples[(a * sr as f64) as usize * 2..(b * sr as f64) as usize * 2] {
                *s = 0.0;
            }
        };
        mute(5.0, 9.0); // 4 s gap
        mute(12.0, 12.5); // too short
        mute(15.0, 17.0); // a recorder dropout
        let m = LoudnessMap::of(&buf);
        let base = m.gated_lufs(0.0, 5.0).unwrap();
        let d = dropouts(&m, 0.0, 20.0, base, &[(15.0, 17.0)]);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(
            (d[0].start_s - 5.0).abs() <= 0.11 && (d[0].len_s() - 4.0).abs() <= 0.21,
            "{d:?}"
        );
        assert_eq!(d[0].floor_lufs, SILENCE_LUFS);
        assert_eq!(dropouts(&m, 0.0, 20.0, base, &[(0.0, 20.0)]).len(), 0);
    }

    #[test]
    fn clip_stats_see_limiting_hard_clips_and_true_peaks() {
        let quiet = clip_stats(&sine(440.0, 0.5, 1.0, 48_000));
        assert_eq!(quiet.limiter_fraction, 0.0);
        assert_eq!(quiet.hard_clips, 0);
        assert!((quiet.true_peak_dbtp - (-6.02)).abs() < 0.2);
        // A hard-clipped sine: runs at full scale on every half cycle.
        let mut hot = sine(100.0, 2.0, 1.0, 48_000);
        for s in &mut hot.samples {
            *s = s.clamp(-1.0, 1.0);
        }
        let h = clip_stats(&hot);
        assert!(h.limiter_fraction > 0.95, "{h:?}");
        assert!(h.hard_clips >= 2 * 2 * 100 - 4, "{h:?}");
        // Inter-sample peak of a sine at fs/4 sampled off its crests reads above the samples.
        let sr = 48_000;
        let isp = AudioBuffer {
            sample_rate: sr,
            samples: (0..4800)
                .flat_map(|i| {
                    let v = 0.9
                        * (std::f32::consts::FRAC_PI_2 * i as f32 + std::f32::consts::FRAC_PI_4)
                            .sin();
                    [v, v]
                })
                .collect(),
        };
        let s = clip_stats(&isp);
        assert!(s.true_peak_dbtp > s.sample_peak_dbfs + 2.0, "{s:?}");
    }

    fn frames(tempo_b: f32, offset_b_s: f64, seconds: f64) -> Vec<TimelineFrame> {
        (0..(seconds / TIMELINE_STEP_S) as usize)
            .map(|i| {
                let t = i as f64 * TIMELINE_STEP_S;
                let mut f = TimelineFrame {
                    t_s: t,
                    ..TimelineFrame::default()
                };
                f.decks[0] = wheelsync_audio::DeckFrame {
                    track_id: Some(1),
                    playing: true,
                    position_s: 100.0 + t,
                    tempo_ratio: 1.0,
                    gain: 1.0,
                    ..Default::default()
                };
                f.decks[1] = wheelsync_audio::DeckFrame {
                    track_id: Some(2),
                    playing: true,
                    position_s: offset_b_s + t * tempo_b as f64,
                    tempo_ratio: tempo_b,
                    gain: 1.0,
                    ..Default::default()
                };
                f
            })
            .collect()
    }

    #[test]
    fn beat_times_invert_the_playhead() {
        let tl = frames(1.0, 0.0, 10.0);
        let g = TrackGrid {
            bpm: 120.0,
            offset_s: 0.1,
        };
        let b = deck_beat_times(&tl, 1, Some(2), g, 2.0, 5.0);
        // Beats at 0.1 + k/2 s of track time = recording time here.
        assert_eq!(b.len(), 6, "{b:?}");
        assert!(
            (b[0] - 2.1).abs() < 1e-9 && (b[5] - 4.6).abs() < 1e-9,
            "{b:?}"
        );
        // A paused deck has no beats.
        let mut paused = tl.clone();
        for f in &mut paused {
            f.decks[1].playing = false;
        }
        assert!(deck_beat_times(&paused, 1, Some(2), g, 2.0, 5.0).is_empty());
    }

    #[test]
    fn phase_track_measures_offset_and_drift_in_ms() {
        let g = TrackGrid {
            bpm: 120.0,
            offset_s: 0.0,
        };
        // Same tempo, incoming 20 ms behind (its playhead 20 ms earlier in its track).
        let PhaseResult::Tracked(p) = phase_track(
            &frames(1.0, 100.0 - 0.02, 8.0),
            0,
            Some(1),
            g,
            1,
            Some(2),
            g,
            0.0,
            8.0,
        ) else {
            panic!()
        };
        assert!(
            p.points.iter().all(|(_, ms)| (ms - 20.0).abs() < 1e-6),
            "{:?}",
            &p.points[..3]
        );
        // 1% fast: the incoming beat moves ahead by 10 ms per second.
        let PhaseResult::Tracked(p) = phase_track(
            &frames(1.01, 100.0, 8.0),
            0,
            Some(1),
            g,
            1,
            Some(2),
            g,
            0.0,
            8.0,
        ) else {
            panic!()
        };
        let last = p.points.last().unwrap();
        assert!((last.1 - (-10.0 * last.0 * 1.0)).abs() < 1.0, "{last:?}");
        assert!((p.bpm_in - 121.2).abs() < 1e-3 && p.multiple == 1.0);
        // Way off and not a half/double: unmatched.
        assert!(matches!(
            phase_track(
                &frames(1.2, 100.0, 4.0),
                0,
                Some(1),
                g,
                1,
                Some(2),
                g,
                0.0,
                4.0
            ),
            PhaseResult::Unmatched { .. }
        ));
        // Drift beyond half a beat stays continuous (unwrapped): 5% fast over 8 s = 400 ms.
        let g70 = TrackGrid {
            bpm: 120.0,
            offset_s: 0.0,
        };
        if let PhaseResult::Tracked(p) = phase_track(
            &frames(1.03, 100.0, 12.0),
            0,
            Some(1),
            g70,
            1,
            Some(2),
            g70,
            0.0,
            12.0,
        ) {
            let last = p.points.last().unwrap().1;
            assert!((last - (-30.0 * 11.95)).abs() < 2.0, "{last}");
        } else {
            panic!("3% is matched");
        }
        assert!(percentile(&[3.0, 1.0, 2.0], 0.5) == 2.0);
    }
}
