import SwiftUI

private enum LibrarySource: String, CaseIterable, Identifiable {
    case library = "Library"
    case youTube = "YouTube"

    var id: String {
        return rawValue
    }
}

/// Remote library browser and YouTube import: a sheet that covers the waveforms. Drag its grab handle
/// down, or tap it, to put it away.
struct LibraryPanel: View {
    let height: CGFloat
    let onClose: @MainActor () -> Void

    @State private var source = LibrarySource.library
    /// How far the handle is pulled down. Springs back by itself, even if the system takes the touch.
    @GestureState(resetTransaction: Transaction(animation: .easeOut(duration: 0.2)))
    private var pull: CGFloat = 0

    var body: some View {
        VStack(spacing: 6) {
            handle
            switch source {
            case .library:
                LibraryList(source: $source)
            case .youTube:
                YouTubeList(source: $source)
            }
        }
        .padding(.horizontal, 10)
        .padding(.bottom, 6)
        .frame(height: height, alignment: .top)
        .background(Theme.panel)
        .clipShape(RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12).strokeBorder(Color(white: 0.25), lineWidth: 1)
        )
        .offset(y: pull)
    }

    private var handle: some View {
        return Capsule()
            .fill(Theme.dimText)
            .frame(width: 48, height: 5)
            .frame(maxWidth: .infinity, minHeight: 28)
            .contentShape(Rectangle())
            .onTapGesture {
                onClose()
            }
            .gesture(dismissDrag)
            .accessibilityElement()
            .accessibilityLabel("Close library")
            .accessibilityAddTraits(.isButton)
            .accessibilityAction {
                onClose()
            }
    }

    private var dismissDrag: some Gesture {
        // Global coordinates: the handle itself moves with the finger.
        return DragGesture(minimumDistance: 5, coordinateSpace: .global)
            .updating($pull) { gesture, state, _ in
                state = max(0, gesture.translation.height)
            }
            .onEnded { gesture in
                if SurfaceLayout.shouldDismiss(
                    dragged: gesture.translation.height,
                    predicted: gesture.predictedEndTranslation.height, sheetHeight: height)
                {
                    onClose()
                }
            }
    }
}

/// Shares a row with the search field, to leave the height to the list.
private struct SourcePicker: View {
    @Binding var source: LibrarySource

    var body: some View {
        Picker("Source", selection: $source) {
            ForEach(LibrarySource.allCases) { item in
                Text(item.rawValue).tag(item)
            }
        }
        .pickerStyle(.segmented)
        .frame(width: 180)
    }
}

private struct SearchField: View {
    let prompt: String
    @Binding var text: String
    var onSubmit: @MainActor () -> Void = {}

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .foregroundStyle(Theme.dimText)
            TextField(prompt, text: $text)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .submitLabel(.search)
                .onSubmit {
                    onSubmit()
                }
            if !text.isEmpty {
                Button {
                    text = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(Theme.dimText)
                }
                .accessibilityLabel("Clear search")
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 38)
        .background(Theme.track)
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }
}

private struct LibraryList: View {
    @Binding var source: LibrarySource

    @EnvironmentObject private var link: LinkController
    @State private var query = ""

    var body: some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                SourcePicker(source: $source)
                SearchField(prompt: "Search title or artist", text: $query)
                playlistMenu
            }
            status
            trackList
        }
        .onAppear {
            query = link.library.query
            link.requestPlaylists()
            link.setLibraryVisible(true)
        }
        .onDisappear {
            link.setLibraryVisible(false)
        }
        .task(id: query) {
            await searchAfterPause()
        }
    }

    private func searchAfterPause() async {
        guard query != link.library.query else {
            return
        }
        do {
            try await Task.sleep(nanoseconds: 200_000_000)
        } catch {
            // Cancelled: another keystroke arrived.
            return
        }
        link.searchLibrary(query)
    }

    private var playlistMenu: some View {
        return Menu {
            Button("All tracks") {
                query = ""
                link.openPlaylist(nil)
            }
            ForEach(link.library.playlists) { playlist in
                Button("\(playlist.name) (\(playlist.trackCount))") {
                    query = ""
                    link.openPlaylist(playlist)
                }
            }
        } label: {
            Label(link.library.playlist?.name ?? "All tracks", systemImage: "music.note.list")
                .lineLimit(1)
                .frame(height: 38)
                .padding(.horizontal, 10)
                .background(Theme.control)
                .clipShape(RoundedRectangle(cornerRadius: 8))
        }
    }

    @ViewBuilder
    private var status: some View {
        if let error = link.library.error {
            HStack {
                Text(error)
                    .foregroundStyle(Theme.warning)
                Button("Try again") {
                    link.refreshLibrary()
                }
            }
            .font(.footnote)
        } else if link.library.tracks.isEmpty && !link.library.isLoading {
            Text(emptyText)
                .font(.footnote)
                .foregroundStyle(Theme.dimText)
        }
    }

    private var emptyText: String {
        if link.library.query.isEmpty {
            return "Nothing here yet. Add tracks from the YouTube tab."
        }
        return "No tracks match."
    }

    private var trackList: some View {
        return ScrollView {
            LazyVStack(spacing: 0) {
                // Playlists may repeat a track, so rows are identified by position.
                ForEach(Array(link.library.tracks.enumerated()), id: \.offset) { index, track in
                    TrackRow(track: track)
                        .onAppear {
                            if index == link.library.tracks.count - 1 {
                                link.loadMoreLibrary()
                            }
                        }
                    Divider()
                }
                if link.library.isLoading {
                    ProgressView()
                        .padding()
                }
            }
        }
        .scrollDismissesKeyboard(.immediately)
    }
}

private struct TrackRow: View {
    let track: TrackSummary

    var body: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(track.title)
                    .font(.system(size: 15, weight: .medium))
                    .lineLimit(1)
                Text(track.artist)
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.dimText)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            Text(Format.bpm(track.bpm))
                .frame(width: 52, alignment: .trailing)
            Text(track.key?.camelot ?? "")
                .frame(width: 34, alignment: .trailing)
            Text(Format.duration(seconds: Int(track.durationMs / 1000)))
                .frame(width: 52, alignment: .trailing)
            LoadButtons(track: track)
        }
        .font(.system(size: 13).monospacedDigit())
        .frame(minHeight: 48)
    }
}

/// Loads on deck A or B. A playing deck first asks "Replace playing deck?"; tapping again does it.
private struct LoadButtons: View {
    let track: TrackSummary

    @EnvironmentObject private var link: LinkController

    var body: some View {
        HStack(spacing: 6) {
            if isConfirming(.a) || isConfirming(.b) {
                Text("Replace playing deck?")
                    .font(.system(size: 13, weight: .bold))
                    .foregroundStyle(Theme.warning)
                    .fixedSize()
            }
            button(.a)
            button(.b)
        }
    }

    private func isConfirming(_ deck: DeckID) -> Bool {
        return link.isConfirmingReplace(track, on: deck)
    }

    private func button(_ deck: DeckID) -> some View {
        let confirming = isConfirming(deck)
        return Button {
            link.load(track, on: deck)
        } label: {
            Text(deck.label)
                .font(.system(size: 15, weight: .black))
                .foregroundStyle(Color.black)
                .frame(width: 44, height: 36)
                .background(confirming ? Theme.warning : Theme.accent(deck))
                .clipShape(RoundedRectangle(cornerRadius: 6))
        }
        .buttonStyle(.plain)
        .disabled(!link.canControl)
        .opacity(link.canLoad(deck) || confirming ? 1 : 0.35)
        .accessibilityLabel(
            confirming
                ? "Replace playing deck \(deck.label)? Tap again to confirm"
                : "Load on deck \(deck.label)")
    }
}

private struct YouTubeList: View {
    @Binding var source: LibrarySource

    @EnvironmentObject private var link: LinkController
    @State private var query = ""

    var body: some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                SourcePicker(source: $source)
                SearchField(prompt: "Search YouTube", text: $query, onSubmit: search)
                Button("Search", action: search)
                    .buttonStyle(.borderedProminent)
                    .disabled(query.isEmpty || link.youTube.isSearching)
            }
            if let error = link.youTube.error {
                Text(error)
                    .font(.footnote)
                    .foregroundStyle(Theme.warning)
            }
            ScrollView {
                LazyVStack(spacing: 0) {
                    if link.youTube.isSearching {
                        ProgressView()
                            .padding()
                    }
                    ForEach(link.youTube.results, id: \.url) { result in
                        YouTubeRow(result: result)
                        Divider()
                    }
                    otherDownloads
                }
            }
            .scrollDismissesKeyboard(.immediately)
        }
        .onAppear {
            query = link.youTube.query
        }
    }

    private func search() {
        link.searchYouTube(query)
    }

    /// Downloads started from earlier searches keep their progress visible.
    @ViewBuilder
    private var otherDownloads: some View {
        let shown = Set(link.youTube.results.map { $0.url })
        let others = link.downloads.filter { !shown.contains($0.url) }
        if !others.isEmpty {
            Text("Downloads")
                .font(.system(size: 12, weight: .bold))
                .foregroundStyle(Theme.dimText)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, 12)
            ForEach(others.reversed()) { item in
                HStack(spacing: 10) {
                    Text(item.title)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    DownloadStatus(item: item)
                }
                .frame(minHeight: 44)
                Divider()
            }
        }
    }
}

private struct YouTubeRow: View {
    let result: YouTubeResult

    @EnvironmentObject private var link: LinkController

    var body: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(result.title)
                    .font(.system(size: 15, weight: .medium))
                    .lineLimit(1)
                Text(result.uploader)
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.dimText)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            Text(Format.duration(seconds: Int(result.durationS)))
                .font(.system(size: 13).monospacedDigit())
            action
        }
        .frame(minHeight: 48)
    }

    @ViewBuilder
    private var action: some View {
        if let item = link.downloadItem(forURL: result.url) {
            DownloadStatus(item: item)
        } else {
            Button {
                link.download(result)
            } label: {
                Image(systemName: "arrow.down.circle")
                    .font(.system(size: 22))
                    .frame(width: 50, height: 40)
            }
            .disabled(!link.canControl)
            .accessibilityLabel("Download")
        }
    }
}

private struct DownloadStatus: View {
    let item: DownloadItem

    @EnvironmentObject private var link: LinkController

    private var canRetry: Bool {
        return item.isInterrupted || item.stage == .failed
    }

    /// The library entry once it is listed; otherwise enough to load it by id.
    private var finishedTrack: TrackSummary? {
        guard item.stage == .done, let id = item.trackID else {
            return nil
        }
        if let listed = link.library.tracks.first(where: { $0.id == id }) {
            return listed
        }
        return TrackSummary(
            id: id, title: item.title, artist: "", durationMs: 0, bpm: nil, key: nil,
            source: .youTube)
    }

    var body: some View {
        HStack(spacing: 8) {
            if let track = finishedTrack {
                LoadButtons(track: track)
            } else {
                VStack(alignment: .trailing, spacing: 3) {
                    Text(item.statusText)
                        .font(.system(size: 12).monospacedDigit())
                        .foregroundStyle(canRetry ? Theme.warning : Theme.dimText)
                        .lineLimit(2)
                    if item.isActive {
                        ProgressView(value: min(max(item.percent, 0), 100), total: 100)
                            .frame(width: 120)
                    }
                }
                .frame(maxWidth: 220, alignment: .trailing)
                if canRetry {
                    Button("Retry") {
                        link.retryDownload(item)
                    }
                    .disabled(!link.canControl)
                }
            }
        }
    }
}
