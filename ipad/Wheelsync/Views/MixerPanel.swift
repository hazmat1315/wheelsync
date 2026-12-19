import SwiftUI

/// Two channel strips, master section and crossfader.
struct MixerPanel: View {
    /// Portrait lays the strips out sideways to save height.
    let isWide: Bool
    /// Puts the volume faders beside the knobs to make room for the library sheet (landscape only).
    var isCompact = false

    @EnvironmentObject private var link: LinkController

    var body: some View {
        VStack(spacing: 8) {
            HStack(spacing: 8) {
                ChannelStrip(deck: .a, isWide: isWide, isCompact: isCompact)
                MasterSection()
                    .frame(width: 74)
                ChannelStrip(deck: .b, isWide: isWide, isCompact: isCompact)
            }
            HStack(spacing: 8) {
                CrossfaderView()
                curveMenu
            }
            .frame(height: 46)
        }
        .padding(8)
        .background(Theme.panel)
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    private var curveMenu: some View {
        return Menu {
            Button("Smooth") { link.setCrossfaderCurve(.smooth) }
            Button("Linear") { link.setCrossfaderCurve(.linear) }
            Button("Sharp (cut)") { link.setCrossfaderCurve(.sharp) }
        } label: {
            Image(systemName: curveSymbol)
                .foregroundStyle(Theme.dimText)
                .frame(width: 36, height: 36)
                .background(Theme.control)
                .clipShape(RoundedRectangle(cornerRadius: 6))
        }
        .accessibilityLabel("Crossfader curve")
    }

    private var curveSymbol: String {
        switch link.mixer.curve {
        case .smooth: return "point.bottomleft.forward.to.point.topright.scurvepath"
        case .linear: return "line.diagonal"
        case .sharp: return "scissors"
        }
    }
}

struct ChannelStrip: View {
    let deck: DeckID
    let isWide: Bool
    let isCompact: Bool

    @EnvironmentObject private var link: LinkController

    private var tint: Color {
        return Theme.accent(deck)
    }

    private var cueStatus: CueToggleStatus {
        return link.cueStatus(deck)
    }

    var body: some View {
        layout
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder
    private var layout: some View {
        if isWide {
            HStack(spacing: 10) {
                VStack(spacing: 8) {
                    HStack(spacing: 14) {
                        trim
                        high
                        mid
                    }
                    HStack(spacing: 14) {
                        low
                        filter
                        cueButton.frame(width: 58, height: 52)
                    }
                }
                volume
            }
        } else if isCompact {
            HStack(spacing: 4) {
                VStack(spacing: 4) {
                    trim
                    high
                    mid
                    low
                    filter
                }
                VStack(spacing: 6) {
                    cueButton.frame(height: 46)
                    volume
                }
            }
        } else {
            VStack(spacing: 6) {
                trim
                high
                mid
                low
                filter
                // The caption fits inside the old height: `SurfaceFitTests` holds this layout to 500 pt.
                cueButton.frame(height: 36)
                volume.frame(minHeight: 90)
            }
        }
    }

    private var trim: some View {
        return Knob(id: .trim(deck), label: "TRIM", size: 36)
    }

    private var high: some View {
        return Knob(id: .eq(deck, .high), label: "HI", tint: tint)
    }

    private var mid: some View {
        return Knob(id: .eq(deck, .mid), label: "MID", tint: tint)
    }

    private var low: some View {
        return Knob(id: .eq(deck, .low), label: "LOW", tint: tint)
    }

    private var filter: some View {
        return Knob(id: .filter(deck), label: "FILTER", tint: Theme.warning)
    }

    /// Lit when the channel is cued; the caption says whether that reaches the iPad's headphones.
    private var cueButton: some View {
        let status = cueStatus
        return VStack(spacing: 2) {
            PressPad(
                name: "Headphone cue deck \(deck.label)",
                onPress: { link.toggleHeadphoneCue(deck) }
            ) { pressed in
                PadFace(
                    text: "", symbol: cueSymbol(status), tint: Theme.warning, isOn: status.isCued,
                    isPressed: pressed)
            }
            .accessibilityValue(status.detail)
            Text(status.label)
                .font(.system(size: 9, weight: .semibold))
                .foregroundStyle(status.isWarning ? Theme.warning : Theme.dimText)
                .lineLimit(1)
                .minimumScaleFactor(0.6)
                .frame(height: 10)
                .accessibilityHidden(true)
        }
    }

    private func cueSymbol(_ status: CueToggleStatus) -> String {
        switch status {
        case .off, .streaming, .requesting:
            return "headphones"
        case .noHeadphones, .stalled, .unavailable, .notMonitored:
            return "exclamationmark.triangle.fill"
        }
    }

    private var volume: some View {
        return HStack(spacing: 6) {
            MeterView {
                link.deckMeters[deck.index].level(at: link.now)
            }
            VerticalFader(id: .fader(deck), label: "Deck \(deck.label) volume", tint: tint)
                .frame(maxWidth: 50)
        }
    }
}

struct MasterSection: View {
    @EnvironmentObject private var link: LinkController

    var body: some View {
        VStack(spacing: 8) {
            Knob(id: .masterVolume, label: "MASTER", tint: .white, size: 48)
            HStack(spacing: 4) {
                MeterView {
                    link.masterMeters[0].level(at: link.now)
                }
                MeterView {
                    link.masterMeters[1].level(at: link.now)
                }
            }
            .frame(minHeight: 40, maxHeight: .infinity)
            Knob(id: .headphoneMix, label: "CUE / MST", tint: Theme.warning, size: 40)
            MonitorButton()
        }
    }
}

/// Turns the iPad headphone feed on and off, and says why when it can't.
struct MonitorButton: View {
    @EnvironmentObject private var link: LinkController

    private var isPlaying: Bool {
        return link.cueMonitor == .playing
    }

    private var isUnavailable: Bool {
        if case .unavailable = link.cueMonitor {
            return true
        }
        return false
    }

    private var caption: String {
        switch link.cueMonitor {
        case .off: return "iPad phones"
        case .requesting: return "Starting…"
        case .playing:
            if link.cueStalled {
                return "No audio"
            }
            return link.hasHeadphones ? "On" : "Plug in phones"
        case .unavailable: return "Failed · retry"
        }
    }

    var body: some View {
        VStack(spacing: 2) {
            PressPad(name: "Headphone monitoring on iPad", onPress: press) { pressed in
                PadFace(
                    text: "", symbol: "ipad.badge.play", tint: Theme.warning, isOn: isPlaying,
                    isPressed: pressed)
            }
            .frame(height: 34)
            .opacity(isUnavailable ? 0.6 : 1)
            Text(caption)
                .font(.system(size: 9, weight: .semibold))
                .foregroundStyle(Theme.dimText)
                .lineLimit(1)
                .minimumScaleFactor(0.7)
        }
    }

    /// From "unavailable" this tries again; a new failure shows its reason as a toast.
    private func press() {
        link.toggleCueMonitor()
    }
}
