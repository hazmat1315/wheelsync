# Mix Coach Phase 2: build notes (buildable subset)

Branch `coach/phase2`. Builds the parts of `coach-spec.md` §3 that need no accounts,
servers or owner decisions. Scoring is unchanged (`SCORING_VERSION` 1); everything new
reads the Phase 0 reports and the content library.

## What was built

| Spec | Feature | Logic (tested) | UI |
|---|---|---|---|
| 3.1 / 3.2 | Curriculum engine, course mode | `wheelsync-coach/src/curriculum.rs`: parses every pack lesson's `[lesson.practice]` into a plan (mode, drill, reps, pass band, pass count, gated axes); judges a session against it; course progress; next lesson; mastery per skill | `ui/src/coach_view/course.rs`: COURSE mode, pack list with progress, lessons in order with status, best score, pass rule and a start button |
| 3.1 | Lesson-linked practice | `practice::start_lesson` tags the session (`sessions.lesson_id`); `analyse_and_store` grades it (`curriculum::record`) | Drill lessons preset the drill picker (learner picks the tracks); free lessons start a tagged recording; reading lessons get "Mark as done" |
| 3.3 | Lesson-relevant report cards | `curriculum::focus`: lesson, pass rule, result, the lesson's axes, the top 3 tips on those axes (worst first; a clean "keep doing" tip when nothing needs fixing); `order_tips` | Lesson banner on the report card; targeted axes marked `◆` in full ink, others recede; per-transition tips put the lesson's axes first; MD/PDF export gains a lesson section |
| 3.3 | Mastery radar | `curriculum::mastery_of` / `course` | `coach_view/radar.rs`: one spoke per skill (24), mastery rings B/S/G plus a dashed recent-score line; the same data as a text list beside it |
| 3.3 | Per-pair deep dive | `progress::pair_deep_dive`: every session on a pair (either direction), session means, change versus the first attempt overall and per axis, current personal best | Pair page table: date (click opens the report), session kind, mixes, score, change "up/down" in words and colour, per-axis score and change |
| 3.5 | Share cards | `wheelsync-coach/src/share.rs`: scores, date, set band, one headline tip, lesson result, alt text | `ui/src/share_card.rs`: rendered offscreen (CPU) to a 1200 × 675 PNG, saved as `share-card.png` in the session folder ("Share card" button) |
| — | Guided first mix is lesson 1 | New content lesson `beatmatching.first_mix` (`mode = "guided"`); the walkthrough's first card is that lesson's title and intro; its recording is graded as the lesson; `curriculum::backfill_guided` links Phase 1 guided mixes at startup | "Guided first mix" button hover says it is lesson 1; course lesson 1 starts the walkthrough |

### Content changes (data, not code)
- `[lesson.practice]` added to the 32 authored lessons that have `scored_by`, plus the new
  guided lesson (33 scored, 22 reading). Thresholds use the content's own band names
  (`none`/`mild`), so the per-axis calibration in `content.rs` decides the numbers: beat
  drift clean = 80+, phrase alignment clean = 95+, and so on. Where an objective says
  "under the clean threshold" the lesson uses `none`; recognition lessons (which is
  faster, nudging versus pitch, open format, the full run-through) use `mild`.
- `skill_names` per pack (display names for the radar and chips).
- `check_content.py` validates both; `content.rs` validates them at load (tests fail the
  build on a bad pack).

### Storage: library schema v9
`sessions.lesson_id` (nullable) and `lesson_results` (one row per attempt: lesson,
session, time, score, passed, units, passed units, scoring version; re-analysis replaces
the session's row; rows survive deleting the recording). Course progress and mastery
are recomputed from these rows, never stored, so changing a rule re-grades history.

### Mastery rule (history, not single runs)
- Bronze: one of the skill's lessons passed.
- Silver: 3+ scored attempts, last 5 averaging 75+, half the skill's lessons passed.
- Gold: 5+ scored attempts, last 5 averaging 85+ with none under 70, every lesson passed.
- Skills with nothing measurable (scratching, key-only lessons, reading-only) stop at
  bronze, and the UI says why.

## Not built
- **Key-lock practice drill (spec 3.4 slow-down practice): skipped.** `engine.rs`/`deck.rs`
  have no time-stretch: `deck.rs` resamples, so pitch follows tempo ("like a turntable
  without key-lock"). Signalsmith Stretch is the decided default but unbuilt; per the
  brief I did not build a stretcher. The drill engine is ready for it (a new
  `DrillKind` + lesson `drill = "..."`).
- Owner-gated: leaderboards/backend, cloud sync, licensing/trial/paywall, iPad work,
  accounts. Mix clubs over Link (spec 3.5) also not attempted.
- Coach weekly narrative, heat map, streak freeze, drift-over-time plot per pair (3.3
  extras) not in this brief.

## Tests
Workspace total and per-crate counts are in the commit message. New tests (41): library 6 (lesson
storage, v8 to v9 migration), coach 25 (curriculum 19, share card 4, pair deep dive 2;
the guided-copy test gained lesson 1 assertions), UI 10 (share card PNG 2, radar
geometry 4, course state 2, lesson drill mapping 1, headless render of course,
progress, drills and a lesson report at both window sizes 1). One Phase 0 test changed: the v6→v7 migration test now also
drops `lesson_results` when winding the file back to v6.

## Opinion questions (with recommendations)
1. **Pass thresholds.** Lessons had no numbers, so pass rules are content data in the
   pack's band vocabulary (`none`/`mild`) rather than raw scores. *Recommend keeping;
   the content owner should review the 33 `[lesson.practice]` tables, especially
   `pass_count` on the gig-prep free lessons (6 transitions for the full run-through).*
2. **Guided lesson copy.** I wrote the title, objective and intro for
   `beatmatching.first_mix` (validator-clean, house style). *Recommend a content pass.*
   It is scored on phrase alignment but passes with any completed transition
   (`pass_band = "any"`), since the walkthrough matches tempo for the learner.
3. **Key-clash lessons.** "No likely key clash" cannot tell a compatible pair from tracks
   with no detected key (the report has no warning either way). *Recommend storing
   "keys known" per transition in a future SCORING_VERSION bump.* `mixing_across_keys`
   gates on phrase alignment only, since distant keys always raise the warning.
4. **Drill lessons let the learner pick the tracks.** The course presets kind, reps and
   pass mark; changing the drill type drops the lesson tag (with a warning). *Recommend
   keeping; per-lesson track suggestions could come from the Auto-DJ selector later.*
5. **Unlock gating.** All lessons open (spec default). "Next" is the first unpassed
   lesson in course order. *Recommend keeping.*
6. **Mastery thresholds** are constants in `curriculum.rs`, not content. *Recommend
   moving them into `scale.toml` only if the content owner wants to tune them.*
7. **Radar with 24 spokes** is dense; the text list beside it carries the same data.
   *Alternative: a per-pack radar (3 spokes each) or an 8-spoke pack radar.*
8. **Share card is a file, not the clipboard.** Saved as `share-card.png` next to the
   recording, 1200 × 675, footer "measured mechanics, not taste". *Recommend an "open
   folder" button later.*
9. **Attempt timestamps** use the session's start time, so backfilled guided mixes keep
   their original dates in the course.
