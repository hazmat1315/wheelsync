//! **Score any mix**: import a recording from any DJ app and score its transitions with
//! the same five axes, without Wheelsync having played it.
//!
//! * [`convert`] streams the file (wav, mp3, flac, ogg, m4a/aac) into the session's
//!   own 16-bit `mix.wav`, so playback, re-analysis and the rest of the coach treat it
//!   like a recording.
//! * **Tier 1** (always): transitions are found from the audio ([`novelty`]); dead air,
//!   gain match and clipping are measured exactly as for an in-app recording; beat drift,
//!   blend bar placement and keys are hedged estimates ([`hedged`]). Nothing per deck.
//! * **Tier 2** (when the user also selects the source tracks): each source is found in
//!   the recording ([`align`]); where two confidently aligned tracks meet, a per-track
//!   mixer timeline is rebuilt (playheads from onset-level alignment, levels fitted from
//!   band energies) and the transition is scored by the same code as an in-app session.
//!   Low confidence never guesses: those transitions stay Tier 1, and the report says
//!   which source wasn't used and why.

pub mod align;
pub mod frames;
pub mod hedged;
pub mod novelty;

use crate::SCORING_VERSION;
use crate::analyse::{AnalyseError, energy, read_window, transition};
use crate::measure::LoudnessMeter;
use crate::report::{
    Attribution, Axis, AxisReport, ImportSummary, MixedBy, SessionReport, SourceAlignment,
    TrackLabel, TransitionReport, weighted_overall,
};
use crate::score::{self, Ctx};
use crate::segment::{Segment, segment};
use crate::session::{ImportInfo, Session, SourceTrack, TrackRef, WAV_FILE};
use crate::wav::WavReader;
use align::{Alignment, MixIndex, SourceAudio};
use frames::{FrameExtractor, Frames, NB};
use std::path::Path;
use wheelsync_audio::output::{AudioSink, BitDepth, TIMELINE_STEP_S, TimelineFrame, WavWriter};
use wheelsync_audio::{AudioBuffer, DeckFrame, DecodeError};
use wheelsync_core::NUM_DECKS;

pub use wheelsync_library::KIND_IMPORTED;
/// Shortest recording worth importing, seconds.
pub const MIN_IMPORT_S: f64 = 60.0;
/// File types the importer reads (what the bundled decoder supports).
pub const AUDIO_EXTENSIONS: [&str; 7] = ["wav", "mp3", "flac", "ogg", "m4a", "aac", "mp4"];
/// Synthetic track ids for source files outside the library (never stored).
const SYNTH_ID_BASE: u64 = 1 << 62;
/// Mix tempo regions, seconds.
const TEMPO_REGION_S: f64 = 30.0;
/// A Tier 1 change this close (s) to an attributed transition is the same transition.
const SAME_TRANSITION_S: f64 = 20.0;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("{0}")]
    Decode(#[from] DecodeError),
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("the recording is {0:.0} s long; import at least a minute")]
    TooShort(f64),
    #[error("the sample rate changed inside the file")]
    RateChanged,
}

/// Is this a file the importer can read (by extension)?
pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Where the import/analysis is (for a progress line).
pub type Progress<'a> = &'a (dyn Fn(&str) + Sync);

/// The converted recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Converted {
    pub sample_rate: u32,
    pub bits: BitDepth,
    pub duration_s: f64,
}

/// Stream `src` into `dir/mix.wav` (16-bit PCM at the file's own rate).
pub fn convert(src: &Path, dir: &Path, progress: Progress) -> Result<Converted, ImportError> {
    std::fs::create_dir_all(dir)?;
    let out = dir.join(WAV_FILE);
    let mut writer: Option<WavWriter> = None;
    let mut rate_changed = false;
    let mut last_report = 0u64;
    let rate = wheelsync_audio::decode_file_chunked(src, |b| {
        let w = match &mut writer {
            Some(w) => w,
            None => match WavWriter::create(&out, b.sample_rate, BitDepth::Pcm16) {
                Ok(w) => writer.insert(w),
                Err(_) => return,
            },
        };
        if w.sample_rate() != b.sample_rate {
            rate_changed = true;
            return;
        }
        w.write(&b.samples);
        let secs = w.frames() / w.sample_rate().max(1) as u64;
        if secs >= last_report + 60 {
            last_report = secs;
            progress(&format!(
                "Converting… {}",
                crate::report::clock(secs as f64)
            ));
        }
    })?;
    if rate_changed {
        return Err(ImportError::RateChanged);
    }
    let w = writer.ok_or(DecodeError::NoAudio)?;
    let frames = w.finish()?;
    let duration_s = frames as f64 / rate.max(1) as f64;
    if duration_s < MIN_IMPORT_S {
        let _ = std::fs::remove_file(&out);
        return Err(ImportError::TooShort(duration_s));
    }
    Ok(Converted {
        sample_rate: rate,
        bits: BitDepth::Pcm16,
        duration_s,
    })
}

/// The session of an imported recording (saved in `dir`, which holds `mix.wav`).
pub fn session(dir: &Path, c: Converted, info: ImportInfo) -> Session {
    Session {
        dir: dir.to_owned(),
        sample_rate: c.sample_rate,
        bits: c.bits,
        duration_s: c.duration_s,
        timeline: vec![],
        gaps: vec![],
        tracks: vec![],
        events: vec![],
        reached_limit: false,
        import: Some(info),
    }
}

/// One source, decoded and analysed, with where it was found.
struct Found {
    track: TrackRef,
    label: String,
    library_id: Option<u64>,
    audio: SourceAudio,
    alignment: Alignment,
}

fn prepare_source(i: usize, s: &SourceTrack) -> Result<(TrackRef, SourceAudio), DecodeError> {
    let audio = wheelsync_audio::decode_file(&s.path)?;
    let id = s.library_id.unwrap_or(SYNTH_ID_BASE + i as u64);
    let p = wheelsync_audio::engine::prepare_buffer(
        audio,
        id,
        &s.title,
        &s.artist,
        wheelsync_audio::AnalysisSource::Detect {
            bpm: None,
            key: None,
        },
    );
    let audio = std::sync::Arc::try_unwrap(p.audio).unwrap_or_else(|a| (*a).clone());
    let features = wheelsync_audio::features::compute(&audio, &p.meta.analysis());
    let track = TrackRef::from_meta(&p.meta, Some(&features));
    let bpm = track.bpm.map(|b| b as f64);
    Ok((track, SourceAudio::new(audio, bpm)))
}

/// Least-squares non-negative weights `w` with `mix ≈ Σ w_j · src_j` per band, each band's
/// error relative to the mix's level there (so quiet bands count). Tries every subset of
/// the (at most 3) sources and keeps the best all-non-negative fit.
fn fit_levels(mix: &[f32; NB], srcs: &[[f32; NB]]) -> Vec<f64> {
    let k = srcs.len();
    let mut best: (f64, Vec<f64>) = (f64::MAX, vec![0.0; k]);
    for mask in 1u32..(1 << k) {
        let idx: Vec<usize> = (0..k).filter(|j| mask & (1 << j) != 0).collect();
        let m = idx.len();
        // Normal equations A^T A w = A^T b, rows scaled by 1 / (mix_b + ε).
        let mut ata = vec![vec![0.0f64; m]; m];
        let mut atb = vec![0.0f64; m];
        for b in 0..NB {
            let s = 1.0 / (mix[b] as f64 + 1e-7);
            for (p, &jp) in idx.iter().enumerate() {
                let ap = srcs[jp][b] as f64 * s;
                atb[p] += ap * mix[b] as f64 * s;
                for (q, &jq) in idx.iter().enumerate() {
                    ata[p][q] += ap * srcs[jq][b] as f64 * s;
                }
            }
        }
        let Some(w) = solve(ata, atb) else { continue };
        if w.iter().any(|x| *x < 0.0) {
            continue;
        }
        let mut full = vec![0.0; k];
        for (p, &j) in idx.iter().enumerate() {
            full[j] = w[p];
        }
        let err: f64 = (0..NB)
            .map(|b| {
                let s = 1.0 / (mix[b] as f64 + 1e-7);
                let pred: f64 = (0..k).map(|j| full[j] * srcs[j][b] as f64).sum();
                ((mix[b] as f64 - pred) * s).powi(2)
            })
            .sum();
        if err < best.0 {
            best = (err, full);
        }
    }
    best.1
}

/// Gaussian elimination with partial pivoting (tiny systems).
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).max_by(|x, y| a[*x][c].abs().total_cmp(&a[*y][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        for r in c + 1..n {
            let f = a[r][c] / a[c][c];
            for k in c..n {
                a[r][k] -= f * a[c][k];
            }
            b[r] -= f * b[c];
        }
    }
    let mut x = vec![0.0; n];
    for r in (0..n).rev() {
        let s: f64 = (r + 1..n).map(|k| a[r][k] * x[k]).sum();
        x[r] = (b[r] - s) / a[r][r];
    }
    Some(x)
}

fn src_power(f: &Found, t: f64) -> [f32; NB] {
    let pos = f.alignment.position(t);
    let fr = &f.audio.frames;
    if pos < 0.0 || pos > fr.duration_s() {
        return [0.0; NB];
    }
    fr.power[fr.index(pos)]
}

/// Each used track's level per recording frame (0.1 s): fitted, smoothed, and scaled so
/// the track playing alone sits at 1.
fn levels(mix: &Frames, used: &[&Found]) -> Vec<Vec<f32>> {
    let n = mix.len();
    let hop = mix.hop_s;
    let mut w = vec![vec![0.0f32; n]; used.len()];
    for i in 0..n {
        let t = i as f64 * hop;
        let active: Vec<usize> = (0..used.len())
            .filter(|j| used[*j].alignment.heard(t))
            .take(3)
            .collect();
        if active.is_empty() {
            continue;
        }
        let srcs: Vec<[f32; NB]> = active.iter().map(|j| src_power(used[*j], t)).collect();
        let fit = fit_levels(&mix.power[i], &srcs);
        for (p, j) in active.iter().enumerate() {
            w[*j][i] = fit[p] as f32;
        }
    }
    let r = (0.5 / hop) as usize;
    w.iter()
        .enumerate()
        .map(|(j, row)| {
            // Median ±0.5 s.
            let sm: Vec<f32> = (0..n)
                .map(|i| {
                    let mut s = row[i.saturating_sub(r)..(i + r + 1).min(n)].to_vec();
                    s.sort_by(f32::total_cmp);
                    s[s.len() / 2]
                })
                .collect();
            let solo: Vec<f32> = (0..n)
                .filter(|i| {
                    let t = *i as f64 * hop;
                    used[j].alignment.heard(t)
                        && (0..used.len()).all(|o| o == j || !used[o].alignment.heard(t))
                        && sm[*i] > 0.0
                })
                .map(|i| sm[i])
                .collect();
            let mut base = if solo.len() >= 20 {
                solo
            } else {
                sm.iter().copied().filter(|v| *v > 0.0).collect()
            };
            base.sort_by(f32::total_cmp);
            let norm = base.get(base.len() / 2).copied().unwrap_or(1.0).max(1e-9);
            sm.iter().map(|v| (v / norm).max(0.0).sqrt()).collect()
        })
        .collect()
}

/// Rebuild a per-deck mixer timeline from the aligned tracks (module docs).
fn timeline(mix: &Frames, used: &[&Found], duration_s: f64) -> Vec<TimelineFrame> {
    let lv = levels(mix, used);
    // Decks: alternate in order of entry; a deck is reused once its track has finished.
    let mut order: Vec<usize> = (0..used.len()).collect();
    order.sort_by(|a, b| {
        let s = |j: usize| used[j].alignment.span.map_or(f64::MAX, |s| s.0);
        s(*a).total_cmp(&s(*b))
    });
    let mut deck_of = vec![usize::MAX; used.len()];
    let mut free_at = [f64::MIN; NUM_DECKS];
    let mut last_deck = 1usize;
    for j in order {
        let (s, e) = used[j].alignment.span.unwrap_or((0.0, 0.0));
        let pick = (0..NUM_DECKS)
            .filter(|d| free_at[*d] <= s)
            .min_by_key(|d| (*d == last_deck) as u8)
            .or_else(|| (0..NUM_DECKS).find(|d| *d != last_deck));
        if let Some(d) = pick {
            deck_of[j] = d;
            free_at[d] = e;
            last_deck = d;
        }
    }
    let steps = (duration_s / TIMELINE_STEP_S) as usize;
    (0..steps)
        .map(|k| {
            let t = k as f64 * TIMELINE_STEP_S;
            let mi = mix.index(t);
            let decks: [DeckFrame; NUM_DECKS] = std::array::from_fn(|d| {
                // The track on this deck now, else the last one it played.
                let mine: Vec<usize> = (0..used.len()).filter(|j| deck_of[*j] == d).collect();
                let cur = mine
                    .iter()
                    .copied()
                    .find(|j| used[*j].alignment.heard(t))
                    .or_else(|| {
                        mine.iter()
                            .copied()
                            .filter(|j| used[*j].alignment.span.is_some_and(|s| s.1 < t))
                            .max_by(|a, b| {
                                let e = |j: usize| used[j].alignment.span.unwrap().1;
                                e(*a).total_cmp(&e(*b))
                            })
                    });
                let Some(j) = cur else {
                    return DeckFrame::default();
                };
                let f = used[j];
                let heard = f.alignment.heard(t);
                let g = if heard { lv[j][mi] } else { 0.0 };
                let amp = src_power(f, t).iter().sum::<f32>().sqrt() * std::f32::consts::SQRT_2;
                DeckFrame {
                    track_id: Some(f.track.track_id),
                    playing: heard,
                    position_s: f.alignment.position(t),
                    tempo_ratio: f.alignment.speed(t) as f32,
                    gain: g.min(1.0),
                    // Unknown for another app's mix; the scorers don't quote them.
                    trim_db: 0.0,
                    eq_low_db: 0.0,
                    peak: g * amp,
                }
            });
            TimelineFrame {
                t_s: t,
                master_peak: mix
                    .power
                    .get(mi)
                    .map_or(0.0, |p| p.iter().sum::<f32>().sqrt()),
                decks,
            }
        })
        .collect()
}

/// Stream the recording once: loudness, frame features, tempo per region.
fn listen(
    wav: &mut WavReader,
) -> Result<(crate::measure::LoudnessMap, Frames, Vec<f64>), AnalyseError> {
    let sr = wav.sample_rate;
    let mut meter = LoudnessMeter::new(sr);
    let mut ext = FrameExtractor::new(sr);
    let mut bpms = Vec::new();
    let mut region = AudioBuffer {
        sample_rate: sr,
        samples: Vec::new(),
    };
    let region_frames = (TEMPO_REGION_S * sr as f64) as usize;
    wav.for_each_chunk(sr as u64 * 10, |b| {
        meter.push(b);
        ext.push(b);
        region.samples.extend_from_slice(&b.samples);
        if region.frames() >= region_frames {
            if let Some(g) = wheelsync_audio::analysis::estimate_beats(&region) {
                bpms.push(g.bpm as f64);
            }
            region.samples.clear();
        }
    })?;
    Ok((meter.finish(), ext.finish(), bpms))
}

/// The audio-only (Tier 1) card of a transition.
fn audio_transition(ctx: &Ctx, weights: &[u8; 5]) -> TransitionReport {
    let seg = ctx.seg;
    let axes: Vec<AxisReport> = Axis::ALL
        .into_iter()
        .map(|a| match a {
            Axis::DeadAir => score::dead_air(ctx),
            Axis::GainMatch => score::gain_match(ctx),
            Axis::Clipping => score::clipping(ctx),
            Axis::BeatDrift => hedged::estimated_beat_drift(ctx),
            Axis::PhraseAlignment => hedged::audio_phrase(ctx),
        })
        .map(|mut a| {
            if a.metrics.is_object() {
                a.metrics["attribution"] = serde_json::json!("none");
            }
            a
        })
        .collect();
    let keys = hedged::audio_key_check(ctx);
    TransitionReport {
        index: seg.index,
        start_s: seg.start_s,
        end_s: seg.end_s,
        crossover_s: seg.crossover_s,
        from_deck: seg.from_deck,
        to_deck: seg.to_deck,
        from_track: TrackLabel {
            id: None,
            label: String::new(),
        },
        to_track: TrackLabel {
            id: None,
            label: String::new(),
        },
        blend: seg.blend,
        mixed_by: MixedBy::Imported,
        overall: weighted_overall(&axes, weights),
        axes,
        key_warning: keys.0,
        key_check: keys.1,
        drift_point_s: None,
        from_position_s: None,
        to_position_s: None,
        attribution: Attribution::AudioOnly,
    }
}

/// Analyse an imported recording (module docs). `progress` gets a short line per stage.
pub fn analyse_imported(
    session: &Session,
    weights: &[u8; 5],
    progress: Progress,
) -> Result<SessionReport, AnalyseError> {
    let info = session.import.clone().unwrap_or(ImportInfo {
        file_name: String::new(),
        original_path: Default::default(),
        sources: vec![],
    });
    let mut wav = WavReader::open(&session.wav_path())?;
    progress("Listening to the mix…");
    let (loudness, mix_frames, region_bpms) = listen(&mut wav)?;
    let duration = session
        .duration_s
        .min(wav.duration_s())
        .max(mix_frames.duration_s());
    progress("Finding transitions…");
    let changes = novelty::detect(&mix_frames, &loudness);
    let t1 = novelty::segments(&changes, duration);

    // Tier 2: find each source.
    let mut index = MixIndex::new(mix_frames.clone(), region_bpms);
    let mut found: Vec<Found> = Vec::new();
    let mut summaries: Vec<SourceAlignment> = Vec::new();
    for (i, s) in info.sources.iter().enumerate() {
        progress(&format!("Finding “{}” in the mix…", s.label()));
        let (track, audio) = match prepare_source(i, s) {
            Ok(x) => x,
            Err(e) => {
                summaries.push(SourceAlignment {
                    label: s.label(),
                    confidence: 0.0,
                    used: false,
                    span_s: None,
                    tempo_ratio: None,
                    reason: Some(format!("couldn't read the file ({e})")),
                });
                continue;
            }
        };
        let alignment = align::align(&mut index, &mut wav, &audio)?;
        summaries.push(SourceAlignment {
            label: s.label(),
            confidence: (alignment.confidence * 100.0).round() / 100.0,
            used: alignment.used(),
            span_s: alignment.span,
            tempo_ratio: Some((alignment.ratio * 10_000.0).round() / 10_000.0),
            reason: alignment.reason.clone(),
        });
        found.push(Found {
            track,
            label: s.label(),
            library_id: s.library_id,
            audio,
            alignment,
        });
    }
    let used: Vec<&Found> = found.iter().filter(|f| f.alignment.used()).collect();
    let mut notes: Vec<String> = Vec::new();
    let mut cards: Vec<TransitionReport> = Vec::new();
    let mut attributed: Vec<(f64, f64)> = Vec::new();

    if used.len() >= 2 {
        progress("Scoring the aligned transitions…");
        let tl = timeline(&mix_frames, &used, duration);
        let aligned = Session {
            timeline: tl,
            tracks: used.iter().map(|f| f.track.clone()).collect(),
            ..session.clone()
        };
        let by_id = |id: Option<u64>| used.iter().find(|f| Some(f.track.track_id) == id);
        for seg in segment(&aligned.timeline) {
            let (Some(fo), Some(fi)) = (by_id(seg.from_track), by_id(seg.to_track)) else {
                continue;
            };
            // Both tracks must still match where they are said to play.
            let mean_presence = |f: &Found, a: f64, b: f64| {
                let n = ((b - a) / 0.5).max(1.0) as usize;
                (0..n)
                    .map(|k| f.alignment.presence_at(a + k as f64 * 0.5))
                    .sum::<f32>()
                    / n as f32
            };
            let ok_out = mean_presence(fo, seg.pre.0, seg.crossover_s) >= 0.8 * align::PRESENT;
            let ok_in = mean_presence(fi, seg.crossover_s, seg.post.1) >= 0.8 * align::PRESENT;
            if !(ok_out && ok_in) {
                notes.push(format!(
                    "The change from “{}” to “{}” around {} didn't match the source files \
                     closely enough to attribute; it is scored from the audio only.",
                    fo.label,
                    fi.label,
                    crate::report::clock(seg.crossover_s)
                ));
                continue;
            }
            let (audio, a) = read_window(&mut wav, &seg)?;
            let ctx = Ctx {
                session: &aligned,
                seg: &seg,
                loudness: &loudness,
                audio: &audio,
                audio_start_s: a,
            };
            let mut card = transition(&ctx, weights);
            card.mixed_by = MixedBy::Imported;
            card.attribution = Attribution::Aligned {
                confidence: fo.alignment.confidence.min(fi.alignment.confidence),
            };
            for (lbl, f) in [(&mut card.from_track, fo), (&mut card.to_track, fi)] {
                *lbl = TrackLabel {
                    id: f.library_id,
                    label: f.label.clone(),
                };
            }
            attributed.push((seg.start_s, seg.end_s));
            cards.push(card);
        }
    } else if !info.sources.is_empty() {
        notes.push(if used.len() == 1 {
            "Only one source track was found confidently, and attribution needs both sides \
             of a transition; every transition is scored from the audio only."
                .into()
        } else {
            "None of the source tracks could be found confidently in the recording; every \
             transition is scored from the audio only."
                .into()
        });
    }

    // Tier 1 for the rest.
    progress("Scoring from the audio…");
    let mut inside = 0usize;
    let mut kept: Vec<Segment> = Vec::new();
    for seg in t1 {
        let near_attributed = attributed.iter().any(|(s, e)| {
            seg.crossover_s >= s - SAME_TRANSITION_S && seg.crossover_s <= e + SAME_TRANSITION_S
        });
        if near_attributed {
            continue;
        }
        // A change inside one aligned track (a breakdown), with nothing else playing.
        let (a, b) = (seg.start_s - 10.0, seg.end_s + 10.0);
        let sole = used.iter().find(|f| {
            f.alignment.heard(a)
                && f.alignment.heard(b)
                && (0..=((b - a) / 0.5) as usize)
                    .all(|k| f.alignment.presence_at(a + k as f64 * 0.5) >= align::PRESENT)
        });
        if let Some(f) = sole
            && used
                .iter()
                .all(|o| std::ptr::eq(*o, *f) || !(o.alignment.heard(a) || o.alignment.heard(b)))
        {
            inside += 1;
            continue;
        }
        kept.push(seg);
    }
    if inside > 0 {
        notes.push(format!(
            "{inside} change{} in the sound happened inside one aligned track (it kept \
             playing), so {} not counted as a transition.",
            if inside == 1 { "" } else { "s" },
            if inside == 1 { "it is" } else { "they are" }
        ));
    }
    let bare = Session {
        timeline: vec![],
        tracks: vec![],
        ..session.clone()
    };
    for seg in &kept {
        let (audio, a) = read_window(&mut wav, seg)?;
        let ctx = Ctx {
            session: &bare,
            seg,
            loudness: &loudness,
            audio: &audio,
            audio_start_s: a,
        };
        cards.push(audio_transition(&ctx, weights));
    }
    cards.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
    // Sections between transitions are numbered; aligned tracks keep their names.
    let section = |k: usize| TrackLabel {
        id: None,
        label: format!("Track {k}"),
    };
    let names: Vec<(TrackLabel, TrackLabel)> = cards
        .iter()
        .map(|c| (c.from_track.clone(), c.to_track.clone()))
        .collect();
    // A neighbour's aligned name is only inherited when that track is measurably present on
    // this side of the change; otherwise the side stays a numbered section (no guessing).
    let confirmed = |l: &TrackLabel, a: f64, b: f64| {
        !l.label.is_empty()
            && used.iter().any(|f| {
                f.label == l.label && {
                    let n = ((b - a) / 0.5).max(1.0) as usize;
                    let mean = (0..n)
                        .map(|k| f.alignment.presence_at(a + k as f64 * 0.5))
                        .sum::<f32>()
                        / n as f32;
                    mean >= 0.8 * align::PRESENT
                }
            })
    };
    for (i, c) in cards.iter_mut().enumerate() {
        c.index = i;
        if c.from_track.label.is_empty() {
            c.from_track = match i.checked_sub(1).map(|p| &names[p].1) {
                Some(t) if confirmed(t, c.start_s, c.crossover_s) => t.clone(),
                _ => section(i + 1),
            };
        }
        if c.to_track.label.is_empty() {
            c.to_track = match names.get(i + 1) {
                Some((f, _)) if confirmed(f, c.crossover_s, c.end_s) => f.clone(),
                _ => section(i + 2),
            };
        }
    }
    let overall = {
        let v: Vec<f32> = cards.iter().filter_map(|t| t.overall).collect();
        (!v.is_empty()).then(|| (v.iter().sum::<f32>() / v.len() as f32 * 10.0).round() / 10.0)
    };
    let (energy, energy_notes) = energy(&loudness);
    let tier = if cards
        .iter()
        .any(|c| matches!(c.attribution, Attribution::Aligned { .. }))
    {
        2
    } else {
        1
    };
    if tier == 1 && !cards.is_empty() {
        notes.insert(
            0,
            "Transitions were found from changes in the sound, so a long breakdown inside a \
             track can show up as one, and a very smooth blend can be missed."
                .into(),
        );
    }
    Ok(SessionReport {
        scoring_version: SCORING_VERSION,
        duration_s: duration,
        transitions: cards,
        overall,
        energy,
        energy_notes,
        notes,
        import: Some(ImportSummary {
            file_name: info.file_name,
            tier,
            sources: summaries,
        }),
    })
}

#[cfg(test)]
mod tests;
