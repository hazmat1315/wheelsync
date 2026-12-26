# Wheelsync — Roadmap

Statuses: todo / in-progress / done. Each milestone ends demoable.

## M1 — Desktop core (done, 2026-12-19 @ 08b6dd1)
- Rust workspace desktop/ (core codec, audio engine, library+yt-dlp, link server, egui UI shell), PROTOCOL.md, 83 tests green (manager-verified).

## M2 — iPad controller app (done 2026-12-19 @ cbf9227/6171204)
- SwiftUI + Metal: decks, jogs, faders, EQ/FX, hot cues, loops, sync, library browser, mDNS+PIN pairing, PCM cue stream.
- Test-gated IPA CI workflow (xcodegen, macos-26, Xcode 26.6 pin, prerelease ipa-<sha>).
- Verification: CI green (Linux has no Swift; compile-by-construction + CI gate), then bench sim pass later.

## M3 — First end-to-end rig demo (done, 2026-12-19 — owner verdict: "the rig works well")
- Henry ran the real rig: Mac desktop + iPad on his WiFi. No blocking issues reported. Remaining nice-to-haves carry into M4/M5.

## M4 — Opus cue stream + polish (done per git history — desktop Opus protocol slot + real downbeats landed)
- Desktop Opus encoder for cue feed; iPad Opus decode slot-in. Opus decode crate for downloads if wanted.

## M5 — Distribution (in progress — desktop auto-release done @ 9ae3281)
- Desktop .app bundle (mac) + linux/windows binaries; README install docs. Desktop prerelease CI ships .app/tar.gz/exe.
- iPad sideload via CI IPA (SideStore/AltStore guidance). Full Developer ID signing waits on Apple Developer enrolment (parked #49).

## M5b — Visual + feel polish from real use (in progress)
- Owner feedback batch (Session P): desktop overlapping dual waveform, BPM circle size, waveform presence both apps, loud-track solid-bar fix.

## M6 — Auto-DJ (done, v1.5 @ a91d91c)
- Real downbeats, analysed energy, smarter blend timing; harmonic selection + phrase-boundary transitions shipped.

## M7 — Full DJ parity pass + QA rounds (todo)
- FX quality, sync/beatmatch accuracy, key-lock (Signalsmith Stretch decision), exploratory QA persona rounds on sim/bench.

---

# Mix Coach — full product spec, phased (written 2026-12-26)

Against repo state `desktop` @ `a91d91c`. Decision context: `apps/wheelsync/decisions.md` 2026-12-26 — "learn while you mix", one-time ~A$35 base, optional update pass. Phasing rule: **Phase 0 is the minimum sellable thing — ship it, then grow.** Feature entries below give: what / codebase touchpoints / dependencies / phase.

## 0. What the codebase gives us (verified)

- `desktop/` Rust workspace: `wheelsync-core` (types + binary Link protocol, `src/protocol.rs` 1987 L), `wheelsync-audio` (engine/decks/DSP/offline analysis), `wheelsync-library` (rusqlite SQLite, yt-dlp import, settings), `wheelsync-link` (ws server, mDNS, PIN pairing, Opus/PCM cue stream), `wheelsync-ui` (egui: `app.rs` 2782 L, library, settings, waveform, Auto-DJ views), `wheelsync-autodj` (planner/conductor/phrase/energy), `wheelsync` binary (`--headless`, `doctor`).
- Analysis already built + tested: BPM/beat grid (`wheelsync-audio/src/analysis.rs` 523 L), key detection (`key.rs`, Krumhansl–Schmuckler chroma), meter/downbeat/energy profile (`features.rs` 657 L), DSP blocks (`dsp.rs` 540 L), phrase/grid maths (`wheelsync-autodj/src/phrase.rs` 645 L, `energy.rs`).
- Engine facts that matter for Coach:
  - Post-mix master flows through `Engine::render`/`render_with_cue` into an `AudioSink`; `output.rs` has `render_offline(engine, frames, sink)` → a **loopback recording tap is straightforward** (WAV via hound).
  - `EngineSnapshot` (Copy: decks, `MixerState`, `Meters`, `frames_rendered`) gives sample-accurate mixer state per tick.
  - `EngineHandle::human_input() -> InputCounts` vs `control_automation` **already distinguishes human vs Auto-DJ moves**.
  - `ControlEvent` stream can be logged with timestamps → exact transition boundaries without audio-only inference.
- Persistence: `wheelsync-library/src/db.rs` SQLite (schema v6, `MIGRATIONS` array, `PRAGMA user_version`); tables `tracks`, `playlists`, `hot_cues`, `track_features`. Settings: `library/src/settings.rs` (`tools.conf` key=value) + `ui/src/settings_view.rs`.
- Tests: ~264 `#[test]` attrs across desktop crates; golden-byte protocol tests; `link/tests/link_integration.rs`; `wheelsync/tests/headless.rs`; offscreen UI screenshot harness (`ui/src/offscreen.rs`, `examples/screenshots.rs`). iPad: ~15 Swift test files (Swift Testing).
- CI: `desktop/.github/workflows/` — `desktop-release.yml` (test-gated 3-OS matrix), `ipa-release.yml`, `prune-prereleases.yml`.

## 1. Phase 0 — MVP: the minimum sellable thing

**Goal:** prove the wedge. Record a practice mix, get scored transition report cards with specific tips, keep history. Sellable as an early-access build. Everything else waits.

| # | Feature | What it is | Touchpoints | Deps |
|---|---|---|---|---|
| 0.1 | Practice-mix recording | "Record practice mix" toggle; post-mix master → WAV (16/24-bit, 44.1/48k) at `<data>/sessions/<id>/mix.wav` + timestamped control-event/snapshot log tagged human vs Auto-DJ. Min 2 min, max 60 min (setting). | new `RecordingTap` in `wheelsync-audio/src/output.rs` (AudioSink wrapper + hound); log hook via `EngineHandle::human_input()`/`control` in `ui/src/app.rs` + `autodj/src/service.rs`; `wheelsync/src/main.rs` headless flag | none |
| 0.2 | Transition auto-detection | Segment where both decks audible (crossfader mid-zone + faders up), boundaries at fader crossings, validated against both tracks' grids. | new crate **`wheelsync-coach`** `src/segment.rs`; reuses `wheelsync-audio/src/analysis.rs`, `wheelsync-autodj/src/phrase.rs` | 0.1 |
| 0.3 | Per-transition report cards (honest split) | Five measured axes 0–100: **dead-air** (dropouts > ~1 s below local baseline — cheapest, ships first), **gain match** (gated LUFS per section via `bs1770` crate, ITU-R BS.1770-4; step > ~3 LU across the crossover is a fault), **clipping** (consecutive full-scale samples + true-peak overshoot; also log when the existing soft-clip limiter in `dsp.rs` engages), **beat drift** (accumulated grid deviation in ms over the overlap — onset-strength/spectral-flux envelope per Ellis 2007, compared against each deck's stored grid; per-deck attribution is free because the engine knows the decks), **phrase alignment** (bar-grid check via existing `phrase.rs`: overlap not a phrase multiple, outgoing cut mid-phrase — bar-counting only, no semantic phrase naming). Sixth **passive check**: key clash as a pre-transition warning via Camelot distance on the existing `key.rs` output, worded "likely key clash" (relative-minor misreads documented in key.rs). Each axis gets 1–3 measured, specific fix tips. Energy curve is **descriptive-only** (set energy timeline, dips — no moralising). NO promises on musicality/creativity/track selection, semantic phrase naming, or fine-grained EQ dB advice (band-level only, e.g. "sub-bass collision"). SCORING_VERSION 1 (mirrors `analysis_version`). Methods + licences: `research/mix-coach-feasibility.md` §1–2 (don't duplicate here). | `wheelsync-coach/src/{score,tips}.rs`; new deps `bs1770` (Apache-2.0) + `rustfft` (Apache/MIT) for spectral-flux onsets + band energies — **extend the repo's own `wheelsync-audio/src/analysis.rs` envelope code, NOT aubio-rs** (stale ~2021 + C lib GPL-3 contamination; madmom CC BY-NC-SA and Essentia AGPL also out for commercial use); reuses `key.rs`, `phrase.rs`, `dsp.rs`, `decode.rs` | 0.2 |
| 0.3a | Analysis window cap fix | `analysis.rs` `MAX_ANALYSIS_SECONDS = 240` caps any coach pass at 4 min — must be lifted (streaming/chunked onset envelope) or chunked per region for full-set passes over 60-min recordings. Blocks 0.2/0.3 on long sets. | `wheelsync-audio/src/analysis.rs` (chunked envelope + per-region grid refinement), `wheelsync-coach/src/segment.rs` | 0.2 |
| 0.4 | Coach storage | Schema **v7**: `sessions`, `session_transitions`, `transition_scores` (details_json), `session_events`. | `wheelsync-library/src/db.rs` | 0.2 |
| 0.5 | Coach UI: record → card → history | New tab next to Auto-DJ; session list (date/length/count/avg), report card with 5 score bars + tips; Markdown export; Coach settings (rate/bit depth, max length, weights, auto-analyse). | `ui/src/coach_view.rs` (pattern: `autodj_view.rs`), `app.rs`, `settings_view.rs`, `library/src/settings.rs`, `wheelsync-coach/src/report.rs` | 0.1–0.4 |
| 0.6 | Report playback | Play the blend per transition, solo incoming/outgoing, jump to measured drift point. | `coach_view.rs` reusing `ui/src/waveform.rs`, `wheelsync-audio/src/deck.rs` seek/prepare | 0.5 |

**Phase 0 DoD:** headless scripted-mix test records → analyses → scores deterministically (golden tip tests); ≥40 new tests; real-mix human QA on 3 sessions; desktop CI green all 3 OSes; ships as prerelease `desktop-<sha>` with Coach. **iPad unchanged** (coach is desktop-only; reports exported as files are viewable anywhere).

**Competitive note:** DJ Trainr (djtrainr.com) already ships minute-by-minute transition reports + set score, analysed in-browser — validates demand and gives the UX blueprint (one fault, one fix tip, timestamped; free tier shows worst issue). Wheelsync's differentiation: analysis runs on-device, embedded in a real DJ set — the engine knows exact crossfader/EQ moves and both tracks' beat grids instead of inferring from mixed audio alone.

**Phase 0 monetization:** free early-access prerelease (validate scores on real users before pricing anything).

## 2. Phase 1 — v1.0 commercial launch (~A$35 one-time)

**Goal:** turn the wedge into a paid product: tutorial, guided drills, progress dashboards, export/share, iPad report viewing, signed + notarised release.

| # | Feature | What it is | Touchpoints | Deps |
|---|---|---|---|---|
| 1.1 | Guided first mix (tutorial) | 4-step overlay: load 2 tracks → record → do one blend → read first card. Bundled demo tracks. | `ui/src/tutorial.rs` overlay state machine, `ui/src/demo.rs` fixtures | 0.x |
| 1.2 | Practice drills | Loop drills (blend same 8-bar phrase until score ≥ target), tempo ladder (BPM stepped ±2% per rep), blind mix drill (waveforms hidden, scored after). Each drill = a constrained session template. | `wheelsync-coach/src/drill.rs` (session templates + constraints), `coach_view.rs` drill picker, deck prepare via `wheelsync-audio/src/engine.rs` `load`/`beat_match` | 0.x |
| 1.3 | Progress dashboard | Long-term: per-axis trend chart, practice streak, personal bests, per-track/per-pair stats, weak-axis spotlight ("your weakest is phrase alignment"). | new `coach_view.rs` dashboard section; trend queries in `db.rs`; chart reusing `ui/src/widgets.rs` | 0.4 |
| 1.4 | Recording library | Session list becomes searchable library (by date, tracks used, score range); keep/delete; storage quota display. | `db.rs` queries, `coach_view.rs`, FTS pattern from `tracks_fts` | 0.4 |
| 1.5 | Export/share v1 | Markdown + PDF report export; copyable per-transition share text. | `wheelsync-coach/src/report.rs`; **RESEARCH NEEDED**: PDF crate (`printpdf` vs Markdown-only at launch) | 0.5 |
| 1.6 | iPad report viewing (read-only) | Coach tab in iPad app listing desktop sessions + rendering cards over Link. Recording/analysis stays desktop. | `wheelsync-core/src/protocol.rs` new msg codes (`COACH_*`), `PROTOCOL.md`, `wheelsync-link/src/services.rs`, iPad `Views/CoachView.swift`, `Protocol/WireTypes.swift`, `WheelsyncTests/GoldenFrames.swift` | 0.4; **cut line — droppable at launch** |
| 1.7 | Licence + trial | Offline licence key check (Paddle/Polar), trial = unlimited reports on sessions ≤ 3 min. Licence state in settings file. | `library/src/settings.rs`, new `wheelsync/src/licence.rs`, gate in `ui/src/coach_view.rs` | **RESEARCH NEEDED:** Paddle (~5%+$0.50) vs Polar; AU tax handling |
| 1.8 | Signed release pipeline | Mac: Developer ID signing + notarisation (hardened runtime, notarytool) in `desktop-release.yml`; iPad: paid Apple Developer certs → signed IPA / App Store build. | `desktop/.github/workflows/desktop-release.yml`, `ipa-release.yml` | **BLOCKER: Apple Developer enrolment (parked vault #49)** |

**Phase 1 DoD:** enrolment complete + notarised Mac build + signed iPad IPA; fresh-user walkthrough (import → record → cards → export) on real hardware; analysis of 30-min session < 30 s off-thread; recording adds < 2 ms/block (asserted test); tutorial verified by a naive user; store listings live (Mac via Paddle/Polar page; iPad App Store listing: screenshots, privacy policy URL, export-compliance exemption, one-time IAP if iPad paid — RESEARCH NEEDED: free vs paid iPad); README/PROTOCOL.md updated; all tests green.

## 3. Phase 2+ — Full product vision

Everything a commercial learn-to-DJ product plausibly includes, in dependency order. Each is separately scoped before build; nothing here blocks Phase 1.

### 3.1 Complete learning curriculum
- **Lesson engine:** structured lessons (goal, demo, drill spec, pass criteria) rendered from data files (`wheelsync-coach/src/curriculum.rs` + bundled TOML/JSON lesson packs; UI reuses drill/report machinery from 1.2/0.5). Skills covered, one pack each:
  - Beatmatching by ear (tempo ladders, blind drills — builds on 1.2)
  - Phrasing & bar structure (uses `features.rs` meter + `phrase.rs` grids)
  - EQ mixing & frequency separation (band-split from `features.rs`/`dsp.rs`; score axis: spectral overlap during blend)
  - Harmonic mixing (Camelot wheel trainer over the user's library using `key.rs`; suggests next-track from library)
  - FX integration (echo-out, filter sweeps — ties to `wheelsync-audio/src/fx.rs`; coach scores timing of FX events from the control log)
  - Scratching basics (crossfader Sharp curve + jog from `deck.rs`; dedicated cut/transform drill; scoring from xfader event micro-timing)
  - Genre playbooks (house/techno/dnb/hip-hop blend conventions — curated parameter packs over the same engine)
  - First-gig prep (set-builder: plan a 30–60 min set from library, run it recorded, get a set-level report)
- **Dependency:** 0.x + 1.2 drill engine. Curriculum content is data, not code — cheap to add packs forever (expansion monetization below).

### 3.2 Courses / campaign mode
- Progressive course structure: units → lessons → mastery levels (bronze/silver/gold per skill, thresholds on score history, not single runs). Campaign map UI (`coach_view.rs` new screen); unlock gating optional (default all open — respect the "learn while you mix" ethos).
- Touchpoints: `wheelsync-coach/src/{curriculum,progress}.rs`, db v8+ (`courses`, `lesson_results`, `mastery` tables), `coach_view.rs`.

### 3.3 Full Coach analytics
- Long-term dashboards: skill radar over time, week-over-week practice volume, streaks with freeze, personal bests per drill, session heat map, "coach weekly summary" (auto-generated narrative from trends, `tips.rs` machinery generalised to `narrative.rs`).
- Per-transition deep-dive history: same transition pair across sessions, drift-over-time plot.
- Touchpoints: db trend queries, `coach_view.rs` dashboard, `wheelsync-coach/src/analytics.rs`.

### 3.4 Practice tooling (extended)
- Loop drill machine (auto-set loops at phrase boundaries via `phrase.rs`; release-on-score), slow-down practice (needs key-lock — **Signalsmith Stretch, per 2026-12-19 decision**, lands as `wheelsync-audio/src/stretch.rs`, gated behind it), metronome/click track overlay in recording, A/B reference blends (compare user's blend to a reference rendering using the Auto-DJ's own transition plan for the same pair — "compare with the machine").
- Touchpoints: `deck.rs`, `engine.rs`, new `coach/src/drills/*`, optional `fx.rs` scripting.

### 3.5 Social / community
- Shareable report cards as images (render card to PNG offscreen — `ui/src/offscreen.rs` machinery already exists).
- Opt-in leaderboards + weekly challenges (drill X top scores) — needs a tiny backend; RESEARCH NEEDED (hosting, moderation, privacy policy impact). Phase 2.5+, only after validation.
- Mix clubs: shared practice-mix playlists between friends over existing Link pairing (peer-to-peer, no server) — fits the local-only sync philosophy.

### 3.6 Cloud sync
- Progress + settings + (opt-in) library metadata synced Mac↔iPad↔second machines. Given the sync = same-WiFi local-only decision, **default stays local**: cloud sync is an opt-in add-on (file-level export/import of progress first; hosted sync last). Touchpoints: `library/src/db.rs` export, `wheelsync-link` for LAN sync of coach state, protocol additions. RESEARCH NEEDED: storage/identity backend if hosted.

### 3.7 Monetization across phases (consistent with one-time ~A$35)
- Phase 0: free early access.
- Phase 1: **base app A$35 one-time** (Mac via Paddle/Polar direct; iPad App Store one-time unlock or free-with-Mac-pairing — decide at launch research). Optional **update pass** (~A$22/yr per Henry's anchor) for 12 months of new features, perpetual licence never expires (Traktor/Serato/DJ.Studio precedent; no subscription resentment per decisions.md).
- Phase 2+: curriculum packs, genre playbooks, scratch course as **paid expansion packs** (one-time each, A$10–20); free content (MIDI maps, sample packs, original tutorials) stays marketing. No NFT/content-ID schemes (rejected in decisions.md).

### 3.8 Definition of done per phase
- **Phase 0:** see §1 DoD. Prerelease channel only; feedback loop open (GitHub issues on public repo).
- **Phase 1:** §2 DoD + support readiness (issue triage cadence, in-app "open logs folder"/`doctor` documented, update mechanism decision: re-download vs Sparkle — RESEARCH NEEDED).
- **Phase 2+ per feature:** spec doc → milestones → offline-testable core first → UI → content → QA on real rig; every scoring feature ships behind a SCORING_VERSION bump with re-score migration; nothing ships that regresses audio latency.

## 4. Open research items (remaining — most resolved by `research/mix-coach-feasibility.md` 2026-12-26)
Resolved there, folded into §1/§3 above (do not re-research): drift measurement (spectral-flux onset envelope vs stored grids; Ellis 2007 method, extend `analysis.rs` in plain Rust); LUFS/gain/clipping (`bs1770`, ITU-R BS.1770-4); onsets + band energies (`rustfft`; aubio-rs/madmom/Essentia ruled out on licence/staleness); key clashes (Camelot distance on existing `key.rs` output); phrase alignment (existing `phrase.rs` bar maths); energy curve (descriptive-only).
Still open: PDF crate choice (`printpdf` vs Markdown-only at launch); Apple Developer enrolment cost/timing; Paddle vs Polar + AU tax; trial boundary final number; leaderboard backend (if Phase 2.5+); hosted sync (if pursued); update mechanism (re-download vs Sparkle); key-lock (Signalsmith) timing for slow-down drills.

## 5. Biggest build risks
1. **Scoring credibility** — if tips feel generic or scores feel wrong, the wedge dies. Mitigated by golden tests + real-mix human QA in Phase 0 before any UI investment; keep wording hedged where research says so ("likely key clash", "possible bass clash" for imported external recordings — per-deck attribution from mixed audio alone is blind source separation, only reliable because the engine knows the decks).
2. **Scope gravity** — Phase 2's curriculum is a bottomless content pit; the phasing exists so a sellable product exists at Phase 0 regardless.
3. Recording tap correctness across devices/sample rates — bounded, testable.
