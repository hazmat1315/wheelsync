# Wheelsync

A two-device virtual DJ setup:

* **Desktop app** (this repo, `desktop/`). Holds the song library, which you build by searching and downloading from YouTube with `yt-dlp`. Runs the two-deck audio engine and mixer, and plays the master output on the computer's sound card.
* **iPad app** (next build session). A touch controller with jog wheels, faders, EQ/FX pads and library browsing. It connects to the desktop over the local Wi-Fi.

The desktop always produces the audio. The iPad is a remote control and, later, a headphone-cue monitor. They talk over **Wheelsync Link**, a small binary WebSocket protocol on the LAN with mDNS discovery. The protocol is fully specified in **[PROTOCOL.md](PROTOCOL.md)**.

> Status: **Session A**. The protocol spec and desktop core are done: engine, library, YouTube import, Link server, and an egui shell. The iPad app is not started yet.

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
│     cue bus (pre-fader) ──▶ headphone mix (for the iPad stream, later)       │
│   decode: symphonia (pure Rust) · analysis: BPM + beat phase, waveforms      │
│                                                                              │
│  wheelsync-library ── SQLite (FTS5 search, playlists) ⇄ yt-dlp + ffmpeg      │
│  wheelsync-core ───── shared types + Link binary codec (golden-byte tests)   │
└──────────────────────────────────────────────────────────────────────────────┘
```

### Crates (`desktop/crates/`)

| Crate | What it does |
|---|---|
| `wheelsync-core` | Deck/mixer state model, `ControlEvent`, BPM and Camelot key types, and the hand-written binary codec for every Link message. Round-trip, truncation-fuzz and golden-byte tests. |
| `wheelsync-audio` | `decode` (symphonia → stereo f32), `deck` (sample-accurate playhead, CDJ cue, loops, hot cues, scratch/bend jog, sync), `dsp` (RBJ biquads, isolator-style EQ, one-knob filter, crossfader curves, smoothing, soft clip), `fx` (tempo-synced echo, Freeverb-style reverb, LFO filter sweep), `analysis` (onset-autocorrelation BPM, comb-filter phase, 3-band waveforms), `engine` (mixer, cue bus, lock-free command queue, snapshot), `output` (in-memory sink, paced null output, cpal). |
| `wheelsync-library` | SQLite schema (tracks, playlists, FTS5 index kept in sync by triggers), CRUD and search, the `YouTubeBackend` trait, the `YtDlp` subprocess backend (search, metadata, download with progress, M4A extraction), and import with artist/title cleanup and de-duplication. |
| `wheelsync-link` | WebSocket server (tokio-tungstenite), per-session state machine (Hello → PIN pairing → commands), 30 Hz state diffing, mDNS announce (mdns-sd), persistent pairing tokens, and the shared `load_library_track` service. |
| `wheelsync-ui` | egui shell: library list and search, YouTube search and download with progress, two deck panels (overview waveform, transport, pitch, hot cues, loops, FX), mixer, and Link status with the pairing PIN. |
| `wheelsync` | Binary: CLI, data directory, audio device selection with null fallback, Link server, UI or `--headless`. |

## Build and run

Requirements on every platform:
* Rust **1.100.1**. It is pinned in `rust-toolchain.toml`, and rustup or mise picks it up automatically.
* A C compiler. SQLite is compiled in through `rusqlite`'s `bundled` feature.
* `yt-dlp` and `ffmpeg` on `PATH` for YouTube search and download. Without them the app still runs, and those features report "not installed".

| OS | Extra prerequisites |
|---|---|
| macOS | Xcode Command Line Tools (`xcode-select --install`). `brew install yt-dlp ffmpeg` |
| Linux | `pkg-config` and ALSA headers (`libasound2-dev` on Debian/Ubuntu, `alsa-lib` on Arch, `alsa-lib-devel` on Fedora). X11 or Wayland for the UI. |
| Windows | MSVC Build Tools (C++ workload). `winget install yt-dlp.yt-dlp Gyan.FFmpeg` |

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
* FX impulse responses, BPM and phase detection on synthetic click tracks, WAV and AAC/M4A decoding.
* Codec round-trips, golden bytes, and truncation/garbage handling.
* Library CRUD, FTS search, playlists, the fake yt-dlp backend, and a scripted stand-in yt-dlp binary.
* Full end-to-end Link sessions: pairing, lockout, heartbeat timeout, library, load, transport, mixer echo, waveforms, YouTube flow, reconnect and replace.

## Design notes

* **Why cpal rather than rodio:** we mix two decks ourselves and need sample-accurate control over loops, cue and scratch, and a 256-frame (~5 ms) device buffer. cpal hands us the raw device callback. rodio's source/queue abstraction would add buffering and indirection without doing any of the work we need.
* **Real-time safety:** the audio callback never allocates, locks or does I/O. Commands arrive over a bounded crossbeam channel. State goes out through `try_lock`, which skips publishing for that block if the lock is contended. Replaced track buffers are sent back to a non-real-time thread to be freed.
* **Tempo in v0 is a resample** (cubic Hermite): pitch follows tempo, like a turntable without key-lock. The resampler is isolated in `Deck::read_frame`, so a time-stretcher can replace it later (see roadmap).
* **Tracks are fully decoded into RAM.** This gives instant random access for hot cues and scratching, at about 21 MB per stereo minute at 44.1 kHz.
* **Downloads are stored as M4A/AAC**, because symphonia (pure Rust) has no Opus decoder. ffmpeg converts Opus-only sources.
* **Dependencies:** pure-Rust where possible (symphonia, mdns-sd, tokio, egui). The heavyweight or native pieces, and why:
  * `cpal`: the platform audio API.
  * `rusqlite` with bundled SQLite: the same FTS5 behaviour on every OS.
  * `eframe`: windowing and OpenGL.
  * `yt-dlp` and `ffmpeg`: external executables, not linked.

## Roadmap

1. **Session B: iPad app** (SwiftUI) implementing PROTOCOL.md: discovery, pairing, decks with jog wheels, mixer, FX pads, library, waveforms, and local echo.
2. **Headphone cue stream**: encode the existing cue bus (`Engine::render_with_cue`) and send it as `CueAudio` frames. The wire format is already specified; the codec choice is an open question below.
3. **Key-lock / time-stretch** (replace the resampler in `Deck::read_frame`) and **musical key detection** (the `MusicalKey` type is already plumbed through the library, protocol and UI).
4. Persist hot cues, beat grids and user BPM corrections per track. Add beat-grid editing.
5. Better analysis: spectral-flux onsets, octave-error handling, and variable-tempo grids.
6. Library: drag-and-drop or folder import, tags and metadata editing, crate management in the UI.
7. Desktop UX: scrolling zoomed waveforms, keyboard and MIDI mapping, recording the master to file.
8. Packaging: signed and notarised macOS `.app`, Windows installer, Linux AppImage or Flatpak. CI is gated on the owner.

## Open questions (for the owner)

1. **Headphone-cue codec.** The spec says AAC-LC, as requested. There is no mature pure-Rust AAC *encoder*. The options are platform encoders (AudioToolbox on macOS, Media Foundation on Windows, nothing built into Linux), linking `fdk-aac` (C, with a restrictive licence), or switching the stream to Opus (libopus is BSD; Apple platforms decode Opus natively on recent iOS). The protocol already supports codec negotiation plus a PCM fallback.
2. **Download format.** Should we keep transcoding to M4A/AAC (simple, decodable today, but Opus sources lose a generation of quality), or add an Opus decoder and keep YouTube's original Opus streams?
3. **Link encryption.** v1 uses plain `ws://` with PIN pairing. Should a later version add TLS with a certificate pinned at pairing time?
4. **Multiple controllers.** Several paired iPads can currently control the same engine at once, and the last write wins. Keep that, or allow one active controller with others read-only?
5. **Time-stretch library for key-lock.** Signalsmith Stretch (MIT, C++ via FFI) or Rubber Band (GPL/commercial)?

## License

MIT, see [LICENSE](LICENSE).
