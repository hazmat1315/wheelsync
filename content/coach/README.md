# Mix Coach content library

This directory holds all of the Mix Coach's teaching copy as data. The scoring crate
embeds every file at build time (`desktop/crates/wheelsync-coach/src/content.rs`,
`include_str!` + `toml`/`serde`), so edits here ship with the next build. Its tests fail
the build if a file stops parsing, a scored axis or severity loses its tips, or a lesson
the guided first mix or the drills quote is renamed. Severity bands are re-calibrated
per axis against Phase 0's real scorer there (see that module's table); the bands in
`scale.toml` remain the label/summary copy.

Format: plain TOML, one file per concern. Every file has `schema_version = 1`.

Validate after any edit:

```sh
python3 content/coach/check_content.py   # Python 3.11+, no deps
```

The validator checks the schema, unique ids, title length, sentence counts, template
vars, score band tiling, and that no string contains an em or en dash.

## Layout

```
content/coach/
  README.md            this file
  check_content.py     schema validator
  scale.toml           severity bands per axis, metric hints, set score bands
  axes.toml            axis display names, what is measured, honest limits
  onboarding.toml      first-run coach messages
  tips/<axis>.toml     tip library, one file per axis id
  curriculum/NN_<pack>.toml   Phase 2 lesson packs (skeleton)
```

## Axis ids

`dead_air`, `gain_match`, `clipping`, `beat_drift`, `phrase_alignment` are scored
0 to 100. `key_clash` is a passive pre-transition warning and is not scored.

## scale.toml

### `[[severity]]`: per-axis severity bands

| field | type | meaning |
|---|---|---|
| `id` | string | `none`, `mild` or `bad` |
| `label` | string | short UI label |
| `min_score`, `max_score` | int | inclusive axis-score range |
| `summary` | string | one-line explanation for the band |

Bands, shared by every scored axis: `none` 85 to 100, `mild` 60 to 84, `bad` 0 to 59.
An axis score picks exactly one band, and the band picks which tips are eligible.

The spec does not fix numeric thresholds per band, so these are the content
contract. `[metric_hints.<axis>]` records what measurement each band was written
against (for example gain_match `bad` = a step over about 3 LU, the spec's fault
threshold; beat_drift `bad` = over about 30 ms). The engineer owns final
calibration, but tips are worded for those magnitudes. If calibration moves a long
way, re-read the affected tips.

For `key_clash`, severity comes from Camelot distance rather than a score:
`none` = same key, one step, or relative major/minor; `mild` = two steps;
`bad` = three or more. `metric_hints.key_clash.not_scored = true`.

`metric_hints.gain_match.practice_target_lufs = [-14.0, -10.0]` is the integrated
loudness range tips refer to as the practice target.

### `[[set_band]]`: overall set score copy

| field | type | meaning |
|---|---|---|
| `id` | string | `rough`, `developing`, `solid`, `strong`, `polished` |
| `min_score`, `max_score` | int | inclusive set-score range |
| `headline` | string | short label shown with the score |
| `body` | string | one-paragraph explanation |

Ranges: rough 0 to 39, developing 40 to 59, solid 60 to 74, strong 75 to 89,
polished 90 to 100.

## axes.toml

`[[axis]]` with `id`, `name`, `scored` (bool), `measures` (what the number is),
`explainer` (why it matters, for an info popover), `limits` (what the check cannot
know, shown so the coach stays honest), and optional `imported` (what the check can
and cannot know from an imported recording scored from the mixed audio; shown on
imported report cards).

## tips/<axis>.toml

Top level: `schema_version`, `axis` (must match the file name). Then `[[tip]]`:

| field | required | meaning |
|---|---|---|
| `id` | yes | `<axis>.<severity>.<slug>`, stable, safe to reference from code and golden tests |
| `severity` | yes | `none`, `mild` or `bad` (see scale.toml) |
| `context` | yes | selector tag for which situation the tip describes (see below) |
| `title` | yes | 8 words or fewer, no template vars |
| `what_happened` | yes | 1 to 3 sentences, the measurable symptom in plain English |
| `fix` | yes | 1 to 3 sentences, what to do differently |
| `drill` | no | 1 to 3 sentences, a practice exercise |
| `vars` | no | template vars the tip uses; default `[]` |

### Template vars

Text may contain `{name}` placeholders. Each file's header comment lists the vars
for that axis. A tip's `vars` lists exactly the vars it uses (the validator
enforces this), so the engine can skip any tip whose vars it cannot fill.

| axis | vars |
|---|---|
| dead_air | `at` (mm:ss), `gap_s`, `count` |
| gain_match | `at`, `lu_step`, `mix_lufs` |
| clipping | `at`, `limiter_s`, `peak_dbtp` |
| beat_drift | `at`, `drift_ms`, `deck` ("incoming track" or "outgoing track") |
| phrase_alignment | `at`, `offset_beats`, `overlap_bars`, `cut_bar` |
| key_clash | `key_out`, `key_in` (Camelot codes such as `8A`) |

### Contexts

`context` lets the engine pick the most specific tip for what it measured. Suggested
selection: filter by axis and severity; prefer tips whose context matches the
detected situation; fall back to `general`, then to any tip in the band. Within
equal matches, rotate so the learner does not see the same sentence every session.

| axis | contexts |
|---|---|
| dead_air | `general`, `short_overlap`, `during_blend`, `incoming_late`, `outgoing_tail`, `multiple`, `deliberate_pause` |
| gain_match | `general`, `set_level`, `incoming_louder`, `incoming_quieter`, `fader_position`, `blend_bump`, `loudness_mismatch_tracks` |
| clipping | `general`, `near_limit`, `limiter`, `during_blend`, `eq_boost`, `single_track`, `full_scale`, `true_peak` |
| beat_drift | `general`, `corrected`, `start`, `end`, `steady_growth`, `oscillating`, `low_confidence`, `audio_only` |
| phrase_alignment | `general`, `overlap_length`, `incoming_start`, `outgoing_cut`, `low_confidence` |
| key_clash | `same_key`, `adjacent`, `relative`, `two_steps`, `distant`, `low_confidence` |

Some contexts depend on the control-event log, not the audio alone:
`fader_position`, `eq_boost`, `during_blend`, `corrected`, and per-deck `{deck}`
attribution. These are available for in-app recordings only. `low_confidence`
tips exist for when the grid or key reading is uncertain, so the coach can hedge
instead of asserting.

### Imported recordings (Phase 3)

A mix imported from another DJ app has no control-event log. The engine remaps the
contexts above that need one (`fader_position`, `eq_boost`, `corrected`, dead air
`during_blend` become `general`; clipping `during_blend`/`limiter` become
`near_limit`) and never fills `{deck}` unless the source tracks were aligned to the
recording (Tier 2). Beat drift without alignment is an estimate, not a score: it
picks only tips with context `audio_only` (no fallback), at severity `none`
(steady), `mild` (loose) or `bad` (unsteady). Those tips must not quote
milliseconds or name a deck; they may use `at`.

## onboarding.toml

Tables `first_mix`, `first_mix_short`, `record_prompt`, each with `lines` (array
of strings) rendered in order as one coach message. `first_mix` is 3 to 5 lines.

## curriculum/NN_<pack>.toml (Phase 2 lesson packs)

`[pack]`:

| field | meaning |
|---|---|
| `id` | pack id |
| `order` | display order, 1 to 8 |
| `name` | display name |
| `blurb` | 2 to 3 sentences |
| `skills` | skill ids taught in this pack |
| `skill_names` | optional; display names, one per `skills` entry, same order |
| `scored_by` | existing axis ids the pack's drills can be scored on (may be empty) |
| `planned_axes` | optional; future axes from the spec that do not exist yet (`spectral_overlap`, `fx_timing`, `xfader_timing`) |

`[[lesson]]` (5 to 10 per pack):

| field | meaning |
|---|---|
| `id` | `<pack_id>.<slug>` |
| `title` | short title |
| `objective` | one sentence, what the learner can do after |
| `skill` | one of the pack's `skills` |
| `intro` | 2 to 3 sentence coach intro |
| `body` | `"TODO"` for now; full lesson content comes later |
| `scored_by` | optional; axis ids used to score this lesson's drill |

`[lesson.practice]` (Phase 2, optional): how the lesson is practised and passed.
Every lesson with `scored_by` must have one; lessons without one are reading lessons
the learner marks done. Read by `desktop/crates/wheelsync-coach/src/curriculum.rs`.

| field | meaning |
|---|---|
| `mode` | `drill` (one of the practice drills), `free` (a free practice recording) or `guided` (the guided first mix; exactly one lesson in the course) |
| `drill` | drill mode only: `loop`, `tempo_ladder` or `blind` |
| `reps` | drill mode only: reps per attempt, 1 to 8 |
| `pass_band` | the band every gated axis must reach for a rep or transition to pass: `none` (clean), `mild` (anything but `bad`) or `any` (completing it is enough). Bands use the same per-axis calibration as the tips, so "clean" here and on the report card agree |
| `pass_count` | reps (drill) or transitions (free, guided) that must pass; at most `reps` |
| `axes` | optional subset of `scored_by` that gates passing (default: all of `scored_by`). The lesson's report still highlights every `scored_by` axis |

`key_clash` in a gate means "no likely key clash warning" (it is a check, not a
score). Skills whose lessons are only reading or key checks top out at bronze mastery,
because the coach can't measure them.

Demo assets and full lesson bodies (`body`) are still to come.

## Writing rules for new copy

- Encouraging coach voice, plain English, never condescending, no filler.
- No em or en dashes. Use commas, full stops or "to".
- Describe only what the coach can measure. Binding limits from the spec:
  - no judgement of musicality, creativity or track selection;
  - phrase feedback is bar counting only, never naming a section such as "the drop";
  - EQ advice is band-level only (for example "cut the low band"), never specific dB or Hz values;
  - key warnings always say "likely clash", never a flat "clash";
  - hedge when the coach is unsure (see `low_confidence` contexts).
- Fix the cause at the channel (trim, EQ, pitch, timing), not with the master or the limiter.
