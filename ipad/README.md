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
| `WheelsyncTests` | Swift Testing suites. |

`GoldenFrames.swift` holds frames produced by the desktop's Rust codec. The Swift codec has to encode and decode them byte for byte, so if the protocol changes, regenerate them from `wheelsync-core`.

## Headphone cue

The app asks for the PCM fallback. Current desktops refuse every stream request, and the app then greys out the monitor button. To add a codec, write a `CueDecoder` and add its case to `CueDecoderFactory`.
