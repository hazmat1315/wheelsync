import SwiftUI

/// One deck: header, overview, jog wheel, pitch, transport, hot cues, loops and FX.
struct DeckPanel: View {
    let deck: DeckID
    /// Leaves out loops and FX to make room for the library sheet.
    var isCompact = false

    @EnvironmentObject private var link: LinkController

    var body: some View {
        VStack(spacing: 6) {
            DeckHeader(deck: deck)
            OverviewStrip(deck: deck)
                .frame(height: 34)
            HStack(spacing: 8) {
                if deck == .a {
                    PitchColumn(deck: deck)
                    JogWheel(deck: deck)
                } else {
                    JogWheel(deck: deck)
                    PitchColumn(deck: deck)
                }
            }
            .frame(minHeight: 150)
            TransportRow(deck: deck)
                .frame(height: 48)
            HotCueRow(deck: deck)
                .frame(height: 42)
            if !isCompact {
                LoopRow(deck: deck)
                    .frame(height: 36)
                FXRow(deck: deck)
                    .frame(height: 54)
            }
        }
        .padding(8)
        .background(Theme.panel)
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }
}

struct DeckHeader: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController

    private var state: DeckState {
        return link.decks[deck.index]
    }

    private var title: String {
        if let incoming = link.loading[deck] {
            return "Loading \(incoming.title)"
        }
        return link.tracks[deck.index]?.title ?? "No track loaded"
    }

    private var artist: String {
        return link.tracks[deck.index]?.artist ?? ""
    }

    var body: some View {
        HStack(spacing: 8) {
            Text(deck.label)
                .font(.system(size: 18, weight: .black))
                .foregroundStyle(Color.black)
                .frame(width: 30, height: 30)
                .background(Theme.accent(deck))
                .clipShape(RoundedRectangle(cornerRadius: 6))
            VStack(alignment: .leading, spacing: 1) {
                Text(title)
                    .font(.system(size: 14, weight: .semibold))
                    .lineLimit(1)
                Text(artist)
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.dimText)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            if link.loading[deck] != nil {
                ProgressView()
            }
            clock
            VStack(alignment: .trailing, spacing: 1) {
                Text(Format.bpm(state.effectiveBPM))
                    .font(.system(size: 17, weight: .bold).monospacedDigit())
                Text(state.key?.camelot ?? "BPM")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(Theme.dimText)
            }
        }
        .frame(height: 34)
    }

    private var clock: some View {
        return TimelineView(.periodic(from: .now, by: 0.1)) { _ in
            times
        }
    }

    private var times: some View {
        let position = link.playheadPosition(deck)
        let remaining = max(0, state.durationS - position)
        return VStack(alignment: .trailing, spacing: 1) {
            Text(Format.time(position))
                .font(.system(size: 14, weight: .semibold).monospacedDigit())
            Text("-" + Format.time(remaining))
                .font(.system(size: 10).monospacedDigit())
                .foregroundStyle(Theme.dimText)
        }
    }
}

/// Whole-track waveform. Tap or drag to drop the needle.
struct OverviewStrip: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController

    var body: some View {
        GeometryReader { geometry in
            WaveformView(link: link, deck: deck, style: .overview)
                .background(Theme.track)
                .overlay {
                    Color.clear
                        .contentShape(Rectangle())
                        .gesture(needle(width: geometry.size.width))
                }
        }
        .clipShape(RoundedRectangle(cornerRadius: 4))
        .accessibilityLabel("Deck \(deck.label) overview")
    }

    private func needle(width: CGFloat) -> some Gesture {
        // Seeks once, on lift, so that a drag doesn't machine-gun the audio.
        return DragGesture(minimumDistance: 0).onEnded { gesture in
            let fraction = Double(gesture.location.x / max(width, 1))
            link.seek(deck, to: fraction * link.decks[deck.index].durationS)
        }
    }
}

struct JogWheel: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController

    private var state: DeckState {
        return link.decks[deck.index]
    }

    private var tempoText: String {
        let percent = Double(state.tempoRatio - 1) * 100
        return String(format: "%+.2f%%", percent)
    }

    var body: some View {
        ZStack {
            if MetalContext.shared == nil {
                Text("This device can't draw the jog wheel (no Metal).")
                    .font(.footnote)
            }
            JogWheelSurface(link: link, deck: deck)
            VStack(spacing: 2) {
                Text(Format.bpm(state.effectiveBPM))
                    .font(.system(size: 22, weight: .bold).monospacedDigit())
                Text(tempoText)
                    .font(.system(size: 11, weight: .medium).monospacedDigit())
                    .foregroundStyle(Theme.dimText)
            }
            .allowsHitTesting(false)
        }
        .aspectRatio(1, contentMode: .fit)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityLabel("Deck \(deck.label) jog wheel")
    }
}

struct PitchColumn: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController

    private var state: DeckState {
        return link.decks[deck.index]
    }

    var body: some View {
        VStack(spacing: 6) {
            PressPad(name: "Sync deck \(deck.label)", onPress: { link.toggleSync(deck) }) { pressed in
                PadFace(
                    text: "SYNC", tint: Theme.accent(deck), isOn: state.syncEnabled,
                    isPressed: pressed)
            }
            .frame(height: 34)
            VerticalFader(
                id: .pitch(deck), label: "Deck \(deck.label) pitch", tint: Theme.accent(deck),
                isReversed: true, showsCentre: true)
            rangeMenu
        }
        .frame(width: 54)
    }

    private var rangeMenu: some View {
        return Menu {
            ForEach(PitchMath.ranges, id: \.self) { range in
                Button("±\(range)%") {
                    link.setPitchRange(deck, range)
                }
            }
        } label: {
            Text("±\(state.pitchRangePct)%")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Theme.dimText)
                .frame(maxWidth: .infinity, minHeight: 26)
                .background(Theme.control)
                .clipShape(RoundedRectangle(cornerRadius: 5))
        }
    }
}

struct TransportRow: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController

    private var state: DeckState {
        return link.decks[deck.index]
    }

    var body: some View {
        HStack(spacing: 6) {
            PressPad(name: "Deck \(deck.label) to start", onPress: { link.jumpToStart(deck) }) {
                pressed in
                PadFace(text: "", symbol: "backward.end.fill", isPressed: pressed)
            }
            .frame(width: 50)
            PressPad(
                name: "Deck \(deck.label) cue", onPress: { link.cuePressed(deck) },
                onRelease: { link.cueReleased(deck) }
            ) { pressed in
                PadFace(text: "CUE", tint: Theme.warning, isOn: pressed, isPressed: pressed)
            }
            PressPad(name: "Deck \(deck.label) play or pause", onPress: { link.togglePlay(deck) }) {
                pressed in
                PadFace(
                    text: "", symbol: "playpause.fill", tint: Theme.play, isOn: state.playing,
                    isPressed: pressed)
            }
        }
    }
}

struct HotCueRow: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController
    @State private var isClearing = false

    private var state: DeckState {
        return link.decks[deck.index]
    }

    var body: some View {
        HStack(spacing: 4) {
            ForEach(0..<LinkProtocol.hotCueCount, id: \.self) { index in
                pad(index)
            }
            PressPad(name: "Clear a hot cue", onPress: { isClearing.toggle() }) { pressed in
                PadFace(
                    text: "", symbol: "xmark", tint: .red, isOn: isClearing, isPressed: pressed)
            }
            .frame(width: 32)
        }
    }

    private func pad(_ index: Int) -> some View {
        let isSet = state.hotCues[index] != nil
        return PressPad(
            name: "Hot cue \(index + 1)", onPress: { press(index, isSet: isSet) }
        ) { pressed in
            PadFace(
                text: "\(index + 1)", tint: Theme.hotCue(index), isOn: isSet, isPressed: pressed)
        }
    }

    private func press(_ index: Int, isSet: Bool) {
        if isClearing {
            isClearing = false
            if isSet {
                link.hotCue(deck, index, .clear)
            }
        } else {
            // Jump on an empty slot stores the cue (PROTOCOL.md §7.9).
            link.hotCue(deck, index, .jump)
        }
    }
}

struct LoopRow: View {
    let deck: DeckID

    @EnvironmentObject private var link: LinkController

    private var state: DeckState {
        return link.decks[deck.index]
    }

    private var hasLoop: Bool {
        return state.loopInS != nil && state.loopOutS != nil
    }

    var body: some View {
        HStack(spacing: 4) {
            pad("IN", isOn: state.loopInS != nil) { link.loop(deck, .loopIn) }
            pad("OUT", isOn: hasLoop) { link.loop(deck, .loopOut) }
            pad("½") { link.loop(deck, .halve) }
            pad("×2") { link.loop(deck, .double) }
            pad("4 BEAT") { link.loop(deck, .autoBeat, beats: 4) }
            pad(state.loopActive ? "EXIT" : "RELOOP", isOn: state.loopActive) {
                link.loop(deck, state.loopActive ? .exit : .reloop)
            }
        }
    }

    private func pad(
        _ text: String, isOn: Bool = false, action: @escaping () -> Void
    ) -> some View {
        return PressPad(name: "Loop \(text)", onPress: action) { pressed in
            PadFace(text: text, tint: Theme.play, isOn: isOn, isPressed: pressed)
        }
    }
}

struct FXRow: View {
    let deck: DeckID

    var body: some View {
        HStack(spacing: 6) {
            FXPad(deck: deck, kind: .echo, name: "ECHO")
            FXPad(deck: deck, kind: .reverb, name: "REVERB")
            FXPad(deck: deck, kind: .filterSweep, name: "SWEEP")
            FXPad(deck: deck, kind: .beatLoop, name: "BEAT LOOP")
        }
    }
}

/// FX trigger with its amount slider and beat length underneath.
struct FXPad: View {
    let deck: DeckID
    let kind: FXKind
    let name: String

    @EnvironmentObject private var link: LinkController

    private static let beatChoices: [Float] = [0.125, 0.25, 0.5, 0.75, 1, 2, 4, 8, 16]

    private var slot: FXSlot {
        return link.decks[deck.index].slot(kind)
    }

    private var beatsText: String {
        return slot.beats == 0.75 ? "3/4" : Format.beats(slot.beats)
    }

    var body: some View {
        VStack(spacing: 3) {
            PressPad(name: "\(name) deck \(deck.label)", onPress: { link.toggleFX(deck, kind) }) {
                pressed in
                PadFace(
                    text: name, tint: Theme.accent(deck), isOn: slot.enabled, isPressed: pressed)
            }
            HStack(spacing: 3) {
                if kind != .beatLoop {
                    menu(title: "\(Int((slot.amount * 100).rounded()))%") {
                        ForEach([100, 75, 50, 35, 25, 10], id: \.self) { percent in
                            Button("\(percent)%") {
                                link.setFX(deck, kind, amount: Float(percent) / 100)
                            }
                        }
                    }
                }
                if kind != .reverb {
                    menu(title: "\(beatsText) b") {
                        ForEach(FXPad.beatChoices, id: \.self) { beats in
                            Button(beats == 0.75 ? "3/4 beat" : "\(Format.beats(beats)) beat") {
                                link.setFX(deck, kind, beats: beats)
                            }
                        }
                    }
                }
            }
            .frame(height: 20)
        }
    }

    private func menu<Items: View>(
        title: String, @ViewBuilder items: () -> Items
    ) -> some View {
        return Menu {
            items()
        } label: {
            Text(title)
                .font(.system(size: 10, weight: .semibold).monospacedDigit())
                .foregroundStyle(Theme.dimText)
                .lineLimit(1)
                .frame(maxWidth: .infinity, minHeight: 20)
                .background(Theme.control)
                .clipShape(RoundedRectangle(cornerRadius: 4))
        }
    }
}
