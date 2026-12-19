# Wheelsync Link — Protocol Specification

**Protocol version: 1** · Status: implemented by the desktop app (`desktop/crates/wheelsync-core/src/protocol.rs` is the reference codec; its golden-byte tests pin the examples in this document).

Wheelsync Link connects a **controller** (the iPad app) to the **desktop app**, which owns the library and the audio engine. The audio is always mixed and played by the desktop app. The controller sends control gestures and gets state back. This document has everything a client implementer needs. If something here disagrees with the reference codec, that is a bug: please report it.

---

## 1. Overview

```
 iPad (client)                                         Desktop (server)
 ─────────────                                         ────────────────
 browse mDNS _wheelsync._tcp  ───────────────────────▶ announces name/id/pv
 ws://host:47290/  (one WebSocket, binary frames)  ──▶ accept, TCP_NODELAY
 Hello ───────────────────────────────────────────────▶
                         ◀──────────────────────────── HelloAck {Accepted | PinRequired}
 [PairPin ────────────────────────────────────────────▶ (PIN shown on desktop)
                         ◀──────────────────────────── PairResult {token}]  (first time only)
                         ◀──────────────────────────── ControlRole {Active | Viewer}
                         ◀──────────────────────────── DeckState×2, MixerState, TrackInfo×2 (initial)
 Ping (1 Hz) ─────────────────────────────────────────▶
                         ◀──────────────────────────── Pong
 Controls (fader, jog, …) ────────────────────────────▶ applied at the next audio block (≤ 5.3 ms)
                         ◀──────────────────────────── DeckPosition / Meters (≈30 Hz), state diffs
```

* Scope: the same Wi-Fi LAN only. There is no relay and no internet connectivity.
* One controller connection per device. Several devices may connect at once. One of them is the **active controller**; the others are read-only **viewers** until they take control (§5.4). The desktop's own window can always control the engine as well.

---

## 2. Discovery (mDNS / DNS-SD)

| Item | Value |
|---|---|
| Service type | `_wheelsync._tcp` (domain `local.`) |
| Instance name | The desktop's device name, e.g. `Studio Mac` (UTF-8) |
| Port (SRV) | **47290** by default. Always use the SRV port, because users may change it. |
| Addresses | A/AAAA records for every LAN interface |

TXT records (all values are ASCII/UTF-8 strings):

| Key | Example | Meaning |
|---|---|---|
| `pv` | `1` | Highest protocol version the server speaks |
| `pmin` | `1` | Lowest protocol version the server accepts |
| `app` | `0.1.0` | Desktop app version |
| `name` | `Studio Mac` | Device name (same as the instance name) |
| `id` | `3f2a…` (32 hex chars) | Stable server UUID. Use it to recognise a desktop you already paired with, even after its IP changes. |

Notes for the iOS side:
* Browse with `NWBrowser(for: .bonjour(type: "_wheelsync._tcp", domain: nil), using: .tcp)`.
* Info.plist needs `NSBonjourServices = ["_wheelsync._tcp"]` and an `NSLocalNetworkUsageDescription`.
* If `pmin` is greater than your highest version, or `pv` is lower than your lowest, show "Update required" and do not connect.
* Fallback: users can type `host:port`. The server is reachable without mDNS.

---

## 3. Transport

* **WebSocket** (RFC 6455) over plain TCP: `ws://<host>:<port>/`. The server ignores the path. TLS is not used (LAN only, see §12).
* **Every message is exactly one binary WebSocket message.** The server rejects text frames with `Error(Malformed)`.
* The server disables Nagle (`TCP_NODELAY`). Clients should do the same (`NWProtocolTCP.Options.noDelay = true`).
* WebSocket-level ping/pong frames are allowed but are **not** a substitute for the protocol `Ping` (§6.2).

### 3.1 Primitive encodings

All multi-byte values are **little-endian**.

| Name | Size | Encoding |
|---|---|---|
| `u8` `u16` `u32` `u64` | 1/2/4/8 | unsigned integers |
| `f32` `f64` | 4/8 | IEEE-754 binary32/binary64 |
| `bool` | 1 | `0` = false, `1` = true. Any other value makes the frame malformed. |
| `str` | 2 + n | `u16` byte length n, then n bytes of UTF-8 (no terminator, max 65535 bytes) |
| `bytes16` | 16 | raw bytes (UUIDs) |
| `deck` | 1 | `u8`: `0` = Deck A, `1` = Deck B. Other values make the frame malformed. |
| `opt_time` | 8 | `f64` seconds. **`-1.0` means "none"** (any negative value decodes as none). |
| `track_id` | 8 | `u64`. Library ids start at 1. **`0` means "none / empty deck"**. |
| `bpm` | 4 | `f32`. **`0.0` means unknown.** |
| `key` | 1 | `u8` Camelot index `(number − 1) × 2 + (B ? 1 : 0)`, so `0` = 1A, `1` = 1B, … `14` = 8A, `23` = 12B. **`0xFF` = unknown.** The desktop detects the key when a track is first loaded, so tracks that were never loaded, and tracks without a clear key, have `0xFF`. |

Times are in **seconds of track time** unless stated otherwise. A position of 10.0 always means 10 s into the file, whatever the tempo.

### 3.2 Frame header (8 bytes)

| Offset | Type | Field | Notes |
|---|---|---|---|
| 0 | `u16` | `type` | Message type code (§4) |
| 2 | `u16` | `flags` | Reserved. Senders write `0`; receivers ignore it. |
| 4 | `u32` | `seq` | Sender's sequence number. Starts at 1, +1 per frame, wraps. Each direction has its own counter. The server quotes the client's `seq` in `Error.ref_seq`. |
| 8 | … | payload | Layout per message type. Length is the rest of the WebSocket message. |

### 3.3 Robustness rules (both directions)

1. **Unknown message types are ignored silently.** Log them if you like, but never disconnect because of one.
2. **Trailing payload bytes are ignored.** Newer peers may append fields (§11).
3. A frame that is truncated, has an invalid enum or bool value, or has invalid UTF-8 is malformed. The server replies `Error(Malformed, ref_seq)` and keeps the connection.
4. Float controls that are NaN or ±∞ are ignored. Out-of-range values are clamped to the documented range.

---

## 4. Message type registry

Direction: **C→S** client to server, **S→C** server to client.

| Code | Name | Dir | § |
|---|---|---|---|
| `0x0001` | Hello | C→S | 5.1 |
| `0x0002` | HelloAck | S→C | 5.1 |
| `0x0003` | PairPin | C→S | 5.2 |
| `0x0004` | PairResult | S→C | 5.2 |
| `0x0005` | Goodbye | both | 5.3 |
| `0x0006` | ControlRole | S→C | 5.4 |
| `0x0007` | TakeControl | C→S | 5.4 |
| `0x0010` | Ping | C→S | 6.2 |
| `0x0011` | Pong | S→C | 6.2 |
| `0x0100` | Transport | C→S | 7.1 |
| `0x0101` | JogTouch | C→S | 7.2 |
| `0x0102` | Jog | C→S | 7.2 |
| `0x0103` | Pitch | C→S | 7.3 |
| `0x0104` | Seek | C→S | 7.4 |
| `0x0110` | Crossfader | C→S | 7.5 |
| `0x0111` | CrossfaderCurve | C→S | 7.5 |
| `0x0112` | ChannelFader | C→S | 7.6 |
| `0x0113` | Trim | C→S | 7.6 |
| `0x0114` | Eq | C→S | 7.6 |
| `0x0115` | Filter | C→S | 7.6 |
| `0x0116` | MasterVolume | C→S | 7.6 |
| `0x0117` | HeadphoneCue | C→S | 7.7 |
| `0x0118` | HeadphoneMix | C→S | 7.7 |
| `0x0120` | Fx | C→S | 7.8 |
| `0x0130` | HotCue | C→S | 7.9 |
| `0x0131` | Loop | C→S | 7.10 |
| `0x0132` | Sync | C→S | 7.11 |
| `0x0200` | LibraryQuery | C→S | 8.1 |
| `0x0201` | LibraryResults | S→C | 8.1 |
| `0x0202` | PlaylistsRequest | C→S | 8.2 |
| `0x0203` | Playlists | S→C | 8.2 |
| `0x0204` | PlaylistTracksRequest | C→S | 8.2 |
| `0x0210` | LoadTrack | C→S | 8.3 |
| `0x0220` | YouTubeSearch | C→S | 8.4 |
| `0x0221` | YouTubeResults | S→C | 8.4 |
| `0x0222` | YouTubeDownload | C→S | 8.5 |
| `0x0223` | DownloadProgress | S→C | 8.5 |
| `0x0300` | DeckState | S→C | 9.1 |
| `0x0301` | DeckPosition | S→C | 9.2 |
| `0x0302` | MixerState | S→C | 9.3 |
| `0x0303` | TrackInfo | S→C | 9.4 |
| `0x0304` | Meters | S→C | 9.5 |
| `0x0310` | WaveformRequest | C→S | 9.6 |
| `0x0311` | WaveformData | S→C | 9.6 |
| `0x0400` | CueStreamRequest | C→S | 10 |
| `0x0401` | CueStreamConfig | S→C | 10 |
| `0x0402` | CueAudio | S→C | 10 |
| `0x0F00` | Error | S→C | 6.3 |
| `0x0F01` | Notice | S→C | 6.3 |

If a client sends a server-to-client message, the server replies `Error(UnknownMessage)`.

---

## 5. Session setup

### 5.1 Hello / HelloAck

The client's **first frame must be `Hello`**, sent within 5 s of the WebSocket opening. Otherwise the server closes the connection.

**Hello `0x0001`** (C→S)

| Type | Field | Notes |
|---|---|---|
| `u16` | `protocol_version` | Highest version the client speaks (`1`) |
| `u16` | `min_protocol_version` | Lowest version the client accepts (`1`) |
| `bytes16` | `client_id` | Random UUID created once per install and persisted. It identifies the device for pairing. |
| `str` | `device_name` | e.g. `Henry's iPad`. Shown on the desktop. May change between sessions: `client_id` is what identifies the device. |
| `str` | `app_version` | Client app version |
| `str` | `pairing_token` | Token from an earlier `PairResult`, or empty |

**Version negotiation:** the server accepts if `client.protocol_version ≥ server_min` and `client.min_protocol_version ≤ server_max`. The session then uses `min(client.protocol_version, server_max)`. If the ranges don't overlap, the server sends `Error(IncompatibleVersion)` then `Goodbye(ProtocolError)` and closes.

**HelloAck `0x0002`** (S→C)

| Type | Field | Notes |
|---|---|---|
| `u16` | `protocol_version` | Version used for this session |
| `bytes16` | `server_id` | Same as the mDNS TXT `id` |
| `str` | `server_name` | |
| `str` | `app_version` | |
| `u8` | `status` | `0` = **Accepted** (token valid, session live), `1` = **PinRequired** |
| `u32` | `session_id` | For logs |

When the status is Accepted, the server immediately pushes the full state (§9).

### 5.2 Pairing (first connection only)

If the status is PinRequired, the desktop shows a **6-digit PIN** prominently. The user types it on the iPad.

**PairPin `0x0003`** (C→S): `str pin`. Six ASCII digits, e.g. `"042917"`. Keep leading zeros.

**PairResult `0x0004`** (S→C)

| Type | Field | Notes |
|---|---|---|
| `bool` | `success` | |
| `str` | `token` | 32 lowercase hex chars (128 bits) when `success`, empty otherwise |
| `u8` | `attempts_remaining` | Wrong-PIN attempts left before lockout |

* On success: store `token` and `server_id` in the Keychain. The session is now paired and state starts flowing. On later connections, put the token in `Hello` to skip the PIN.
* The token is tied to `client_id`. Changing `client_id` means pairing again.
* After **5 consecutive wrong PINs** (counted across the whole server), the server sends `PairResult(success=false, attempts_remaining=0)`, `Error(PairingLocked)` and `Goodbye(ProtocolError)`, then closes. The desktop then shows a **new** PIN.
* Before pairing, only `PairPin`, `Ping` and `Goodbye` are allowed. Anything else gets `Error(NotPaired, ref_seq)`.
* The desktop user can revoke all pairings. A revoked client gets `PinRequired` on its next Hello and must pair again.

### 5.3 Goodbye `0x0005` (both directions)

| Type | Field |
|---|---|
| `u8` | `reason`: `0` Normal, `1` ServerShutdown, `2` Replaced, `3` Timeout, `4` ProtocolError |
| `str` | `message` (human-readable) |

The sender closes the socket after Goodbye.
* **Replaced** (`2`): the same `client_id` connected again, for example after a network change, so the older session is closed. Don't auto-reconnect when you receive this. It means *you* already have a newer connection.
* **ServerShutdown** (`1`): reconnect with backoff (1 s, 2 s, 4 s … max 10 s). Rediscover through mDNS in case the address changed.

### 5.4 Active controller and viewers

At most one paired device is the **active controller**. Every other paired device is a **viewer**: it gets the same state and may browse, but it can't change anything.

**ControlRole `0x0006`** (S→C)

| Type | Field | Notes |
|---|---|---|
| `u8` | `role` | `0` = **Viewer**, `1` = **Active** |
| `str` | `controller` | `device_name` of the device in control (your own if you are Active). Empty if no connected device is in control. |

The server sends it when the session becomes live, before the state snapshot (§9), again whenever either field changes, and in answer to every TakeControl.

**TakeControl `0x0007`** (C→S): no payload. The sender becomes the active controller at once, without asking the device that had control. That device becomes a viewer. Both get a ControlRole. A device that is already Active stays Active. Send this only when the user explicitly asks for it.

**Who is in control**
* A device becomes Active when its session becomes live and no other paired device is connected, or when it sends TakeControl.
* The role belongs to the device (`client_id`), not to the connection. If the active controller drops out, nobody else is promoted: the viewers get a ControlRole with an empty `controller`, and any of them may take control. If nobody has when the device returns, it is Active again.

**What a viewer may not do:** send the controls of §7, LoadTrack (§8.3) or YouTubeDownload (§8.5). The server ignores them and replies `Error(NotActive, ref_seq)`. Everything else works: library queries, playlists, YouTube search, waveforms, the cue stream and Ping.

**Handover:** the server releases whatever the previous controller was still holding, as if it had sent `JogTouch(false)` and `CueUp` for each deck it was touching. Playback and all other settings carry on unchanged. A LoadTrack or download that was accepted before the handover still completes. Controls that cross with a handover get `Error(NotActive)`, so a client should not show that error for fire-and-forget controls.

**Compatibility:** desktops that predate roles never send ControlRole and let every device control the engine, so a client should assume it may control until told otherwise. Clients that predate roles ignore ControlRole, and see `Error(NotActive)` while they are viewers.

---

## 6. Liveness and status

### 6.1 Server push cadence
After pairing, the server checks the engine every **33 ms (30 Hz)** and sends only what changed (§9).

### 6.2 Ping / Pong (heartbeat + clock sync)

**Ping `0x0010`** (C→S): `u64 client_time_us`, the client's monotonic clock in µs.
**Pong `0x0011`** (S→C): `u64 client_time_us` (echoed), `u64 server_time_us` (the server's monotonic clock, µs since server start).

* Clients **must send a Ping every 1 s.** If the server hears nothing from a client for **5 s**, it sends `Goodbye(Timeout)` and closes.
* If a client gets no Pong for 3 s, it should consider the link down and reconnect.
* Clock offset estimate: `rtt = now − client_time_us`, `offset = server_time_us − (client_time_us + rtt/2)`. Keep a short median of the samples. Use the offset to place `DeckPosition.server_time_us` on your own timeline (§9.2).

### 6.3 Error / Notice

**Error `0x0F00`** (S→C)

| Type | Field |
|---|---|
| `u16` | `code` (table below) |
| `u32` | `ref_seq`: `seq` of the client frame that caused it, `0` if none |
| `str` | `message`: English, suitable for logs or a toast |

| Code | Name | When |
|---|---|---|
| 1 | Malformed | Undecodable frame, a text frame, or the wrong first message |
| 2 | UnknownMessage | Client sent a server-to-client type |
| 3 | NotPaired | Command sent before pairing |
| 4 | BadPin | (reserved; wrong PINs are reported through PairResult) |
| 5 | PairingLocked | Too many wrong PINs |
| 6 | IncompatibleVersion | No common protocol version |
| 7 | InvalidDeck | (reserved; an invalid deck byte is reported as Malformed in v1) |
| 8 | TrackNotFound | Unknown `track_id`, or a waveform requested for a track that isn't loaded |
| 9 | LoadFailed | Decode or analysis failed |
| 10 | OutOfRange | Bad argument, e.g. a URL that isn't YouTube |
| 11 | Busy | Engine command queue full; retry |
| 12 | DownloadFailed | yt-dlp search or download failed |
| 13 | Unsupported | Feature unavailable, e.g. yt-dlp not installed on the desktop |
| 14 | Internal | Unexpected server error (e.g. a database error) |
| 15 | NotActive | A viewer sent something only the active controller may send (§5.4) |

More codes may be added. Treat an unknown code as a generic error.

Errors never close the session by themselves, except during handshake and pairing as described above.

**Notice `0x0F01`** (S→C): `u8 level` (`0` info, `1` warning), `str message`. Informational toast. Clients must accept it. Desktop servers send it for app status worth a glance, currently Auto-DJ (on/off, next track, mix start, paused by a manual takeover, resumed). Only the latest notice is delivered, on the next state push, to sessions that were connected when it was posted. Added without a version bump: the message and its encoding were already part of v1.

---

## 7. Controls (C→S)

Only the active controller may send these (§5.4).

Controls are **fire-and-forget**: there is no per-message ack. The result shows up in the state messages (§9). Every control is applied at the start of the next audio block. If the engine queue is full, the server replies `Error(Busy)`.

### 7.1 Transport `0x0100`
`deck`, `u8 action`:

| action | Name | Behaviour |
|---|---|---|
| 0 | Play | Start playing. If CUE is held (preview), playback continues after CUE is released. |
| 1 | Pause | Stop |
| 2 | TogglePlay | Play ↔ Pause |
| 3 | CueDown | CDJ-style CUE press. **Playing**: jump to the cue point and pause. **Paused at the cue point**: preview (play while held). **Paused elsewhere**: set the cue point here. |
| 4 | CueUp | CUE release. If previewing: return to the cue point and pause. |
| 5 | JumpToStart | Seek to the track's **start** and keep the play state. The start is where the music begins: the first beat-grid line at or after the first audible onset (the onset itself without a grid; 0 for silence, or for a stream that is still downloading). The literal file start stays reachable with `Seek(0)`. |

Send CueDown on touch-down and CueUp on touch-up.

### 7.2 Jog wheel

**JogTouch `0x0101`**: `deck`, `bool touched`. Send this on platter touch-down and touch-up, **only in vinyl (scratch) mode**. While touched, the record is held: the playhead stops following the tempo and follows the platter instead.

**Jog `0x0102`**: `deck`, `u8 mode`, `f32 delta_revs`
* `delta_revs`: platter rotation **since the previous Jog message** for this deck, in revolutions. Positive = clockwise (forward). Add up touch movement and send at most **once per display frame** (≤ 120 Hz). Don't send zero deltas.
* `mode` `1` = **Scratch**. While JogTouch is held, 1 revolution = **1.8 s** of audio (33⅓ RPM). The server follows the platter with about 10 ms of smoothing, so backspins and baby scratches sound continuous.
* `mode` `0` = **Bend** (outer ring / non-vinyl). While playing, the tempo is bent by `+1.0 × delta_revs` (clamped to ±0.9), decaying back to 0 with τ ≈ 80 ms.
* Any mode while **paused and not touched**: **search**. The playhead moves by `delta_revs × 1.8 s`.

### 7.3 Pitch `0x0103`
`deck`, `f32 position` (−1…+1, fader position, 0 = centre), `u8 range_pct` (e.g. 8, 16, 50).
Tempo ratio = `1 + position × range_pct/100`. In v1 tempo works like a turntable: pitch follows tempo, with no key-lock. Moving pitch on a deck turns off its Sync lock.

### 7.4 Seek `0x0104`
`deck`, `f64 position_s`, clamped to [0, duration]. Use it for needle-drop on the waveform.

### 7.5 Crossfader
**Crossfader `0x0110`**: `f32 position`, −1 (full A) … +1 (full B).
**CrossfaderCurve `0x0111`**: `u8 curve`: `0` Smooth (constant power), `1` Linear, `2` Sharp (cut/scratch: each side reaches full level within 5 % of travel).

### 7.6 Channel strip and master
| Code | Name | Payload | Range |
|---|---|---|---|
| `0x0112` | ChannelFader | `deck`, `f32 value` | 0…1 (gain = value², so ½ travel ≈ −12 dB) |
| `0x0113` | Trim | `deck`, `f32 gain_db` | −12…+12 dB |
| `0x0114` | Eq | `deck`, `u8 band` (`0` low, `1` mid, `2` high), `f32 gain_db` | −26 (kill) … +6 dB. Low shelf 200 Hz, mid peak 1 kHz, high shelf 4 kHz. |
| `0x0115` | Filter | `deck`, `f32 value` | −1 low-pass (down to 60 Hz) … 0 off (dead zone ±0.02) … +1 high-pass (up to 8 kHz) |
| `0x0116` | MasterVolume | `f32 value` | 0…1 linear; the master output is soft-limited at 0 dBFS |

### 7.7 Headphone cue
**HeadphoneCue `0x0117`**: `deck`, `bool enabled`. Sends the channel, pre-fader, to the cue bus.
**HeadphoneMix `0x0118`**: `f32 value`: 0 = cue bus only … 1 = master only.
The iPad's headphone feed (§10) carries this cue mix.

### 7.8 Fx `0x0120`
`deck`, `u8 kind`, `u8 action`, `f32 amount`, `f32 beats`

| kind | Effect | `amount` | `beats` |
|---|---|---|---|
| 0 | Echo | wet level 0…1 | delay length in beats (tempo-synced, max 2 s) |
| 1 | Reverb | wet level 0…1 | (unused) |
| 2 | FilterSweep | depth 0…1 | LFO period in beats |
| 3 | BeatLoop | (unused) | loop length in beats |

`action`: `0` Off, `1` On, `2` Toggle, `3` SetParams (update amount and beats without changing on/off).
`amount` (clamped 0…1) and `beats` (clamped 1/32…64; values ≤ 0 or non-finite are ignored) are stored with **every** action.
Echo and Reverb **spill over**: turning them off lets the tail decay for up to 4 s.
BeatLoop On = an auto loop of `beats` from the nearest beat (§7.10 AutoBeat). Off = exit the loop.
Without a detected BPM, tempo-synced effects assume 120 BPM.

### 7.9 HotCue `0x0130`
`deck`, `u8 index` (0…7; ≥ 8 is malformed), `u8 action`: `0` Set (store the current position), `1` Jump (go there and keep the play state; **if the slot is empty, Jump sets it**), `2` Clear.
Hot cues belong to the track. The desktop stores them in its library within about 100 ms and restores them whenever the track is loaded, on either deck. If the same track is on both decks, an edit on one deck shows up on the other only after a reload.

### 7.10 Loop `0x0131`
`deck`, `u8 action`, `f32 beats`

| action | Name | Behaviour |
|---|---|---|
| 0 | LoopIn | Mark the loop start at the playhead (clears loop out) |
| 1 | LoopOut | Mark the loop end at the playhead (must be after IN) and activate the loop |
| 2 | Exit | Deactivate the loop (points are kept) |
| 3 | Reloop | Reactivate the stored loop and jump to IN |
| 4 | AutoBeat | Loop of `beats` beats (default 4 if ≤ 0) starting at the nearest beat-grid line |
| 5 | Halve | Halve the length (IN fixed) |
| 6 | Double | Double the length |

Loops are sample-accurate. `beats` is ignored except for AutoBeat.

### 7.11 Sync `0x0132`
`deck`, `u8 action`: `0` BeatMatchOnce (match this deck's tempo **and beat phase** to the other deck), `1` Enable (beat-match, then keep the tempo locked to the other deck; that deck becomes the leader and loses its own lock), `2` Disable.
This needs a BPM on both decks. Otherwise nothing changes, and DeckState shows `sync_enabled = false`. The pitch range widens automatically (8 → 16 → 50 → 100 %) when needed.

---

## 8. Library

### 8.1 LibraryQuery `0x0200` → LibraryResults `0x0201`

**LibraryQuery**: `u32 request_id`, `str query`, `u32 offset`, `u16 limit` (0 → 100, max 500).
Every word in `query` must prefix-match the title or artist. Matching ignores case and accents, punctuation is ignored, and results are ranked by relevance. An empty query lists all tracks, newest first.

**LibraryResults**: `u32 request_id`, `u32 total`, `u32 offset`, `u16 count`, then `count × TrackSummary`.

**TrackSummary** layout:

| Type | Field |
|---|---|
| `u64` | `id` |
| `str` | `title` |
| `str` | `artist` (may be empty) |
| `u32` | `duration_ms` (0 = unknown) |
| `bpm` | `bpm` |
| `key` | `key` |
| `u8` | `source`: `0` local file, `1` YouTube |

### 8.2 Playlists (crates)
**PlaylistsRequest `0x0202`**: `u32 request_id`.
**Playlists `0x0203`**: `u32 request_id`, `u16 count`, then `count ×` { `u64 id`, `str name`, `u32 track_count` }, sorted by name.
**PlaylistTracksRequest `0x0204`**: `u32 request_id`, `u64 playlist_id`, `u32 offset`, `u16 limit`. The reply is a **LibraryResults** with the same `request_id`, in playlist order. A playlist may contain the same track more than once.

### 8.3 LoadTrack `0x0210`
Active controller only (§5.4).

`deck`, `u64 track_id`. The server decodes the track, which takes about 0.2–2 s, then loads it. BPM, beat grid and key are analysed in the background after import, stored and reused. If that hasn't happened yet, loading does it and takes a little longer. The deck stops with the playhead and cue point on the track's start (see JumpToStart, §7), loops reset, and the track's stored hot cues are restored (they are already in the first `DeckState` with the new `track_id`).
* Success: `DeckState` with the new `track_id`, then `TrackInfo`.
* Failure: `Error(TrackNotFound | LoadFailed | Busy, ref_seq)`.

### 8.4 YouTubeSearch `0x0220` → YouTubeResults `0x0221`
**YouTubeSearch**: `u32 request_id`, `str query`, `u8 limit` (clamped 1…50).
**YouTubeResults**: `u32 request_id`, `u16 count`, then `count ×` { `str video_id`, `str url`, `str title`, `str uploader`, `u32 duration_s` (0 = unknown) }.
Errors: `Error(Unsupported)` if yt-dlp is missing on the desktop, `Error(DownloadFailed)` otherwise. A search takes 1–5 s, so show a spinner.

### 8.5 YouTubeDownload `0x0222` → DownloadProgress `0x0223`
Active controller only (§5.4).

**YouTubeDownload**: `u32 request_id`, `str url`. Accepts watch, youtu.be, shorts, embed and music URLs, or a bare 11-character video id.
**DownloadProgress**: `u32 request_id`, `u8 state`, `f32 percent` (0…100), `track_id` (set when Done), `str message`.

| state | Meaning |
|---|---|
| 0 | Queued (the desktop allows 2 concurrent downloads) |
| 1 | Downloading (`percent` updates in ≥ 1 % steps) |
| 2 | Converting (ffmpeg is extracting audio to M4A/AAC) |
| 3 | Done: `track_id` is the new (or existing) library track; `message` = title |
| 4 | Failed: `message` = reason |

`Done` doesn't wait for the BPM and key analysis, so the new track's `bpm` and `key` may be missing from LibraryResults at first. There is no message for a finished analysis. A client that shows such tracks should repeat its query every few seconds while the list is visible, backing off if nothing changes, because some tracks never get a BPM or key. Loading a track also fills them in.

If the video is already in the library, the server skips the download and replies Done straight away with the existing `track_id`.

---

## 9. State (S→C)

After the session becomes live, the server sends `ControlRole` (§5.4) and then an initial snapshot: `DeckState` A and B, `DeckPosition` A and B, `MixerState`, `Meters`, and `TrackInfo` A and B (`TrackInfo` may arrive a little later). After that it only sends what changed, at up to 30 Hz:

| Message | Sent when |
|---|---|
| DeckState | Any deck field other than position changes |
| DeckPosition | Play state or position changes (so ~30 Hz while playing) |
| MixerState | Any mixer value changes, from the active controller or the desktop UI |
| TrackInfo | The loaded track changes |
| Meters | Levels change |

### 9.1 DeckState `0x0300` (173 bytes)

| Off | Type | Field | Notes |
|---|---|---|---|
| 0 | `deck` | `deck` | |
| 1 | `u16` | `flags` | bit0 playing · bit1 loop_active · bit2 sync_enabled · bit3 jog_touched · other bits reserved |
| 3 | `track_id` | `track_id` | 0 = empty deck |
| 11 | `f64` | `position_s` | Also sent in DeckPosition |
| 19 | `f64` | `duration_s` | |
| 27 | `f32` | `tempo_ratio` | From the pitch fader (1.0 = original) |
| 31 | `f32` | `pitch_position` | −1…1 |
| 35 | `u8` | `pitch_range_pct` | |
| 36 | `bpm` | `original_bpm` | Track BPM at tempo 1.0. Effective BPM = `original_bpm × tempo_ratio`. |
| 40 | `f64` | `beat_offset_s` | First beat-grid line. Grid = `beat_offset_s + k × 60/original_bpm`. |
| 48 | `key` | `key` | |
| 49 | `f64` | `cue_point_s` | |
| 57 | 8 × `opt_time` | `hot_cues[0..8]` | |
| 121 | `opt_time` | `loop_in_s` | |
| 129 | `opt_time` | `loop_out_s` | |
| 137 | 4 × { `bool enabled`, `f32 amount`, `f32 beats` } | `fx[kind]` | Indexed by Fx kind (Echo, Reverb, FilterSweep, BeatLoop) |

### 9.2 DeckPosition `0x0301` (22 bytes)
`deck`, `bool playing`, `f64 position_s`, `f32 effective_tempo` (= tempo_ratio; momentary jog bend excluded), `u64 server_time_us` (the server clock when sampled, §6.2).

**Client extrapolation.** Between updates, draw the playhead at
`position_s + playing × effective_tempo × (now_server_us − server_time_us)/1e6`.
When a new update arrives, snap to it if the jump is more than 50 ms; otherwise blend over about 100 ms. Loops wrap on the server, so a backwards jump while `loop_active` is expected.

### 9.3 MixerState `0x0302` (63 bytes)
| Type | Field |
|---|---|
| `f32` | `crossfader` |
| `u8` | `curve` |
| `f32` | `master_volume` |
| `f32` | `headphone_mix` |
| 2 × channel | Deck A then Deck B. Each: `f32 fader`, `f32 trim_db`, `f32 eq_low_db`, `f32 eq_mid_db`, `f32 eq_high_db`, `f32 filter`, `bool cue` |

### 9.4 TrackInfo `0x0303`
`deck`, `bool has_track`, then `TrackSummary` (§8.1) **only if** `has_track`, then `f64 beat_offset_s`.

### 9.5 Meters `0x0304` (16 bytes)
`f32 deck_a`, `f32 deck_b`, `f32 master_l`, `f32 master_r`. Each is the linear peak of the last audio block: deck levels post-fader, master post-limiter. Smooth them on the client (for example, hold for 300 ms, then decay at 20 dB/s).

### 9.6 Waveforms

**WaveformRequest `0x0310`** (C→S): `u32 request_id`, `u64 track_id`, `u8 kind` (`0` Overview, `1` Detail), `u32 start_bin`, `u32 bin_count` (0 = as many as allowed).
**WaveformData `0x0311`** (S→C):

| Type | Field | Notes |
|---|---|---|
| `u32` | `request_id` | |
| `u64` | `track_id` | |
| `u8` | `kind` | |
| `u32` | `sample_rate` | Of the source file |
| `u32` | `samples_per_bin` | Source frames per bin |
| `u32` | `total_bins` | Of the whole waveform at this resolution |
| `u32` | `start_bin` | |
| `u32` | `n` | Bins in this message |
| `n × 4` bytes | bins | Each bin: `u8 peak`, `u8 low`, `u8 mid`, `u8 high` |

* Bin `i` covers source frames `[i·spb, (i+1)·spb)`, i.e. track time `i·spb / sample_rate` seconds.
* `peak` = max |sample| over the bin × 255 (full scale = 255). `low`/`mid`/`high` = band RMS × √2 × 255 for < 200 Hz, 200 Hz – 4 kHz and > 4 kHz (one-pole band split), clamped to 255. Suggested colouring: R = low, G = mid, B = high, with height = peak.
* **Overview**: at most 2048 bins for the whole track (`samples_per_bin` is a multiple of 256). It usually fits in one message.
* **Detail**: `samples_per_bin = 256` (≈172 bins/s at 44.1 kHz). At most **8192 bins per message**, so request chunks around the playhead and cache them.
* Waveforms are only available for tracks **currently loaded on a deck**. Otherwise the server replies `Error(TrackNotFound)`. Request the overview when `TrackInfo` arrives.

---

## 10. Headphone cue stream (iPad monitoring)

The iPad can monitor the **headphone cue bus**: the channels with HeadphoneCue enabled, taken pre-fader and blended with master by HeadphoneMix. The usual setup is to cue the deck that isn't playing on the master, so the DJ can beat-match on iPad headphones while the desktop drives the speakers. If no channel has HeadphoneCue enabled (and HeadphoneMix is 0), the stream carries silence.

HeadphoneCue (§7.7) only routes a channel to the cue bus; the desktop has no headphone output of its own. A client with a per-channel headphone button should therefore make sure the stream is running when the user cues a channel, and show when the cue is not reaching the headphones (stream starting, declined, silent, no headphones plugged in) rather than lighting the button regardless.

### 10.1 Codecs

| `codec` | Name | CueAudio payload | `codec_config` | Desktop status |
|---|---|---|---|---|
| `1` | PCM s16le | Interleaved signed 16-bit little-endian samples | Empty | **Streams** |
| `2` | Opus | One Opus packet (§10.3) | `OpusHead`, 19 bytes (§10.3) | **Streams** |

Opus is the compressed codec. PCM is the baseline and fallback: every server that streams at all can send it. Other values make the frame malformed. `0` is retired: early drafts assigned it to a codec that no release ever streamed, and it must not be reused.

### 10.2 Messages

**CueStreamRequest `0x0400`** (C→S)

| Type | Field | Notes |
|---|---|---|
| `bool` | `enable` | `false` stops the stream. The other fields are then ignored but must be valid. |
| `u8` | `codec` | Preferred codec (§10.1) |
| `u32` | `sample_rate` | Preferred rate in Hz. Recommended: 48000 |
| `u8` | `channels` | `1` = mono downmix, anything else = stereo |
| `u16` | `bitrate_kbps` | Target for compressed codecs, clamped to the codec's range. `0` = the server's default (Opus: 128). Ignored for PCM. |
| `u8` | `accept_codecs` | Codecs the client can also play: bit *n* set = codec *n* (so `0x02` = PCM). **Appended field; default `0`** (only `codec`) if the client doesn't send it. |
| `u32` | `request_id` | Chosen by the client, different for each request and not 0. Comes back in the CueStreamConfig. **Appended field; default `0`.** |

The server uses `codec` if it can, otherwise a codec from `accept_codecs`, otherwise it declines. It **never** answers `accepted = true` with a codec the client did not name. A request while a stream is running replaces that stream (new `stream_id`).

Requests by use case:
* PCM only: `codec = 1`. About 1.5 Mbit/s for 48 kHz stereo.
* Opus, or PCM if the desktop can't encode it: `codec = 2`, 48000 Hz, 2 ch, 128 kbps, `accept_codecs = 0x02`.

Desktops released before Opus was assigned answer `codec = 2` with `Error(Malformed, ref_seq)` and keep the connection. Retry with `codec = 1` when that happens.

**CueStreamConfig `0x0401`** (S→C)

| Type | Field | Notes |
|---|---|---|
| `bool` | `accepted` | |
| `u32` | `stream_id` | Identifies CueAudio frames. Never 0 for an accepted stream. |
| `u8` | `codec` | Codec actually used (the requested one when declined) |
| `u32` | `sample_rate` | **Actual rate. It may differ from the request**, so configure the decoder from this field. |
| `u8` | `channels` | Actual channel count |
| `u16` | `bitrate_kbps` | Actual bitrate (PCM: `sample_rate × channels × 16 / 1000`) |
| `u16` | `frames_per_packet` | Sample frames per CueAudio: 480 for PCM, see §10.3 for Opus |
| `u16` + n bytes | `codec_config` | See §10.1 |
| `str` | `reason` | Why there is no stream, if `accepted` is false |
| `u32` | `request_id` | The `request_id` of the CueStreamRequest this belongs to. **Appended field; default `0`.** |

The server sends it in reply to every CueStreamRequest, in the order of the requests, and always before the first CueAudio of the stream. The reply to `enable = false` has `accepted = false`. The server may also send `accepted = false` on its own later, which means the running stream has ended. It then carries the `request_id` that started the stream. The desktop does this when the engine stops delivering audio for about a second (its sound card stopped or went away), or when the engine itself goes away; `reason` says which. A client should show the reason and let the user ask again.

**Matching answers to requests:** a client that switches the stream off and on again quickly has two requests under way, and the first answer (`accepted = false`) belongs to "off". Ignore every CueStreamConfig whose `request_id` isn't that of your latest request. Desktops that predate the field send none (decoded as `0`); they do answer in order, so count the unanswered requests and act only on the answer to the last one.

**CueAudio `0x0402`** (S→C)

| Type | Field | Notes |
|---|---|---|
| `u32` | `stream_id` | Drop frames of other streams |
| `u32` | `seq` | Packet counter, starts at 0 per stream, wraps |
| `u64` | `pts_samples` | Position of the packet's first frame on the stream timeline, in sample frames at `sample_rate`. Starts at 0. |
| `u32` + n bytes | `payload` | One packet in the stream's codec |

**PCM payload:** exactly `frames_per_packet × channels × 2` bytes. Each frame is left then right, each sample is little-endian two's complement: L = 0.5, R = −1.0 is `00 40 01 80`. The desktop does not resample PCM: it sends the audio engine's own rate, which is that of its sound card (48000 or 44100 Hz on most machines).

**Gaps:** the transport is TCP, so packets are never lost or reordered on the way. If the client or the network is too slow, the server drops audio and skips `seq` by about the number of packets missing (at least 1). `pts_samples` gives the exact gap, which need not be a multiple of `frames_per_packet`.

Client guidance: keep a jitter buffer of about 40–60 ms and conceal gaps on `seq` with silence (or the codec's loss concealment). The desktop's clock and the iPad's drift apart slowly, so trim or stretch the buffer now and then. Expect headphone latency of roughly 60–90 ms. That works for cueing and pre-listening. It is too slow for scratching on headphones, and that is expected.

### 10.3 Opus (codec `2`)

> Status: implemented by the desktop (libopus, 10 ms packets, constrained VBR) and the iPad app.

* **Packing:** each CueAudio payload is exactly **one Opus packet** as defined in RFC 6716 §3, starting with its TOC byte. No Ogg, RTP or length prefix, and not the self-delimiting framing of RFC 6716 appendix B. The packet length is CueAudio's `n`. A packet holds exactly one Opus frame (TOC code 0), so it is 2 to 1276 bytes: the TOC byte plus 1 to 1275 bytes of frame data.
* **Byte order:** the Opus packet is an opaque byte string. Copy it unchanged and do not swap bytes. All fields around it (`stream_id`, `seq`, `pts_samples`, `n`) and the multi-byte fields in `OpusHead` are little-endian.
* **Rate:** `sample_rate` is always **48000**, which is Opus's own clock. `pts_samples` and `frames_per_packet` count 48 kHz frames, whatever bandwidth the encoder picks. A server whose engine runs at another rate resamples before encoding.
* **Channels:** 1 or 2, matching `OpusHead`.
* **Frame size:** constant for the stream and declared in `frames_per_packet`: `240` (5 ms), `480` (10 ms, recommended), or `960` (20 ms). `pts_samples` advances by this amount per packet.
* **Bitrate:** 32–256 kbps. Recommended: 128 for stereo. VBR is allowed, so payload sizes vary.
* **No DTX:** the server sends a packet for every frame, including silence, so a jump in `seq` always means missing audio.
* **Gaps:** for each missing packet call the decoder's loss concealment once (`opus_decode` with a null packet), or output silence if the decoder has none (Apple's `AudioConverter`). For more than 5 missing packets, reset the decoder and output silence.
* **Decoder start:** each stream starts with a freshly reset encoder. Discard the first `pre_skip` decoded frames.

`codec_config` is the 19-byte identification header of RFC 7845 §5.1 with channel mapping family 0:

| Off | Type | Field | Value |
|---|---|---|---|
| 0 | 8 bytes | magic | ASCII `OpusHead` |
| 8 | `u8` | version | `1` |
| 9 | `u8` | channel count | `1` or `2` |
| 10 | `u16` | `pre_skip` | Encoder delay in 48 kHz frames, e.g. 312 |
| 12 | `u32` | input sample rate | The engine's rate before resampling. Information only. |
| 16 | `i16` | output gain | `0` |
| 18 | `u8` | channel mapping family | `0` |

Example for 48 kHz stereo with `pre_skip` = 312:
`4F 70 75 73 48 65 61 64 | 01 | 02 | 38 01 | 80 BB 00 00 | 00 00 | 00`

---

## 11. Versioning and compatibility

* `protocol_version` is a single integer. This document describes **1**.
* **Additive changes do not bump the version:** new message types, new fields **appended** to the end of a payload, new enum values in *new* messages, and new flag bits. Section 3.3 (ignore unknown types and trailing bytes) is what makes this safe. When a field is appended, the spec gives its default for peers that don't send it.
* **Breaking changes bump the version.** These are: changing or removing an existing field, changing a field's meaning or units, or adding a value to an existing enum that old peers would reject. One exception: a new `codec` value in §10 is not breaking, because the server never uses a codec the client did not name, and an old server's `Error(Malformed)` is a defined answer. The server keeps supporting `[pmin, pv]` for at least one desktop release after a bump.
* Clients must not assume message ordering beyond what this document guarantees.

---

## 12. Security model (v1)

* LAN only. The server binds to all interfaces on port 47290.
* **PIN pairing** stops other people on the same Wi-Fi from taking over the decks by accident or casually. Tokens are 128-bit random values, compared in constant time and persisted on the desktop in `pairings.json`. The iPad should keep its token in the Keychain.
* **No transport encryption** in v1. Anyone on the LAN can observe the traffic, and a determined attacker on the LAN could inject frames after a pairing. This trade-off is accepted for v1. TLS with a certificate pinned at pairing is a later milestone.

---

## 13. Latency budget (control → audible)

Target: **< 30 ms** from touch to sound on a healthy 5 GHz Wi-Fi network.

| Stage | Budget | Notes |
|---|---|---|
| Touch sample → frame sent | ≤ 8 ms | 120 Hz touch sampling; send immediately, no batching (except jog, which is coalesced per display frame) |
| Wi-Fi one-way | 2–10 ms | `TCP_NODELAY` on both ends; one persistent socket |
| Server decode + enqueue | < 0.5 ms | Lock-free queue into the audio thread |
| Wait for next audio block | ≤ 5.3 ms | 256-frame device buffer at 48 kHz |
| Output buffer → DAC | ≈ 5.3 ms | + device/driver latency (CoreAudio is typically 1–3 ms) |
| **Total** | **≈ 15–29 ms** | |

Parameter changes are smoothed over 5 ms on the server to avoid zipper noise. That smoothing is inside the budget.

### 13.1 Client-side local echo (required for good feel)
Round-trip latency must never show in the UI:
* **Faders, knobs, crossfader:** move the on-screen control instantly from the touch. Send the value right away and on every change. While a control is being touched, and for **300 ms after release**, ignore incoming `MixerState` values for *that* control. After that, the server value wins. This handles echoes and changes made from the desktop.
* **Jog / platter:** animate the platter from the user's finger locally. When not touched, rotate it from the extrapolated play position (§9.2) at 1 rev / 1.8 s × effective tempo. Never wait for the server to draw rotation.
* **Buttons (play, cue, hot cues, loops, FX):** show a pressed state immediately. The lit or unlit state comes from `DeckState`, which normally arrives within one 33 ms tick.
* **Playhead and waveform:** always extrapolate (§9.2). Never draw raw 30 Hz positions.

---

## 14. Worked examples (hex)

These byte strings are asserted by `wheelsync-core` tests.

* Crossfader to full B (`position = 1.0`), `seq = 0x01020304`:
  `10 01 | 00 00 | 04 03 02 01 | 00 00 80 3F`
* Transport Play on Deck B, `seq = 1`:
  `00 01 | 00 00 | 01 00 00 00 | 01 | 00`
* Jog, Deck A, Scratch, `delta_revs = −0.5`, `seq = 2`:
  `02 01 | 00 00 | 02 00 00 00 | 00 | 01 | 00 00 00 BF`
* PairPin `"123456"`, `seq = 3`:
  `03 00 | 00 00 | 03 00 00 00 | 06 00 | 31 32 33 34 35 36`
* ControlRole: you are a viewer, `"iPad"` is in control, `seq = 6`:
  `06 00 | 00 00 | 06 00 00 00 | 00 | 04 00 | 69 50 61 64`
* TakeControl, `seq = 7`:
  `07 00 | 00 00 | 07 00 00 00`
* CueStreamRequest for Opus, 48 kHz stereo, 128 kbps, PCM also accepted, `request_id = 7`, `seq = 4`:
  `00 04 | 00 00 | 04 00 00 00 | 01 | 02 | 80 BB 00 00 | 02 | 80 00 | 02 | 07 00 00 00`
* CueStreamConfig accepting that request as stream 1 with 480-frame packets, `seq = 5`:
  `01 04 | 00 00 | 05 00 00 00 | 01 | 01 00 00 00 | 02 | 80 BB 00 00 | 02 | 80 00 | E0 01 | 13 00 | <19-byte OpusHead from §10.3> | 00 00 | 07 00 00 00`

## 15. Minimal client checklist

1. Browse `_wheelsync._tcp` and list desktops by `name`. Use `id` to match the saved pairing.
2. Open `ws://host:port/` with TCP_NODELAY.
3. Send `Hello` with the persisted `client_id` and the token, if you have one.
4. If PinRequired, show the PIN pad and send `PairPin`. On success, save the token.
5. Start the 1 Hz Ping and track the clock offset.
6. Render the state from DeckState, DeckPosition, MixerState, TrackInfo and Meters. Request the overview waveform when TrackInfo arrives.
7. Send controls immediately, with local echo (§13.1). While ControlRole says Viewer, disable them and offer "Take control" (§5.4).
8. On Goodbye or socket loss: reconnect with backoff, unless the reason is Replaced.
