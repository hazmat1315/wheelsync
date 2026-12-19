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
| `wheelsync-link` | WebSocket server (tokio-tungstenite), per-session state machine (Hello → PIN pairing → commands), 30 Hz state diffing, the headphone cue stream (Opus or PCM), mDNS announce (mdns-sd), persistent pairing tokens, and the shared `load_library_track`, `HotCueSaver` and `AnalysisQueue` (background BPM, beat grid and key analysis of imports) services. |
| `wheelsync-ui` | egui shell: library list and search, YouTube search and download with progress, two deck panels (overview waveform, transport, pitch, hot cues, loops, FX), mixer, and Link status with the pairing PIN. |
| `wheelsync` | Binary: CLI, data directory, audio device selection with null fallback, Link server, UI or `--headless`. |

## Install

Every change to the desktop app is built automatically, so you don't need to compile anything. Open the **[Releases page](https://github.com/hazmat1315/wheelsync/releases)**, find the newest release called **"Wheelsync desktop …"**, and download the file for your computer from its **Assets** list. (Releases called "Wheelsync IPA …" are the iPad app.)

| Computer | File |
|---|---|
| Mac with Apple silicon (M1 or newer) | `Wheelsync-macos.zip` |
| Windows 10 or 11, 64-bit | `Wheelsync-windows.zip` |
| Linux, 64-bit Intel/AMD | `Wheelsync-linux.tar.gz` |

Searching and downloading from YouTube also needs `yt-dlp` and `ffmpeg`. The install command for each system is in the table under [Build and run](#build-and-run). Everything else works without them.

### macOS

1. Double-click `Wheelsync-macos.zip` if your browser hasn't already unzipped it. You get an app called **Wheelsync**.
2. Drag **Wheelsync** into your **Applications** folder.
3. The app isn't signed with an Apple developer certificate, so macOS blocks it the first time. It may say that Wheelsync "is damaged" or "can't be opened". The download is fine. To allow it:
   1. Open the **Terminal** app (press Cmd-Space, type `Terminal`, press Return).
   2. Copy this line, paste it into the Terminal window and press Return. It prints nothing when it works.

      ```sh
      xattr -dr com.apple.quarantine /Applications/Wheelsync.app
      ```
   3. Open Wheelsync from Applications as usual.
4. If macOS asks whether Wheelsync may find devices on your local network, click **Allow**. The iPad can't connect without it.

Without Terminal, you can try right-clicking the app and choosing **Open**. On macOS 15 and newer, try to open the app once, then go to **System Settings → Privacy & Security** and click **Open Anyway**. If macOS says the app "is damaged", only the Terminal line works.

Repeat step 3 each time you install a new version.

### Windows

1. Right-click `Wheelsync-windows.zip`, choose **Extract All**, and open the extracted folder.
2. Double-click **Wheelsync.exe**. If a blue "Windows protected your PC" box appears, click **More info**, then **Run anyway**.
3. If Windows Firewall asks, allow access on **private networks** so the iPad can connect.

A black console window opens next to the app. Leave it open: closing it also closes Wheelsync.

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

## Build and run

Requirements on every platform:
* Rust **1.100.1**. It is pinned in `rust-toolchain.toml`, and rustup or mise picks it up automatically.
* A C compiler and **CMake**. SQLite (through `rusqlite`'s `bundled` feature) and libopus (through `opusic-sys`) are compiled in.
* `yt-dlp` and `ffmpeg` on `PATH` for YouTube search and download. Without them the app still runs, and those features report "not installed".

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
| `--no-audio` | Don't open a sound card. Audio is rendered to a silent real-time sink (CI, servers). |
| `--port N` | Link port (default **47290**; `0` = pick any free port). The chosen URL is printed as `WHEELSYNC_LINK ws://…`. |
| `--no-mdns`, `--no-link` | Disable discovery, or the whole Link server |
| `--import FILE…` | Add local audio files (wav/mp3/flac/ogg/m4a) to the library |
| `--data-dir DIR`, `--music-dir DIR` | Override storage locations |
| `--name NAME` | Name shown on the iPad (default: host name) |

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
```

The tests cover:
* Mixer maths: constant-power crossfader, curves, ramps, EQ and filter magnitude responses, time-domain EQ kill, soft-clip bounds.
* Deck logic: rate and sample-rate conversion, loops, CDJ cue, hot cues, scratch, bend, end of track.
* FX impulse responses, BPM and phase detection on synthetic click tracks, key detection on synthetic chord progressions, WAV and AAC/M4A decoding.
* Codec round-trips, golden bytes, and truncation/garbage handling.
* Library CRUD, schema migration, hot cue and beat grid storage, background analysis of imports, FTS search, playlists, the fake yt-dlp backend, and a scripted stand-in yt-dlp binary.
* Full end-to-end Link sessions: pairing, lockout, heartbeat timeout, library, load, transport, mixer echo, waveforms, YouTube flow, PCM and Opus cue streams, stored hot cues, reconnect and replace.

## Design notes

* **Why cpal rather than rodio:** we mix two decks ourselves and need sample-accurate control over loops, cue and scratch, and a 256-frame (~5 ms) device buffer. cpal hands us the raw device callback. rodio's source/queue abstraction would add buffering and indirection without doing any of the work we need.
* **Real-time safety:** the audio callback never allocates, locks or does I/O. Commands arrive over a bounded crossbeam channel. State goes out through `try_lock`, which skips publishing for that block if the lock is contended. Replaced track buffers are sent back to a non-real-time thread to be freed.
* **Tempo in v0 is a resample** (cubic Hermite): pitch follows tempo, like a turntable without key-lock. The resampler is isolated in `Deck::read_frame`, so a time-stretcher can replace it later (see roadmap).
* **Tracks are fully decoded into RAM.** This gives instant random access for hot cues and scratching, at about 21 MB per stereo minute at 44.1 kHz.
* **Imports are analysed in the background.** One worker thread takes tracks whose `analysis_status` is pending, newest first, so imports return straight away and an interrupted run resumes at the next start. The desktop library shows "analysing…" until a track is done. Loading a track that is still waiting analyses it on the spot.
* **Downloads are stored as M4A/AAC**, because symphonia (pure Rust) has no Opus decoder. ffmpeg converts Opus-only sources.
* **Dependencies:** pure-Rust where possible (symphonia, mdns-sd, tokio, egui). The heavyweight or native pieces, and why:
  * `cpal`: the platform audio API.
  * `rusqlite` with bundled SQLite: the same FTS5 behaviour on every OS.
  * `opus`: encodes the headphone cue stream. These are thin safe bindings to libopus 1.6, the reference codec, which `opusic-sys` bundles and links statically. We preferred it to the pure-Rust ports because they are young and little used, and to `audiopus` because that has had no release since 2021.
  * `eframe`: windowing and OpenGL.
  * `yt-dlp` and `ffmpeg`: external executables, not linked.

## Roadmap

1. **iPad app** (SwiftUI) implementing PROTOCOL.md: first version done, see `ipad/`.
2. **One active controller**: other paired iPads become read-only. Needs a protocol addition and a way to hand over control.
3. **Key-lock / time-stretch** with Signalsmith Stretch (replace the resampler in `Deck::read_frame`).
4. Beat-grid editing and user BPM/key corrections (the library already stores both).
5. Better analysis: spectral-flux onsets, octave-error handling, and variable-tempo grids.
6. Library: drag-and-drop or folder import, tags and metadata editing, crate management in the UI.
7. Desktop UX: scrolling zoomed waveforms, keyboard and MIDI mapping, recording the master to file.
8. **TLS on the link**, with the certificate pinned at pairing.
9. Packaging: signed and notarised macOS `.app`, Windows installer, Linux AppImage or Flatpak. CI already publishes unsigned builds for all three (see [Install](#install)).

## Settled decisions

1. **Download format:** downloads stay M4A/AAC for v1. Keeping YouTube's original Opus streams, with an Opus decoder on the desktop, can come later if wanted.
2. **Link encryption:** the link stays `ws://` with PIN pairing for v1. TLS with a certificate pinned at pairing is a later milestone.
3. **Multiple iPads:** one active controller, the others read-only. This is not built yet: today every paired iPad can control the engine and the last write wins.
4. **Key-lock:** Signalsmith Stretch (MIT), when key-lock is built.

## License

MIT, see [LICENSE](LICENSE).
