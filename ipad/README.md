# Wheelsync for iPad

The touch controller for the Wheelsync desktop app. It sends gestures and shows state; the desktop mixes and plays all audio. The wire format is in [../PROTOCOL.md](../PROTOCOL.md).

SwiftUI, with Metal for the jog wheels and waveforms. iOS 26 or later, no third-party packages, no traffic outside the LAN.

## Build

The Xcode project is generated and not committed.

```sh
brew install xcodegen
cd ipad
xcodegen generate
open Wheelsync.xcodeproj        # or:
xcodebuild test -project Wheelsync.xcodeproj -scheme Wheelsync \
  -destination 'platform=iOS Simulator,name=iPhone 17 Pro'
```

Every push to `main` that changes more than Markdown files runs the unit tests and then publishes an ad-hoc signed IPA as a prerelease (`.github/workflows/ipa-release.yml`). Re-sign the IPA to install it.

The shipped app is iPad only. Debug builds also run on iPhone, because CI hosts the unit tests on an iPhone simulator.

## Layout

| Folder | Contents |
|---|---|
| `Wheelsync/Protocol` | Wire types and the binary frame codec. Foundation only. |
| `Wheelsync/Link` | Device-independent logic: the connection/pairing/reconnect state machine, clock sync, playhead extrapolation, jog tracking, local echo, meters, waveform cache. Foundation only. |
| `Wheelsync/Platform` | Network.framework WebSocket, mDNS browser, Keychain. Each sits behind a protocol. |
| `Wheelsync/Audio` | Headphone cue stream: decoder interface, Opus and PCM decoders, lock-free jitter buffer, AVAudioEngine output. |
| `Wheelsync/App` | `LinkController`, the one observable object the views use. |
| `Wheelsync/Rendering` | Metal pipelines, waveform geometry, jog wheel. |
| `Wheelsync/Views` | SwiftUI screens and controls. |
| `Wheelsync/Assets.xcassets` | App icon. Generated: edit and run `python3 Assets/generator/generate_icons.py` (standard library only) instead of changing the PNGs. |
| `WheelsyncTests` | Swift Testing suites. |

`GoldenFrames.swift` holds frames produced by the desktop's Rust codec. The Swift codec has to encode and decode them byte for byte, so if the protocol changes, regenerate them from `wheelsync-core`.

## Browsing while playing

The library is a sheet over the waveforms. It never covers the decks or the mixer: `SurfaceLayout` divides the height, and on smaller screens the decks hide their loop and FX rows while the sheet is open. Close it with the grab handle or the Library button.

Loading onto a playing deck needs a second tap on the same button within 4 seconds. The desktop then stops that deck and cues the new track at its start.

New tracks first appear without a BPM and key, because the desktop analyses them in the background. While the library is open and shows such tracks, the app fetches their page again after 2 seconds, then less often (up to every 10 seconds) while nothing changes, and fills the values in where the rows are.

## One iPad in control

With several iPads on one desktop, only one works the decks. The others show a "Viewing only" banner that names it, their decks and mixer are switched off, and they can't load or download tracks. They can still browse the library. **Take control** in the banner makes this iPad the active one straight away and turns the other into a viewer; the music keeps playing. An iPad that loses control also stops its headphone stream. `ControlRoleState` holds the role, and `LinkController.send` drops anything a viewer may not send, so a view that forgets to disable itself does no harm.

## Device name

The desktop lists this iPad as `<name> (<model>, iOS <version>) #<id>`, and the connection screen shows the same text. Set the name in the field on that screen. It is kept in UserDefaults and used from the next connection on; pairings are not affected. If the field is empty, the name is the one iOS reports, which is usually just "iPad" because iOS only reveals the real device name to apps with a special entitlement. The id is the start of the per-install client id.

## Headphone cue

Tapping a channel's headphone button cues that deck on the desktop **and** starts playing the desktop's headphone cue mix on this iPad, if it isn't playing already. Un-cueing the last channel stops a stream that was started this way. The "iPad phones" button in the master section switches the stream on and off by itself (for example to hear master through the cue/master knob); a stream started there stays on until it is switched off there.

The app asks for Opus (48 kHz stereo, 128 kbit/s) and also accepts PCM (16-bit, at the rate of the desktop's sound card, about 1.5 Mbit/s). Playback keeps a jitter buffer of about 50 ms, so it suits cueing, not scratching. The iPad's output is muted unless headphones are connected (wired, USB-C or Bluetooth), so the cue can't leak out of the speaker.

Nothing about the cue fails silently. Each channel button has a caption (`CueToggleStatus`): "Starting…", "In phones", "Plug in phones", "No audio" (the stream was accepted but nothing has arrived for a second), "Unavailable" (the desktop declined, didn't answer within 2 s, or the iPad couldn't play the stream) or "Not on iPad" (cued from the desktop while this iPad isn't listening). Every failure also shows a toast with its reason. Tapping again retries; nothing stays greyed out. After a dropped link the stream is asked for again when the link is back.

Opus is decoded by iOS itself: `OpusCueDecoder` feeds each packet to an `AVAudioConverter` (AudioToolbox, `kAudioFormatOpus`). We chose this over compiling libopus or the desktop's Rust crate for iOS because it needs no xcframework, build script or bridging code. The cost is that this API has no packet-loss concealment, so gaps play as silence. The link is TCP, so gaps only happen when the Wi-Fi can't keep up. The unit tests decode packets made by the desktop's encoder (`OpusFixture.swift`) and check the tones.

The app switches to PCM by itself if the desktop predates Opus, if the decoder can't be created, or if 10 packets in a row produce no sound.

To add a codec, write a `CueDecoder` and add its row to `CueCodecTable`; the first row is the one requested. Codec numbers the app doesn't know are turned down politely.
