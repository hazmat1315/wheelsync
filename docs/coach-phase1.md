# Mix Coach Phase 1: build notes (feature subset)

Branch `coach/phase1`. Builds the Phase 1 items from `coach-spec.md` §2 that don't need
owner accounts. Scoring is unchanged (`SCORING_VERSION` 1); everything new reads the
Phase 0 reports.

## What was built

| Spec | Feature | Logic (tested) | UI |
|---|---|---|---|
| 1.1 | Guided first mix | `wheelsync-coach/src/guided.rs`: pair picker, phrase countdown, step state machine, step copy from curriculum lessons + onboarding | `ui/src/coach_view/tutorial.rs`: floating card over the decks |
| 1.2 | Drills: loop, tempo ladder, blind | `wheelsync-coach/src/drill.rs`: plans, per-rep re-cue events, per-rep scoring from the normal report | `ui/src/coach_view/drills.rs`: picker + rep runner; BPM/tempo readouts hidden in `app.rs` during blind drills |
| 1.3 | Progress dashboard | `wheelsync-coach/src/progress.rs`: per-axis trends, bests, recent, weakest axis, streaks, pair history | `ui/src/coach_view/progress_view.rs` |
| 1.4 | Recording library search | `Library::search_sessions(SessionFilter)` (date, track pair, track, score band, kind) | `ui/src/coach_view/filters.rs` |
| 1.5 | Export v1 | Markdown gains set-score band, coach tips, drill table; `wheelsync-coach/src/pdf.rs` writes PDF with no dependency; `practice::share_text` | "Export MD + PDF", per-transition "Copy" |
| — | Content wiring | `wheelsync-coach/src/content.rs`: embeds `content/coach/*.toml`, severity calibration, context + template vars | Content tip cards on every transition |

Storage: library schema **v8** adds `sessions.kind` (`free`, `guided`, `loop`,
`tempo_ladder`, `blind`) and `sessions.drill_json` (the plan and rep marks), plus two
indexes. Drills and the guided mix are normal recordings with a shorter minimum length
(30 s instead of 2 min).

### How a drill runs
One recording per drill. Each rep the app re-cues both decks as **automation** (so the
event log keeps re-cues apart from the learner's moves) and stores the rep's start time.
After analysis, each rep is the first outgoing → incoming transition inside its window;
the re-cue cuts back to deck A are ignored. Loop reps are scored on the transition's
overall score; tempo-ladder and blind reps on beat drift (see opinion question 1).

### Severity calibration
`scale.toml` suggests one band set for every axis; Phase 0's scorers aren't linear the
same way per axis, so `content.rs` anchors each axis's bands at the measurements the copy
was written for (table at the top of that file, asserted against Phase 0's constants).
Two rules on top: a Phase 0 fault never gets a "none" tip, and the content's
by-definition `bad` cases (full-scale clipping, incoming off the bar grid) escalate.

Tip selection only ever describes what was measured: the context's tip, else the band's
`general` tip, else the same context from the other fault band. If none fits, no
content tip is shown (the measured Phase 0 findings and tips still are).

## Deferred (not built)
- **1.6 iPad report viewing**: needs the Link protocol extension and a bench pass.
- **1.7 Licence + trial** (Paddle/Polar): waiting on the owner's decision.
- **1.8 Signed release pipeline** (notarised Mac, signed iPad): waiting on Apple enrolment.
- Bundled demo *audio*: the guided mix and drills fall back to built-in synthetic practice
  loops (exact grids, generated at load) when the library has no suitable pair.

## Opinion questions (with recommendations)
1. **What do tempo-ladder reps score on?** Built: beat drift, matching the curriculum
   lesson's `scored_by`. An unmatched rung still scored about 80 overall in testing because
   the other four axes were clean, so the overall score would let it pass. *Recommend
   keeping drift.*
2. **Blind drill: hide waveforms too?** The spec says waveforms; the brief said the BPM
   display. Built: BPM and tempo % readouts hidden. The beat-aligned waveforms still give
   a visual cue. *Recommend also hiding the overlap waveform in a follow-up.*
3. **Guided first mix pitch-matches deck B automatically.** The first mix is about cueing
   and phrasing, and tempo matching is what the drills train. *Recommend keeping it;
   the walkthrough copy could say so explicitly.*
4. **Ladder direction.** Rungs alternate sign (+2 %, −4 %, +6 %, …) so the learner
   practises both directions. Pitch range is set to ±16 % for drills. *Recommend keeping.*
5. **Streak days are UTC days** (the app's dates are UTC already). *Recommend a local
   offset once a timezone source is chosen; `progress::streak` already takes one.*
6. **Drill/guided minimum length 30 s** versus 2 min for free mixes. *Recommend keeping.*
7. **PDF.** Built with an in-repo writer (base-14 fonts, WinAnsi, no embedding, about
   480 lines, MIT like the rest) instead of `printpdf`. Characters outside WinAnsi become
   ASCII stand-ins (`→` becomes `->`). *Recommend keeping it until reports need images.*
8. **Template var `{at}`.** The content README calls it transition-relative. Built:
   recording time, which matches the rest of the card and the playback buttons.
   *Recommend updating the README wording.*
9. **Schema v8.** The Phase 0 migration test pinned `user_version == 7`. It now asserts
   that v6 migrates through v7 to the current version. That is the only Phase 0 test
   changed.
