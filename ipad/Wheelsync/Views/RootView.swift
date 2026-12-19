import SwiftUI

struct RootView: View {
    @EnvironmentObject private var link: LinkController

    private var needsPin: Bool {
        switch link.phase {
        case .awaitingPin, .verifyingPin:
            return true
        default:
            return false
        }
    }

    var body: some View {
        ZStack {
            Theme.background
                .ignoresSafeArea()
            if link.showsSurface {
                SurfaceView()
            } else {
                ConnectView()
            }
            if needsPin {
                Color.black.opacity(0.6)
                    .ignoresSafeArea()
                PinView()
            }
            ToastStack()
        }
        .foregroundStyle(Color.white)
    }
}

/// The DJ layout: waveforms on top, decks either side of the mixer (landscape) or above it
/// (portrait).
struct SurfaceView: View {
    @EnvironmentObject private var link: LinkController
    @State private var showsLibrary = false
    @AppStorage("zoomSeconds") private var zoomSeconds = 8.0

    var body: some View {
        GeometryReader { geometry in
            content(geometry.size)
        }
        // The keyboard only belongs to the library panel's search field at the top of the panel.
        .ignoresSafeArea(.keyboard)
    }

    private func content(_ size: CGSize) -> some View {
        let isLandscape = size.width > size.height
        return VStack(spacing: 6) {
            TopBar(showsLibrary: $showsLibrary, zoomSeconds: $zoomSeconds)
                .frame(height: 38)
            if !link.isLive {
                ReconnectBanner()
            }
            waveforms
                .frame(height: min(max(size.height * 0.16, 100), 190))
            ZStack {
                controls(isLandscape: isLandscape)
                    .disabled(!link.isLive)
                    .opacity(link.isLive ? 1 : 0.45)
                if showsLibrary {
                    LibraryPanel {
                        showsLibrary = false
                    }
                }
            }
        }
        .padding(6)
    }

    private var waveforms: some View {
        return VStack(spacing: 2) {
            ForEach(DeckID.allCases, id: \.self) { deck in
                WaveformView(
                    link: link, deck: deck, style: .zoomed(visibleSeconds: zoomSeconds)
                )
                .background(Theme.track)
                .overlay(alignment: .leading) {
                    Rectangle()
                        .fill(Theme.accent(deck))
                        .frame(width: 3)
                }
                .accessibilityLabel("Deck \(deck.label) waveform")
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 6))
    }

    @ViewBuilder
    private func controls(isLandscape: Bool) -> some View {
        if isLandscape {
            HStack(spacing: 6) {
                DeckPanel(deck: .a)
                MixerPanel(isWide: false)
                    .frame(width: 270)
                DeckPanel(deck: .b)
            }
        } else {
            VStack(spacing: 6) {
                HStack(spacing: 6) {
                    DeckPanel(deck: .a)
                    DeckPanel(deck: .b)
                }
                MixerPanel(isWide: true)
                    .frame(height: 290)
            }
        }
    }
}

struct TopBar: View {
    @Binding var showsLibrary: Bool
    @Binding var zoomSeconds: Double

    @EnvironmentObject private var link: LinkController

    private var latencyText: String {
        guard let milliseconds = link.roundTripMs else {
            return ""
        }
        return "\(milliseconds) ms"
    }

    var body: some View {
        HStack(spacing: 12) {
            Menu {
                Button("Disconnect", role: .destructive) {
                    link.disconnect()
                }
            } label: {
                HStack(spacing: 6) {
                    Circle()
                        .fill(link.isLive ? Theme.play : Theme.warning)
                        .frame(width: 9, height: 9)
                    Text(link.serverName ?? "Desktop")
                        .font(.system(size: 14, weight: .semibold))
                        .lineLimit(1)
                    Text(latencyText)
                        .font(.system(size: 12).monospacedDigit())
                        .foregroundStyle(Theme.dimText)
                }
                .frame(minHeight: 36)
            }
            .accessibilityLabel(link.isLive ? "Connected" : "Not connected")
            Spacer()
            zoomButton("minus.magnifyingglass", name: "Zoom out", seconds: zoomSeconds * 2)
            zoomButton("plus.magnifyingglass", name: "Zoom in", seconds: zoomSeconds / 2)
            Button {
                showsLibrary.toggle()
            } label: {
                Label("Library", systemImage: "music.note.list")
                    .font(.system(size: 14, weight: .semibold))
                    .padding(.horizontal, 12)
                    .frame(height: 34)
                    .background(showsLibrary ? Theme.accent(.a) : Theme.control)
                    .foregroundStyle(showsLibrary ? Color.black : Color.white)
                    .clipShape(RoundedRectangle(cornerRadius: 7))
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 6)
    }

    private func zoomButton(_ symbol: String, name: String, seconds: Double) -> some View {
        return Button {
            zoomSeconds = min(max(seconds, 2), 32)
        } label: {
            Image(systemName: symbol)
                .frame(width: 38, height: 34)
        }
        .accessibilityLabel(name)
    }
}

struct ReconnectBanner: View {
    @EnvironmentObject private var link: LinkController

    var body: some View {
        TimelineView(.periodic(from: .now, by: 0.5)) { _ in
            HStack(spacing: 12) {
                ProgressView()
                Text(text)
                    .font(.system(size: 14, weight: .semibold))
                Spacer()
                Button("Retry now") {
                    link.retryNow()
                }
                Button("Disconnect") {
                    link.disconnect()
                }
            }
        }
        .foregroundStyle(Color.black)
        .tint(Color.black)
        .padding(.horizontal, 14)
        .frame(height: 40)
        .background(Theme.warning)
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private var text: String {
        if case .waitingToReconnect(_, let until) = link.phase {
            let seconds = Int(max(0, until - link.now).rounded(.up))
            return "Connection lost. The desktop keeps playing. Reconnecting in \(seconds) s."
        }
        return "Reconnecting. The desktop keeps playing."
    }
}

struct ToastStack: View {
    @EnvironmentObject private var link: LinkController

    var body: some View {
        VStack(spacing: 6) {
            Spacer()
            ForEach(link.toasts) { toast in
                Text(toast.text)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(toast.isWarning ? Theme.warning : Color.white)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 10)
                    .background(Color(white: 0.14))
                    .clipShape(Capsule())
            }
        }
        .padding(.bottom, 20)
        .allowsHitTesting(false)
    }
}
