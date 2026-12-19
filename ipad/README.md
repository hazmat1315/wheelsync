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
| `Wheelsync/Audio` | Headphone cue stream: decoder interface, PCM decoder, lock-free jitter buffer, AVAudioEngine output. |
| `Wheelsync/App` | `LinkController`, the one observable object the views use. |
| `Wheelsync/Rendering` | Metal pipelines, waveform geometry, jog wheel. |
| `Wheelsync/Views` | SwiftUI screens and controls. |
| `Wheelsync/Assets.xcassets` | App icon. Generated: edit and run `python3 Assets/generator/generate_icons.py` (standard library only) instead of changing the PNGs. |
| `WheelsyncTests` | Swift Testing suites. |

`GoldenFrames.swift` holds frames produced by the desktop's Rust codec. The Swift codec has to encode and decode them byte for byte, so if the protocol changes, regenerate them from `wheelsync-core`.

## Browsing while playing

The library is a sheet over the waveforms. It never covers the decks or the mixer: `SurfaceLayout` divides the height, and on smaller screens the decks hide their loop and FX rows while the sheet is open. Close it with the grab handle or the Library button.

Loading onto a playing deck needs a second tap on the same button within 4 seconds. The desktop then stops that deck and cues the new track at its start.

## Device name

The desktop lists this iPad as `<device name> (<model>, iOS <version>) #<id>`, and the connection screen shows the same text. iOS only reveals the user's own device name to apps with a special entitlement, so the first part is usually just "iPad". The id is the start of the per-install client id.

## Headphone cue

The app asks for the PCM fallback. Current desktops refuse every stream request, and the app then greys out the monitor button. To add a codec, write a `CueDecoder` and add its row to `CueCodecTable`; the first row is the one requested. Codec numbers the app doesn't know are turned down politely.
