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
/// (portrait). The library slides up over the waveforms and never covers the decks or the mixer.
struct SurfaceView: View {
    @EnvironmentObject private var link: LinkController
    @State private var showsLibrary = false
    @AppStorage("zoomSeconds") private var zoomSeconds = 8.0

    var body: some View {
        GeometryReader { geometry in
            content(geometry.size)
        }
        // The keyboard only belongs to the library's search field, which sits above it.
        .ignoresSafeArea(.keyboard)
    }

    private func content(_ size: CGSize) -> some View {
        let layout = SurfaceLayout(
            size: size, isBrowsing: showsLibrary, showsBanner: !link.canControl)
        return VStack(spacing: SurfaceLayout.spacing) {
            TopBar(showsLibrary: $showsLibrary, zoomSeconds: $zoomSeconds)
                .frame(height: SurfaceLayout.topBarHeight)
            if !link.isLive {
                ReconnectBanner()
            } else if link.isViewer {
                ViewerBanner()
            }
            browser(layout)
            SurfaceControls(
                isLandscape: size.width > size.height, isCompact: layout.isCompact
            )
            .frame(maxHeight: .infinity)
            .disabled(!link.canControl)
            .opacity(controlsOpacity)
        }
        .padding(SurfaceLayout.padding)
        .animation(.easeOut(duration: 0.25), value: showsLibrary)
    }

    /// A viewer's decks are dimmed less than stale ones: they are live and worth watching.
    private var controlsOpacity: Double {
        if link.canControl {
            return 1
        }
        return link.isLive ? 0.7 : 0.45
    }

    /// The waveforms, and the library sheet that slides up over them.
    private func browser(_ layout: SurfaceLayout) -> some View {
        return ZStack(alignment: .top) {
            waveforms
                .frame(height: layout.waveformHeight)
                .accessibilityHidden(showsLibrary)
            if showsLibrary {
                LibraryPanel(height: layout.topHeight) {
                    showsLibrary = false
                }
                .transition(.move(edge: .bottom))
            }
        }
        .frame(height: layout.topHeight, alignment: .top)
        .clipped()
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
}

/// Both decks and the mixer.
struct SurfaceControls: View {
    let isLandscape: Bool
    let isCompact: Bool

    var body: some View {
        if isLandscape {
            HStack(spacing: SurfaceLayout.spacing) {
                DeckPanel(deck: .a, isCompact: isCompact)
                MixerPanel(isWide: false, isCompact: isCompact)
                    // The compact mixer needs the extra width for its side-by-side strips.
                    .frame(width: isCompact ? 300 : 270)
                DeckPanel(deck: .b, isCompact: isCompact)
            }
        } else {
            VStack(spacing: SurfaceLayout.spacing) {
                HStack(spacing: SurfaceLayout.spacing) {
                    DeckPanel(deck: .a, isCompact: isCompact)
                    DeckPanel(deck: .b, isCompact: isCompact)
                }
                MixerPanel(isWide: true)
                    .frame(height: SurfaceLayout.portraitMixerHeight)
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
        .frame(height: SurfaceLayout.bannerHeight)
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

/// Says that this iPad only watches, and offers to change that.
struct ViewerBanner: View {
    @EnvironmentObject private var link: LinkController

    private var text: String {
        if case .viewer(let controller) = link.controlRole, let name = controller {
            return "Viewing only. \(name) is in control."
        }
        return "Viewing only. No iPad is in control."
    }

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: "eye.fill")
                .accessibilityHidden(true)
            Text(text)
                .font(.system(size: 14, weight: .semibold))
                .lineLimit(1)
            Spacer()
            Button("Take control") {
                link.takeControl()
            }
            .font(.system(size: 14, weight: .bold))
            .accessibilityHint("The other iPad becomes a viewer. The music keeps playing.")
        }
        .foregroundStyle(Color.black)
        .tint(Color.black)
        .padding(.horizontal, 14)
        .frame(height: SurfaceLayout.bannerHeight)
        .background(Theme.accent(.a))
        .clipShape(RoundedRectangle(cornerRadius: 8))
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
