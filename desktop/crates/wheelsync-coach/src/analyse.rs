//! The analysis pipeline: session → loudness map (one streaming pass) → transitions →
//! per-transition audio reads → five axes + key check → report. Deterministic: the same
//! session always gives the same report.

use crate::SCORING_VERSION;
use crate::measure::{LoudnessMap, LoudnessMeter, frame_at};
use crate::report::{
    Axis, AxisReport, MixedBy, SessionReport, TrackLabel, TransitionReport, clock, weighted_overall,
};
use crate::score::{self, Ctx};
use crate::segment::{Segment, segment};
use crate::session::Session;
use crate::wav::{WavError, WavReader};

/// Energy curve resolution, seconds.
pub const ENERGY_STEP_S: f64 = 30.0;
/// An energy point this far under the set median is noted as a dip.
const ENERGY_DIP_LU: f32 = 6.0;
/// Audio read around each transition window, seconds.
const READ_MARGIN_S: f64 = 1.0;

#[derive(Debug, thiserror::Error)]
pub enum AnalyseError {
    #[error("recording: {0}")]
    Wav(#[from] WavError),
}

/// Default axis weights (all equal).
pub const DEFAULT_WEIGHTS: [u8; 5] = [1; 5];

/// The recording around a transition (pre context, window, post context, plus a margin):
/// the audio and the recording time it starts at.
pub(crate) fn read_window(
    wav: &mut WavReader,
    seg: &Segment,
) -> Result<(wheelsync_audio::AudioBuffer, f64), AnalyseError> {
    let a = seg.pre.0 - READ_MARGIN_S;
    let b = seg
        .post
        .1
        .min(seg.start_s.max(seg.pre.1) + 2.0 * 180.0)
        .max(seg.end_s)
        + READ_MARGIN_S;
    let a = a.max(0.0);
    Ok((wav.read_region(a, b)?, a))
}

/// Analyse a session: a Wheelsync recording, or an imported one (see [`crate::import`]).
pub fn analyse(session: &Session, weights: &[u8; 5]) -> Result<SessionReport, AnalyseError> {
    if session.import.is_some() {
        return crate::import::analyse_imported(session, weights, &|_| {});
    }
    let mut wav = WavReader::open(&session.wav_path())?;
    let mut meter = LoudnessMeter::new(wav.sample_rate);
    wav.for_each_chunk(wav.sample_rate as u64 * 10, |b| meter.push(b))?;
    let loudness = meter.finish();
    let segs = segment(&session.timeline);
    let mut transitions = Vec::with_capacity(segs.len());
    for seg in &segs {
        let (audio, a) = read_window(&mut wav, seg)?;
        let ctx = Ctx {
            session,
            seg,
            loudness: &loudness,
            audio: &audio,
            audio_start_s: a,
        };
        transitions.push(transition(&ctx, weights));
    }
    let overall = {
        let v: Vec<f32> = transitions.iter().filter_map(|t| t.overall).collect();
        (!v.is_empty()).then(|| (v.iter().sum::<f32>() / v.len() as f32 * 10.0).round() / 10.0)
    };
    let (energy, energy_notes) = energy(&loudness);
    let mut notes = Vec::new();
    if !session.gaps.is_empty() {
        let lost: f64 = session.gaps.iter().map(|(a, b)| b - a).sum();
        notes.push(format!(
            "The recorder fell behind {} time{} ({lost:.1} s lost, recorded as silence); \
             those stretches are not scored.",
            session.gaps.len(),
            if session.gaps.len() == 1 { "" } else { "s" }
        ));
    }
    if session.reached_limit {
        notes.push("Recording stopped at the length limit (Settings → Coach).".into());
    }
    Ok(SessionReport {
        scoring_version: SCORING_VERSION,
        duration_s: session.duration_s,
        transitions,
        overall,
        energy,
        energy_notes,
        notes,
        import: None,
    })
}

fn mixed_by(ctx: &Ctx) -> MixedBy {
    let s = ctx.seg;
    let (mut human, mut auto) = (false, false);
    for e in &ctx.session.events {
        if e.t_s >= s.start_s - 15.0 && e.t_s <= s.end_s + 1.0 && e.kind != "headphone_cue" {
            if e.human {
                human = true;
            } else {
                auto = true;
            }
        }
    }
    match (human, auto) {
        (true, true) => MixedBy::Both,
        (true, false) => MixedBy::Human,
        (false, true) => MixedBy::AutoDj,
        (false, false) => MixedBy::Unknown,
    }
}

fn label(session: &Session, id: Option<u64>) -> TrackLabel {
    TrackLabel {
        id,
        label: session
            .track(id)
            .map(|t| t.label())
            .unwrap_or_else(|| id.map_or("empty deck".into(), |i| format!("track #{i}"))),
    }
}

pub(crate) fn transition(ctx: &Ctx, weights: &[u8; 5]) -> TransitionReport {
    let seg: &Segment = ctx.seg;
    let (drift, drift_point) = score::beat_drift(ctx);
    let axes: Vec<AxisReport> = Axis::ALL
        .into_iter()
        .map(|a| match a {
            Axis::DeadAir => score::dead_air(ctx),
            Axis::GainMatch => score::gain_match(ctx),
            Axis::Clipping => score::clipping(ctx),
            Axis::BeatDrift => drift.clone(),
            Axis::PhraseAlignment => score::phrase_alignment(ctx),
        })
        .collect();
    let tl = &ctx.session.timeline;
    let pos = |deck: usize| frame_at(tl, seg.start_s).map(|f| f.decks[deck].position_s);
    let keys = score::key_check(ctx);
    TransitionReport {
        index: seg.index,
        start_s: seg.start_s,
        end_s: seg.end_s,
        crossover_s: seg.crossover_s,
        from_deck: seg.from_deck,
        to_deck: seg.to_deck,
        from_track: label(ctx.session, seg.from_track),
        to_track: label(ctx.session, seg.to_track),
        blend: seg.blend,
        mixed_by: mixed_by(ctx),
        overall: weighted_overall(&axes, weights),
        axes,
        key_warning: keys.0,
        key_check: keys.1,
        drift_point_s: drift_point.filter(|_| drift.fault),
        from_position_s: pos(seg.from_deck.index()),
        to_position_s: pos(seg.to_deck.index()),
        attribution: crate::report::Attribution::Engine,
    }
}

/// Descriptive energy: short-term loudness every [`ENERGY_STEP_S`], plus where it dipped
/// well under the set's median (dead air is excluded — that has its own axis).
pub(crate) fn energy(map: &LoudnessMap) -> (Vec<(f64, f32)>, Vec<String>) {
    let curve: Vec<(f64, f32)> = map
        .curve(ENERGY_STEP_S)
        .into_iter()
        .map(|(t, l)| (t, (l * 10.0).round() / 10.0))
        .collect();
    let audible: Vec<f32> = curve.iter().map(|p| p.1).filter(|l| *l > -50.0).collect();
    if audible.len() < 3 {
        return (curve, vec![]);
    }
    let mut sorted = audible.clone();
    sorted.sort_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    let notes = curve
        .iter()
        .filter(|(_, l)| *l > -50.0 && *l < median - ENERGY_DIP_LU)
        .map(|(t, l)| {
            format!(
                "Energy dipped at {} ({:.0} LU under the set's median of {median:.0} LUFS).",
                clock(*t),
                median - l
            )
        })
        .collect();
    (curve, notes)
}
