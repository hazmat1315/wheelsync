# Wheelsync

A two-device virtual DJ setup:

* **Desktop app** (this repo, `desktop/`). Holds the song library, which you build by searching and downloading from YouTube with `yt-dlp`. Runs the two-deck audio engine and mixer, and plays the master output on the computer's sound card.
* **iPad app** (`ipad/`). A touch controller with jog wheels, faders, EQ/FX pads and library browsing. It connects to the desktop over the local Wi-Fi.

The desktop always produces the audio. The iPad is a remote control and a headphone-cue monitor. They talk over **Wheelsync Link**, a small binary WebSocket protocol on the LAN with mDNS discovery. The protocol is fully specified in **[PROTOCOL.md](PROTOCOL.md)**.

> Status: the protocol spec, the desktop core and the first version of the iPad app are in place. See [ipad/README.md](ipad/README.md) for the iPad app.

## Architecture

```
┌──────────────────────── iPad (Session B) ────────────────────────┐
│  SwiftUI: jog wheels · pitch · faders · EQ · FX pads · library    │
└───────────────────────────────┬──────────────────────────────────┘
                                │  Wheelsync Link (PROTOCOL.md)
                                │  mDNS _wheelsync._tcp → ws://host:47290/
                                │  binary LE frames · PIN pairing · 30 Hz state
┌───────────────────────────────▼──── desktop: `wheelsync` binary ─────────────┐
│                                                                              │
│  wheelsync-link ── tokio WebSocket server · pairing · mDNS · state diffing   │
│        │ ControlEvent                          ▲ EngineSnapshot / TrackMeta  │
│        │                                       │                             │
│  wheelsync-ui (egui) ── sends the same ControlEvents as the iPad ────────────┤
│        ▼                                                                     │
│  wheelsync-audio                                                             │
│   EngineHandle ══ lock-free queue ══▶ Engine (owned by the audio thread)     │
│     Deck A/B: in-RAM track · Hermite resampler · CDJ cue · loops · hot cues  │
│     strip: trim → 3-band EQ → DJ filter → FX (echo/reverb/sweep) → fader     │
│     crossfader (smooth/linear/sharp) → master → soft limiter ──▶ cpal device │
│     cue bus (pre-fader) ──▶ headphone mix ──▶ Opus/PCM stream to the iPad    │
│   decode: symphonia (pure Rust) · analysis: BPM, beat phase, key, waveforms  │
│                                                                              │
│  wheelsync-library ── SQLite (FTS5 search, playlists) ⇄ yt-dlp + ffmpeg      │
│  wheelsync-core ───── shared types + Link binary codec (golden-byte tests)   │
└──────────────────────────────────────────────────────────────────────────────┘
```

### Crates (`desktop/crates/`)

| Crate | What it does |
|---|---|
| `wheelsync-core` | Deck/mixer state model, `ControlEvent`, BPM and Camelot key types, and the hand-written binary codec for every Link message. Round-trip, truncation-fuzz and golden-byte tests. |
| `wheelsync-audio` | `decode` (symphonia → stereo f32), `deck` (sample-accurate playhead, CDJ cue, loops, hot cues, scratch/bend jog, sync), `dsp` (RBJ biquads, isolator-style EQ, one-knob filter, crossfader curves, smoothing, soft clip), `fx` (tempo-synced echo, Freeverb-style reverb, LFO filter sweep), `analysis` (onset-autocorrelation BPM, comb-filter phase, 3-band waveforms), `key` (chroma + key-profile key detection), `engine` (mixer, cue bus, lock-free command queue, snapshot), `output` (in-memory sink, paced null output, cpal). |
| `wheelsync-library` | SQLite schema with versioned migrations (tracks with beat grid and key, hot cues, playlists, FTS5 index kept in sync by triggers), CRUD and search, the `YouTubeBackend` trait, the `YtDlp` subprocess backend (search, metadata, download with progress, M4A extraction), and import with artist/title cleanup and de-duplication. |
| `wheelsync-link` | WebSocket server (tokio-tungstenite), per-session state machine (Hello → PIN pairing → commands), the active controller and viewer roles, 30 Hz state diffing, the headphone cue stream (Opus or PCM), mDNS announce (mdns-sd), persistent pairing tokens, and the shared `load_library_track`, `HotCueSaver` and `AnalysisQueue` (background BPM, beat grid and key analysis of imports) services. |
| `wheelsync-ui` | egui desktop UI: two decks (jog platter, zoomed and overview waveforms with beat grid, transport, pitch fader, hot cues, loops, FX), mixer strip (trim/EQ/filter knobs, faders, level meters, crossfader), sortable library table, YouTube search and cancellable downloads, Link status and pairing PIN dialog, and a Settings screen. One theme module defines the whole look. |
| `wheelsync-autodj` | Auto-DJ: offline track selection (key, tempo, energy, set arc), phrase-aware scheduling on the stored beat grids, transition styles as data-driven scripts, the conductor state machine with human override, and the planner thread. See [Auto-DJ](#auto-dj-how-it-picks-and-mixes). |
| `wheelsync` | Binary: CLI, data directory, audio device selection with null fallback, Link server, UI or `--headless`. |

## Install

Every change to the desktop app is built automatically, so you don't need to compile anything. Open the **[Releases page](https://github.com/hazmat1315/wheelsync/releases)**, find the newest release called **"Wheelsync desktop …"**, and download the file for your computer from its **Assets** list. (Releases called "Wheelsync IPA …" are the iPad app.) The newest five of each are kept; older ones are deleted once a day.

| Computer | File |
|---|---|
| Mac with Apple silicon (M1 or newer) | `Wheelsync-macos.zip` |
| Windows 10 or 11, 64-bit | `Wheelsync-windows.zip` |
| Linux, 64-bit Intel/AMD | `Wheelsync-linux.tar.gz` |

Searching and downloading from YouTube also needs `yt-dlp` and `ffmpeg`. The install command for each system is in the table under [Build and run](#build-and-run). Everything else works without them. If the app says they are missing although they work in a terminal, see [Troubleshooting](#troubleshooting-yt-dlp-or-ffmpeg-not-found).

### macOS

1. Double-click `Wheelsync-macos.zip` if your browser hasn't already unzipped it. You get an app called **Wheelsync**.
2. Drag **Wheelsync** into your **Applications** folder.
3. The app isn't signed with a paid Apple developer certificate, so macOS blocks it the first time. To allow it:
   * **macOS 14 or older:** right-click (or Control-click) the app, choose **Open**, then click **Open** again.
   * **macOS 15 or newer:** Apple removed that shortcut. Open the app once and dismiss the message. Then go to **System Settings → Privacy & Security**, scroll down and click **Open Anyway**.
4. If macOS asks whether Wheelsync may find devices on your local network, click **Allow**. The iPad can't connect without it.

If macOS still refuses, or says the app "is damaged" (as it did with versions before this one), open the **Terminal** app, paste this line and press Return. It prints nothing when it works.

```sh
xattr -dr com.apple.quarantine /Applications/Wheelsync.app
```

Repeat step 3 each time you install a new version.

### Windows

1. Right-click `Wheelsync-windows.zip`, choose **Extract All**, and open the extracted folder.
2. Double-click **Wheelsync.exe**. If a blue "Windows protected your PC" box appears, click **More info**, then **Run anyway**.
3. If Windows Firewall asks, allow access on **private networks** so the iPad can connect.

There is no console window. If something goes wrong, the log of the last run is in `%APPDATA%\Wheelsync\Wheelsync\data\wheelsync.log`. When you start `Wheelsync.exe` with options such as `--headless` from a terminal, it prints there as usual, but the prompt comes back straight away. Ctrl-C still stops it, and `start /wait Wheelsync.exe --headless` waits for it.

### Linux

The build needs glibc 2.39 or newer (Ubuntu 24.04, Fedora 40, or any current Arch) and ALSA, which desktop systems normally already have. Unpack it and run it:

```sh
tar -xzf Wheelsync-linux.tar.gz
./wheelsync/wheelsync
```

To add it to your app menu (`~/.local/bin` must be on your `PATH`):

```sh
install -Dm755 wheelsync/wheelsync ~/.local/bin/wheelsync
install -Dm644 wheelsync/wheelsync.desktop ~/.local/share/applications/wheelsync.desktop
install -Dm644 wheelsync/wheelsync.png ~/.local/share/icons/hicolor/1024x1024/apps/wheelsync.png
```

### Release notes

Each release page says what changed since the previous release of the same kind (desktop or IPA), followed by the install notes. The notes are written automatically when the build is published: `tools/release-notes.sh` turns the commit messages that touched that app into a short list. If a build has nothing new for that app (for example, an IPA rebuilt after a desktop-only change), the notes say so. To preview the notes for a commit, run `tools/release-notes.sh desktop <commit>` or `tools/release-notes.sh ipa <commit>` in a checkout.

### Troubleshooting: yt-dlp or ffmpeg not found

The app looks for `yt-dlp`, `ffmpeg` and `ffprobe` itself, in this order, and uses the first it finds:

1. A path you set (see below).
2. A `bin/` folder next to the app's executable (inside the Mac app, `Wheelsync.app/Contents/MacOS/bin` or `Wheelsync.app/Contents/Resources/bin`). Releases don't put anything there yet. A future release can include the programs that way with only a change to the build.
3. Every folder on `PATH`.
4. The usual install places: `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, `~/.local/bin` (pip and pipx), `~/.local/share/mise/shims`, `~/.local/pipx/venvs/yt-dlp/bin`, and on Windows the WinGet links folder.
5. On a Mac only, if something is still missing: the `PATH` your login shell sets up. The app runs your shell (`$SHELL`, normally zsh) once to read it, and gives up after 3 seconds.

An app opened from the Finder or the Dock doesn't get the `PATH` of your Terminal, only `/usr/bin:/bin:/usr/sbin:/sbin`. That is why `yt-dlp` can work in Terminal while the app says it is missing, and why the app searches the places above.

**See what the app finds.** In Terminal:

```sh
/Applications/Wheelsync.app/Contents/MacOS/wheelsync doctor
```

(On Linux `./wheelsync/wheelsync doctor`, on Windows `Wheelsync.exe doctor`.) It prints the version, your OS, the settings file, the app log, and for each program either the path it found or `NOT FOUND` with every place it looked. On a Mac it does the lookup twice: once with your Terminal's `PATH` and once with the Finder's, which is the one the app gets when you double-click it. The app also writes the same information to its log each time it starts.

**Tell the app where a program is.** Open **Settings** (the gear at the top right of the window). Each program shows a green **detected** badge when the app found it by itself. To use a different copy, run `which yt-dlp` or `which ffmpeg` in Terminal and paste the path into its field. A badge says whether the path works. Save, then quit and reopen the app.

Settings are kept in a file called `tools.conf` in the app's data folder, so you can also edit it by hand:

| Computer | Data folder |
|---|---|
| macOS | `~/Library/Application Support/app.Wheelsync.Wheelsync/` |
| Windows | `%APPDATA%\Wheelsync\Wheelsync\data\` |
| Linux | `~/.local/share/wheelsync/` |

```text
# tools.conf
yt-dlp = /opt/homebrew/bin/yt-dlp
ffmpeg = /opt/homebrew/bin/ffmpeg
```

The Settings screen also writes `audio_device`, `audio_buffer_frames`, `deck_a_color` and `deck_b_color` to the same file. It keeps your comments and any lines it doesn't know.

Then quit and reopen the app. The `--yt-dlp` and `--ffmpeg` options and the `WHEELSYNC_YT_DLP`, `WHEELSYNC_FFMPEG` and `WHEELSYNC_FFPROBE` environment variables do the same when you start the app from a terminal, and take priority over the file.

## Build and run

Requirements on every platform:
* Rust **1.100.1**. It is pinned in `rust-toolchain.toml`, and rustup or mise picks it up automatically.
* A C compiler and **CMake**. SQLite (through `rusqlite`'s `bundled` feature) and libopus (through `opusic-sys`) are compiled in.
* `yt-dlp` and `ffmpeg` for YouTube search and download, on `PATH` or in one of the places listed under [Troubleshooting](#troubleshooting-yt-dlp-or-ffmpeg-not-found). Without them the app still runs, and those features say which program is missing and where it looked.

| OS | Extra prerequisites |
|---|---|
| macOS | Xcode Command Line Tools (`xcode-select --install`). `brew install cmake yt-dlp ffmpeg` |
| Linux | `cmake`, `pkg-config` and ALSA headers (`libasound2-dev` on Debian/Ubuntu, `alsa-lib` on Arch, `alsa-lib-devel` on Fedora). X11 or Wayland for the UI. |
| Windows | MSVC Build Tools (C++ workload, which includes CMake). `winget install yt-dlp.yt-dlp Gyan.FFmpeg` |

```sh
cd desktop
cargo run --release                     # UI + audio + Link server
cargo run --release -- --headless       # no window; Ctrl-C to stop (PIN is logged)
cargo run --release -- --help           # all flags
```

Useful flags:

| Flag | Effect |
|---|---|
| `--headless` | Engine and Link server without a window. The binary also falls back to this automatically when no display is available, without panicking. |
| `--autodj` | Turn Auto-DJ on at startup, also headless (same as `WHEELSYNC_AUTODJ=1`). |
| `--no-audio` | Don't open a sound card. Audio is rendered to a silent real-time sink (CI, servers). |
| `--port N` | Link port (default **47290**; `0` = pick any free port). The chosen URL is printed as `WHEELSYNC_LINK ws://…`. |
| `--no-mdns`, `--no-link` | Disable discovery, or the whole Link server |
| `--import FILE…` | Add local audio files (wav/mp3/flac/ogg/m4a) to the library |
| `--data-dir DIR`, `--music-dir DIR` | Override storage locations |
| `--name NAME` | Name shown on the iPad (default: host name) |

**Settings** (gear icon, top right) also picks the audio output device and buffer size (both apply at the next start) and the two deck colours (apply at once).

**Screenshots** of the desktop UI are in [`reports/ui/`](reports/ui/). They are drawn offscreen with no window or GPU, from a demo scene with synthetic tracks. To make them again:

```sh
cd desktop
cargo run -p wheelsync-ui --example screenshots --features demo -- ../reports/ui
```

Data lives in the OS data directory: `~/Library/Application Support/app.Wheelsync.Wheelsync` on macOS, `%APPDATA%\Wheelsync\Wheelsync\data` on Windows, and `~/.local/share/wheelsync` on Linux. It contains `library.sqlite`, `pairings.json`, `server_id` and `music/`.

**Building without an audio device or ALSA headers** (e.g. a minimal CI box):

```sh
cargo test --workspace --no-default-features   # cpal is not compiled at all
```

### Tests

```sh
cd desktop
cargo test --workspace         # unit + headless WebSocket integration tests; no audio device needed
cargo test -p wheelsync-library -- --ignored real_yt_dlp   # opt-in: real YouTube via yt-dlp (network)
cargo test -p wheelsync-link -- --ignored real_instant      # opt-in: real stream over HTTPS; checks stream == downloaded file
```

The tests cover:
* Mixer maths: constant-power crossfader, curves, ramps, EQ and filter magnitude responses, time-domain EQ kill, soft-clip bounds.
* Deck logic: rate and sample-rate conversion, loops, CDJ cue, hot cues, scratch, bend, end of track.
* FX impulse responses, BPM and phase detection on synthetic click tracks, key detection on synthetic chord progressions, WAV and AAC/M4A decoding.
* Codec round-trips, golden bytes, and truncation/garbage handling.
* Library CRUD, schema migration, hot cue and beat grid storage, background analysis of imports, FTS search, playlists, the fake yt-dlp backend, and a scripted stand-in yt-dlp binary.
* Full end-to-end Link sessions: pairing, lockout, heartbeat timeout, library, load, transport, mixer echo, waveforms, YouTube flow, PCM and Opus cue streams, stored hot cues, reconnect and replace, one active controller with read-only viewers.
* Instant play without network: stream buffering and start, reconnect after dropped connections (with and without `Range` support), seeks past the decoded part, stalls that hold the playhead, the position-accurate switch to the local file (also across sample rates), cancellation, a loopback HTTP server, the download queue limit, and stream/download failures that don't affect each other.
* The real binary in `--headless` mode: the Link line on stdout, a connection, and a clean stop on Ctrl-C.
* Desktop UI without a display: every screen is laid out and painted offscreen at the minimum and default window sizes. Also tested: waveform slicing, beat-grid lines, meter ballistics, library sorting, download speed, settings persistence (comments kept) and the "detected" badges.

## Design notes

* **Why cpal rather than rodio:** we mix two decks ourselves and need sample-accurate control over loops, cue and scratch, and a 256-frame (~5 ms) device buffer. cpal hands us the raw device callback. rodio's source/queue abstraction would add buffering and indirection without doing any of the work we need.
* **Real-time safety:** the audio callback never allocates, locks or does I/O. Commands arrive over a bounded crossbeam channel. State goes out through `try_lock`, which skips publishing for that block if the lock is contended. Replaced track buffers are sent back to a non-real-time thread to be freed.
* **Tempo in v0 is a resample** (cubic Hermite): pitch follows tempo, like a turntable without key-lock. The resampler is isolated in `Deck::read_frame`, so a time-stretcher can replace it later (see roadmap).
* **Tracks are fully decoded into RAM.** This gives instant random access for hot cues and scratching, at about 21 MB per stereo minute at 44.1 kHz.
* **Imports are analysed in the background.** One worker thread takes tracks whose `analysis_status` is pending, newest first, so imports return straight away and an interrupted run resumes at the next start. The desktop library shows "analysing…" until a track is done. Loading a track that is still waiting analyses it on the spot.
* **Downloads are stored as M4A/AAC**, because symphonia (pure Rust) has no Opus decoder. ffmpeg converts Opus-only sources.
* **Instant play** (the ▶A / ▶B buttons on YouTube results): playback starts as soon as about 1.75 s of audio is decoded, while the full file downloads into the library. `yt-dlp --dump-json -f <STREAM_FORMAT>` resolves a direct URL for an AAC/M4A format (never Opus/WebM, which symphonia can't decode; an Opus-only video falls back to a plain download that is loaded paused). The engine fetches it over HTTPS with `Range` requests, decodes it on a worker thread into a lock-free buffer the deck reads, reconnects with backoff after a dropped or stalled connection, and serves seeks past the downloaded part by re-requesting from the new offset (the deck holds its position in silence until the audio arrives). When the download finishes, the deck switches to the local file under the playhead with a 5 ms crossfade. The stream and the file are the same YouTube format, so they decode to identical samples and the switch is sample-accurate. The file is then analysed (BPM, grid and key). Until then its library row has `download_status = downloading` and is hidden from the library. Stopping the stream or cancelling the download each leaves the other running. A failed download is marked for retry and the stream plays on. Code: `wheelsync-audio/src/stream.rs`, `wheelsync-link/src/instant.rs`.
* **Download speed and concurrency:** every yt-dlp download passes `--concurrent-fragments 8` (`CONCURRENT_FRAGMENTS`; it helps DASH/HLS formats), and at most 3 downloads run at once (`MAX_CONCURRENT_DOWNLOADS`), from the desktop, controllers and instant play together, with the rest queued in order. Instant-play tuning constants: `DEFAULT_BUFFER_TARGET_S` (1.75 s, per stream via `StreamOptions::buffer_target_s`), `MAX_RECONNECT_ATTEMPTS` (8, backoff 0.1 s doubling to 4 s), `HTTP_STALL_TIMEOUT` (8 s), `STREAM_START_TIMEOUT` (30 s).
* **Dependencies:** pure-Rust where possible (symphonia, mdns-sd, tokio, egui). The heavyweight or native pieces, and why:
  * `cpal`: the platform audio API.
  * `rusqlite` with bundled SQLite: the same FTS5 behaviour on every OS.
  * `opus`: encodes the headphone cue stream. These are thin safe bindings to libopus 1.6, the reference codec, which `opusic-sys` bundles and links statically. We preferred it to the pure-Rust ports because they are young and little used, and to `audiopus` because that has had no release since 2021.
  * `eframe`: windowing and OpenGL.
  * `yt-dlp` and `ffmpeg`: external executables, not linked.

## Auto-DJ: how it picks and mixes

Open the **AUTO-DJ** tab under the decks and press **AUTO-DJ ON**. If something is playing, Auto-DJ carries on from it. If not, it starts a set on deck A. Everything runs on your computer, without cloud services or AI models. Picks are deterministic: the same library (including its measured energies), settings and starting track give the same set.

**How it picks the next track.** Each candidate gets a score from three things (weights under *Fine tuning*):

* **Key.** Compatibility on the Camelot wheel. *Exact* allows the same key or its relative major/minor. *Normal* (the default) also allows one step around the wheel (a fifth up or down). *Loose* also allows two steps and the "energy boost" diagonal, e.g. 8A → 9B. The engine has no key-lock yet, so syncing a track's tempo also shifts its pitch: about a semitone at ±6 %. Auto-DJ therefore checks the key the track will *sound* in after the tempo change, not the key on its label.
* **Tempo.** How far sync has to push the track, which must stay inside the *tempo window* (±6 % by default). Smaller changes score higher. Half-time and double-time matches aren't used.
* **Energy.** How close the track is to the target set by the **set arc** at that point in the set. A track's energy is measured during analysis (see *Limits*) and ranked within the candidate pool. Tracks not measured yet score neutral. The arcs are *Warm-up* (low to high), *Peak time* (up fast, hold, ease off at the end), *Chill* (medium to low), *Steady* (keep the current energy) and *Custom* (your own curve, e.g. `0.3, 0.6, 0.9, 0.5`). The arc is stretched over the *set length*.

It never picks one of the last *N* tracks played (at least the last 20 this session), a track already queued, or a track you skipped. An artist you heard in the last 4 tracks costs a candidate 0.2 of its score, and one heard within the last 20 costs 0.08 ("artist heard recently"). If nothing meets the limits, it relaxes them in this order: any key, then tracks with an unknown tempo. It never goes past the tempo window unless you tick **Tempo jumps** (off by default). With it ticked, the window doubles and then anything left is allowed. Without it, the queue runs dry and the panel says so. Picks made by relaxing say "limits relaxed" in the queue. Every queued track shows why it was picked, e.g. `8A→9A · tempo +1.8% · energy 0.62 (aim 0.66)`.

**Where it picks from.** The whole library, or one crate (*Source*). Only tracks that are fully downloaded count. YouTube auto-refill isn't in v1; it's planned.

**When it mixes.** Mixes start only on a phrase boundary of the playing track, every 8, 16 or 32 bars (*Phrase*). Phrases are counted from the track's **real bar 1**: analysis estimates the meter and which beat of the grid is the downbeat (below), and phrases start at the first downbeat where the music starts. Auto-DJ picks the **latest** boundary that leaves room for the whole transition before the track's audio ends, so mixes happen in the outro. If the playing track's energy **rises** during the blend that boundary would start (a build or a drop landing under the mix), it keeps listening. The mix moves to the next phrase whose blend doesn't rise, provided that phrase starts before the track's last bar. Otherwise it moves to the latest earlier calm phrase. The blend is **shorter for bigger tempo changes**: the full *Transition* length up to 1.5 %, ¾ up to 3 %, ½ up to 5 %, ¼ beyond. It is also capped by the incoming track's **intro**, the bars before its first energy lift, so its main part doesn't play under the old track. The minimum is 4 bars. Shortly before the mix, the next track is loaded on the other deck and cued on **its own first downbeat** (leading silence and pickups are skipped). It is then tempo-locked with sync, so it starts on the boundary already matched, and its beat phase is snapped on the first beat. The status reads "Next mix in N bars", then "Now: transitioning (N bars left)". After a blend, the new track glides back to its own tempo over a few bars (*Tempo return*; 0 keeps the synced tempo).

**How it mixes.** Each style is a short script of timed moves on the normal mixer controls (crossfader, EQ, filter, echo). These are the same controls you and the iPad use, so a transition sounds exactly like the same moves made by hand:

| Style | What happens over the transition |
|---|---|
| Cut | The crossfader snaps to the new track on the boundary. |
| EQ swap | The new track comes in with its bass killed. At the halfway point the basslines swap (never two at once). The outgoing mids, then highs, fade out while the crossfader finishes. |
| Filter blend | The new track rises out of a high-pass while the old one sinks into a low-pass. |
| Echo out | The old track is sent into an echo for the bars before the boundary and stops on it. The new track starts at full level while the echo tail rings out. |
| Surprise me | A different style each time (never the same twice in a row). It's chosen from the pair of tracks, so the same pair always gets the same style. |

**You always win.** Touching a deck Auto-DJ is driving pauses it straight away, within a few milliseconds, whether you use the desktop or the iPad. During a mix that means either deck or the crossfader. While the next track is being prepared, it means that deck. Auto-DJ doesn't undo or finish anything: every knob stays where it was, and you carry on from what you hear. Adjusting the EQ of a track that is just playing doesn't pause it, and neither does the headphone cue. Loading a different track onto the playing deck between mixes doesn't pause it either; the next mix is re-planned around the new track. Loading a different track onto the prepared deck does pause it. While paused, the top bar shows **Auto-DJ paused — resume?** and the queue keeps following whatever you play. **Resume** takes over from whichever deck is audible. If both decks are still playing, it first brings the crossfader over to the louder one across two bars, starting on the next bar line, and stops the other deck.

**Queue.** Drag the handle to reorder, use ▲ to play a track next, or ✕ to skip it. Tracks you move are pinned: changing settings re-plans the rest of the queue but keeps them.

**iPad.** Connected controllers get Auto-DJ status as toasts: on and off, **one per transition** (when the mix starts), paused and resumed. "Next mix in N bars" stays in the desktop panel and the log. These use the existing Notice message, so the protocol and the iPad app are unchanged. Auto-DJ can only be controlled from the desktop for now.

**Limits, honestly:**

* **Downbeats** are estimated, not known. Per beat, analysis measures how strongly it is accented: a rise in bass energy (kick or bass entry), a rise in overall energy, and a change in the low/mid/high balance from the previous beat (chord and bass changes tend to fall on bar lines). It then folds that sequence at 4, 3 and 6 beats and takes the bar length and phase where beat 1 stands out most. 4/4 wins unless 3/4 is clearly stronger. 6 means 6/8 counted in eighth notes, and 2/4 counts as 4/4. When no beat stands out, as in a flat four-on-the-floor loop with no bar-level accent, bar 1 is the beat the music starts on. That is right for nearly every DJ edit, but wrong for a track that opens with a pickup. Meter changes within a track aren't modelled.
* Meter and energy are stored per track in the library (schema v6, table `track_features`) along with the grid they were measured on. Editing a grid makes them stale. They are filled in lazily: when new tracks are analysed (same decode), when a track is loaded on a deck (the audio is already decoded), and by Auto-DJ in the background, one track at a time. The background pass runs **only while Auto-DJ is on or its panel is open**. Until a track has them, the old rules apply: bar 1 on the first grid line, 4/4, neutral energy.
* Grids are constant-tempo. Live-drummed or tempo-drifting tracks will drift during a long blend.
* *Energy* is still a proxy, not perceived energy. Per section (8 bars), it combines RMS loudness (0.55), brightness from a three-band spectral centroid (0.25) and onset density in hits per second (0.20). A track's value is the 75th percentile over its sections, so intros and breakdowns don't drag it down. A low/mid/high shape vector is stored alongside it, though picks don't use it yet. Mastering loudness still carries the most weight. Three bands can't hear vocals or harmonic tension, and onset density counts hits, not groove. The per-bar levels used for the intro and double-drop checks come from the deck waveform, which is loudness only: a filtered build that gets quieter before the drop reads as falling. (`autodj-energy.tsv` from earlier versions is no longer read and can be deleted.)
* Tracks without a tempo can't be beatmatched. They are only mixed with *Cut* or *Echo out*, timed against a nominal 120 BPM grid.
* If less than a phrase is left (you jumped near the end, for example), the mix starts on the next **bar** instead, and the panel says so.
* The 5 ms scheduling tick plus one engine block means moves land a few milliseconds after the beat. The phase snap at the start of a mix absorbs this for the beat alignment itself.
* Without a window, Auto-DJ starts only with `--autodj` (or `WHEELSYNC_AUTODJ=1`), e.g. `wheelsync --headless --autodj`. It then plays from the library with the saved settings. There are no controls beyond the iPad toasts.

Settings live in `autodj.conf` in the data directory, separate from `tools.conf`. Per-track meter and energy live in the library (`track_features`, schema v6). Code: `desktop/crates/wheelsync-autodj` (`select.rs` picks, `phrase.rs` schedules, `script.rs` choreographs, `conductor.rs` runs the show).

## Roadmap

1. **iPad app** (SwiftUI) implementing PROTOCOL.md: first version done, see `ipad/`.
2. **Key-lock / time-stretch** with Signalsmith Stretch (replace the resampler in `Deck::read_frame`).
3. Beat-grid editing and user BPM/key corrections (the library already stores both).
4. Better analysis: spectral-flux onsets, octave-error handling, and variable-tempo grids.
5. Library: drag-and-drop or folder import, tags and metadata editing, crate management in the UI.
6. Desktop UX: scrolling zoomed waveforms, keyboard and MIDI mapping, recording the master to file.
7. **TLS on the link**, with the certificate pinned at pairing.
8. Packaging: signed and notarised macOS `.app`, Windows installer, Linux AppImage or Flatpak. CI already publishes builds without a developer certificate for all three (see [Install](#install)).

## Settled decisions

1. **Download format:** downloads stay M4A/AAC for v1. Keeping YouTube's original Opus streams, with an Opus decoder on the desktop, can come later if wanted.
2. **Link encryption:** the link stays `ws://` with PIN pairing for v1. TLS with a certificate pinned at pairing is a later milestone.
3. **Multiple iPads:** one active controller, the others read-only. The first iPad to connect is in control, and any other can take over with its **Take control** button. The role stays with an iPad that drops out until another one takes it. The desktop window shows who is in control, and can always control the decks itself.
4. **Key-lock:** Signalsmith Stretch (MIT), when key-lock is built.

## License

MIT, see [LICENSE](LICENSE).

The desktop UI includes the **Inter** typeface by Rasmus Andersson and the Inter Project Authors. It is under the SIL Open Font License 1.1, in [`desktop/crates/wheelsync-ui/assets/fonts/Inter-OFL.txt`](desktop/crates/wheelsync-ui/assets/fonts/Inter-OFL.txt).
