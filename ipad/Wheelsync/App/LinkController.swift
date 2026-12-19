import Combine
import Foundation

/// Owns the link to the desktop: discovery, connection, pairing, the mirror of the server's state,
/// and local echo. Views observe this object and call its intent methods; they never see the wire.
///
/// Logic lives in the value types under `Link/`. This class performs their effects.
@MainActor
final class LinkController: ObservableObject {
    // MARK: Published state

    @Published private(set) var phase: LinkSession.Phase = .idle
    @Published private(set) var serverName: String?
    @Published private(set) var desktops: [DiscoveredDesktop] = []
    @Published private(set) var browserIssue: String?
    /// True once a session has been live: the decks stay on screen through reconnects.
    @Published private(set) var showsSurface = false
    @Published private(set) var roundTripMs: Int?
    /// Whether this iPad is in control or only watching.
    @Published private(set) var controlRole = ControlRoleState.unannounced

    @Published private(set) var decks: [DeckState] = DeckID.allCases.map { DeckState(deck: $0) }
    @Published private(set) var mixer = MixerState()
    @Published private(set) var tracks: [TrackSummary?] = [nil, nil]
    @Published private(set) var loading: [DeckID: TrackSummary] = [:]

    /// The open "Replace playing deck?" question, if any.
    @Published private(set) var replaceRequest: ReplaceRequest?

    @Published private(set) var library = LibraryState()
    @Published private(set) var youTube = YouTubeState()
    @Published private(set) var downloads: [DownloadItem] = []
    @Published private(set) var toasts: [Toast] = []
    @Published private(set) var cueMonitor: CueMonitorState = .off
    @Published private(set) var hasHeadphones = false
    /// The headphone stream was accepted, but no audio has arrived for `cueStallTimeout`.
    @Published private(set) var cueStalled = false
    @Published private var echo = ControlEcho()

    // MARK: High-rate state, polled by renderers instead of published

    private(set) var playheads: [PlayheadTracker] = [PlayheadTracker(), PlayheadTracker()]
    private(set) var platters: [PlatterAngle] = [PlatterAngle(), PlatterAngle()]
    private(set) var deckMeters: [MeterBallistics] = [MeterBallistics(), MeterBallistics()]
    private(set) var masterMeters: [MeterBallistics] = [MeterBallistics(), MeterBallistics()]
    private(set) var waveforms = WaveformStore()

    /// What the desktop shows for this iPad.
    @Published private(set) var deviceName: String
    /// The friendly name as typed by the user; empty if none is set.
    @Published private(set) var customDeviceName: String

    // MARK: Dependencies

    private let store: any PairingStore
    private let device: DeviceName.Device
    private let browser: any DesktopBrowsing
    private let cueOutput: any CueOutput
    private let makeTransport: (DesktopAddress) -> any LinkTransport
    private let clock: () -> Double

    // MARK: Connection internals

    private enum PendingRequest {
        case library(requestID: UInt32)
        case libraryPoll
        case playlists
        case youTubeSearch(requestID: UInt32)
        case download(requestID: UInt32)
        case load(DeckID)
        case waveform
        case cueStream(requestID: UInt32)
    }

    private static let libraryTimeout = 10.0
    /// Seconds between checks for new BPM and key values: the first wait, doubling up to the second
    /// while nothing changes (some tracks never get a BPM or key).
    private static let libraryPollDelays = (first: 2.0, longest: 10.0)
    private static let youTubeTimeout = 45.0
    private static let loadTimeout = 30.0
    /// A CueStreamRequest the desktop hasn't answered by then is reported, not waited on forever.
    private static let cueAnswerTimeout = 2.0
    /// Audio stops arriving this long: say so on the headphone buttons.
    private static let cueStallTimeout = 1.0

    private var session: LinkSession
    private var transport: (any LinkTransport)?
    private var sequencer = FrameSequencer()
    private var target: DesktopAddress?
    private var pending: [UInt32: PendingRequest] = [:]
    private var lastRequestID: UInt32 = 0
    private var libraryRequestedAt = 0.0
    private var isLibraryVisible = false
    private var libraryPollID: UInt32?
    private var libraryPollAt = 0.0
    private var libraryPollDelay = LinkController.libraryPollDelays.first
    /// Row to look from next, so a long list is checked page by page.
    private var libraryPollRow = 0
    private var youTubeRequestedAt = 0.0
    private var loadRequestedAt: [DeckID: Double] = [:]
    private var lastToastID = 0
    private var timer: Timer?
    private var isSuspended = false

    /// Fingers on platters / CUE buttons right now, and what the server last heard about them. They
    /// differ after a link drop, and the server must not be left holding a record.
    private var platterHeld: Set<DeckID> = []
    private var platterHeldOnServer: Set<DeckID> = []
    private var cueHeld: Set<DeckID> = []
    private var cueHeldOnServer: Set<DeckID> = []

    private var cueReceiver: CueStreamReceiver?
    /// What the running or requested headphone stream was asked for with.
    private var cueRequest = CueCodecTable.request
    private var cueAnswers = CueRequestTracker()
    private var cueRequestedAt = 0.0
    private var lastCueAudioAt = 0.0
    /// A channel's headphone button started the stream, so un-cueing the last channel stops it.
    private var cueStartedByDeck = false
    /// The stream was on when the link dropped; ask again once it is back.
    private var resumeCueMonitor = false

    init(
        store: any PairingStore,
        browser: any DesktopBrowsing,
        cueOutput: any CueOutput,
        device: DeviceName.Device,
        appVersion: String,
        clock: @escaping () -> Double = LinkController.monotonicSeconds,
        makeTransport: @escaping (DesktopAddress) -> any LinkTransport
    ) {
        self.store = store
        self.browser = browser
        self.cueOutput = cueOutput
        self.device = device
        self.clock = clock
        self.makeTransport = makeTransport
        let custom = store.customDeviceName
        let composedName = DeviceName.compose(
            custom: custom, device: device, clientID: store.clientID)
        customDeviceName = custom
        deviceName = composedName
        let identity = LinkSession.Identity(
            clientID: store.clientID, deviceName: composedName, appVersion: appVersion)
        session = LinkSession(identity: identity) { serverID in
            MainActor.assumeIsolated {
                store.token(forServer: serverID)
            }
        }
        browser.onChange = { [weak self] found in
            self?.desktopsChanged(found)
        }
        browser.onIssue = { [weak self] issue in
            self?.browserIssue = issue
        }
        cueOutput.onRouteChange = { [weak self] in
            self?.updateHeadphones()
        }
    }

    nonisolated static func monotonicSeconds() -> Double {
        return Double(DispatchTime.now().uptimeNanoseconds) / 1_000_000_000
    }

    var now: Double {
        return clock()
    }

    var isLive: Bool {
        return phase == .live
    }

    /// The decks, the mixer and loading work: we are connected and not just watching.
    var canControl: Bool {
        return isLive && controlRole.canControl
    }

    var isViewer: Bool {
        return isLive && !controlRole.canControl
    }

    // MARK: - Lifecycle

    /// Starts discovery and the 10 Hz housekeeping timer.
    func start() {
        browser.start()
        updateHeadphones()
        guard timer == nil else {
            return
        }
        let newTimer = Timer(timeInterval: 0.1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.tick()
            }
        }
        // `.common` keeps heartbeats going while the user scrolls the library.
        RunLoop.main.add(newTimer, forMode: .common)
        timer = newTimer
    }

    /// iOS is about to freeze the app: leave cleanly instead of timing out on the desktop.
    func suspend() {
        guard !isSuspended, target != nil else {
            return
        }
        switch phase {
        case .idle, .stopped:
            return
        default:
            isSuspended = true
            run(session.stop())
        }
    }

    func resume() {
        guard isSuspended else {
            return
        }
        isSuspended = false
        run(session.start(knownServerID: session.serverID, now: now))
    }

    // MARK: - Connecting

    func connect(to desktop: DiscoveredDesktop) {
        guard desktop.isCompatible else {
            showToast("Update required: this desktop speaks a different protocol version.", true)
            return
        }
        connect(address: desktop.address, serverID: desktop.serverID)
    }

    /// Returns false when the text isn't a usable `host:port`.
    func connect(typed text: String) -> Bool {
        guard let address = DesktopAddress.parse(text) else {
            return false
        }
        let label = address.display
        store.typedAddresses = Array(
            ([label] + store.typedAddresses.filter { $0 != label }).prefix(5))
        connect(address: address, serverID: store.serverID(forAddress: label))
        return true
    }

    var typedAddresses: [String] {
        return store.typedAddresses
    }

    /// Stores the friendly name. The desktop hears about it at the next connection.
    func setCustomDeviceName(_ name: String) {
        guard name != customDeviceName else {
            return
        }
        customDeviceName = name
        store.customDeviceName = name
        deviceName = DeviceName.compose(custom: name, device: device, clientID: store.clientID)
        session.rename(to: deviceName)
    }

    func disconnect() {
        isSuspended = false
        // Don't jump straight back in at the next launch.
        store.lastServerID = nil
        run(session.stop())
        target = nil
        resumeCueMonitor = false
    }

    func retryNow() {
        run(session.retryNow(now: now))
    }

    func submitPin(_ pin: String) {
        run(session.submitPin(pin, now: now))
    }

    private func connect(address: DesktopAddress, serverID: String?) {
        // Leave the old desktop first, so its Goodbye and cleanup don't hit the new session.
        run(session.stop())
        isSuspended = false
        target = address
        resetMirror()
        run(session.start(knownServerID: serverID, now: now))
    }

    private func desktopsChanged(_ found: [DiscoveredDesktop]) {
        desktops = found
        guard phase == .idle, let last = store.lastServerID, store.token(forServer: last) != nil,
            let match = found.first(where: { $0.serverID == last && $0.isCompatible })
        else {
            return
        }
        connect(to: match)
    }

    /// The first attempt uses what the user picked. Retries alternate with whatever mDNS currently
    /// advertises for the same desktop, in case its address changed.
    private func currentAddress() -> DesktopAddress? {
        if session.backoff.attempt % 2 == 1, let id = session.serverID,
            let match = desktops.first(where: { $0.serverID == id })
        {
            return match.address
        }
        return target
    }

    private func resetMirror() {
        showsSurface = false
        roundTripMs = nil
        decks = DeckID.allCases.map { DeckState(deck: $0) }
        mixer = MixerState()
        tracks = [nil, nil]
        loading = [:]
        replaceRequest = nil
        library = LibraryState()
        youTube = YouTubeState()
        downloads = []
        playheads = [PlayheadTracker(), PlayheadTracker()]
        platters = [PlatterAngle(), PlatterAngle()]
        platterHeldOnServer = []
        cueHeldOnServer = []
        waveforms.removeAll()
        echo.reset()
    }

    // MARK: - Session effects

    private func run(_ effects: [LinkSession.Effect]) {
        for effect in effects {
            switch effect {
            case .openTransport:
                openTransport()
            case .closeTransport:
                transport?.close()
                transport = nil
            case .send(let message):
                transmit(message)
            case .sendAndClose(let message):
                if let data = try? FrameCodec.encode(message, seq: sequencer.next()) {
                    transport?.sendAndClose(data)
                } else {
                    transport?.close()
                }
                transport = nil
            case .saveToken(let serverID, let token):
                store.setToken(token, forServer: serverID)
            case .forgetToken(let serverID):
                store.setToken(nil, forServer: serverID)
            case .becameLive:
                becameLive()
            case .lostLive:
                lostLive()
            }
        }
        publishSession()
    }

    private func publishSession() {
        if phase != session.phase {
            phase = session.phase
        }
        if serverName != session.serverName && session.serverName != nil {
            serverName = session.serverName
        }
        if case .stopped = session.phase, !isSuspended, showsSurface {
            showsSurface = false
        }
    }

    private func openTransport() {
        transport?.close()
        transport = nil
        guard let address = currentAddress() else {
            return
        }
        sequencer = FrameSequencer()
        pending.removeAll()
        let newTransport = makeTransport(address)
        newTransport.onEvent = { [weak self, weak newTransport] event in
            guard let self = self, let source = newTransport, self.transport === source else {
                return
            }
            self.handle(event)
        }
        transport = newTransport
        newTransport.open()
    }

    private func handle(_ event: TransportEvent) {
        switch event {
        case .opened:
            run(session.transportOpened(now: now))
        case .message(let data):
            // Unknown types and malformed frames are dropped, never fatal (§3.3).
            guard let frame = try? FrameCodec.decode(data) else {
                return
            }
            run(session.received(frame.message, now: now))
            apply(frame.message)
        case .closed:
            transport = nil
            run(session.transportClosed(now: now))
        }
    }

    @discardableResult
    private func transmit(_ message: LinkMessage) -> UInt32? {
        guard let transport = transport else {
            return nil
        }
        let seq = sequencer.next()
        guard let data = try? FrameCodec.encode(message, seq: seq) else {
            return nil
        }
        transport.send(data)
        return seq
    }

    /// Sends a command if the session is live and our role allows it. Nothing is queued while
    /// disconnected: replaying old gestures after a reconnect would be worse than losing them.
    @discardableResult
    private func send(_ message: LinkMessage) -> UInt32? {
        guard session.phase == .live, controlRole.canControl || !message.needsControl else {
            return nil
        }
        return transmit(message)
    }

    private func send(_ message: LinkMessage, expecting request: PendingRequest) -> Bool {
        guard let seq = send(message) else {
            return false
        }
        pending[seq] = request
        if pending.count > 256 {
            // Successful replies don't quote a seq, so old entries are simply aged out.
            pending = pending.filter { seq &- $0.key < 128 }
        }
        return true
    }

    private func nextRequestID() -> UInt32 {
        lastRequestID = lastRequestID &+ 1
        return lastRequestID
    }

    private func becameLive() {
        showsSurface = true
        if let id = session.serverID {
            store.lastServerID = id
            if case .hostPort = target, let label = target?.display {
                store.setServerID(id, forAddress: label)
            }
        }
        echo.reset()
        waveforms.dropPending()
        reconcileHeldButtons()
        refreshLibrary()
        requestPlaylists()
        if resumeCueMonitor {
            resumeCueMonitor = false
            let byDeck = cueStartedByDeck
            if startCueMonitor() {
                cueStartedByDeck = byDeck
            }
        }
    }

    private func lostLive() {
        echo.reset()
        pending.removeAll()
        cueAnswers.reset()
        // Until the desktop says otherwise after the reconnect.
        controlRole = .unannounced
        loading = [:]
        replaceRequest = nil
        roundTripMs = nil
        library.requestID = nil
        libraryPollID = nil
        youTube.requestID = nil
        deckMeters = [MeterBallistics(), MeterBallistics()]
        masterMeters = [MeterBallistics(), MeterBallistics()]
        for index in downloads.indices where downloads[index].isActive {
            downloads[index].isInterrupted = true
        }
        // The desktop drops the stream with the connection. Ask for it again after the reconnect
        // instead of leaving the headphone buttons lit over silence.
        resumeCueMonitor = cueMonitor == .requesting || cueMonitor == .playing
        stopCueOutput()
        cueMonitor = .off
        cueStalled = false
    }

    /// After a reconnect, tell the server about touches that started or ended while we were away.
    private func reconcileHeldButtons() {
        for deck in DeckID.allCases {
            if platterHeldOnServer.contains(deck) != platterHeld.contains(deck) {
                sendPlatter(deck, touched: platterHeld.contains(deck))
            }
            // A CUE press isn't replayed (it would jump the deck); only a missed release is.
            if cueHeldOnServer.contains(deck) && !cueHeld.contains(deck) {
                sendCue(deck, down: false)
            }
        }
    }

    // MARK: - Housekeeping

    func tick() {
        let time = now
        run(session.tick(now: time))
        if echo.hasExpired(now: time) {
            echo.expire(now: time)
        }
        if toasts.contains(where: { $0.expires <= time }) {
            toasts.removeAll { $0.expires <= time }
        }
        if let request = replaceRequest, request.expires <= time {
            replaceRequest = nil
        }
        guard isLive else {
            return
        }
        checkCueStream(time)
        planWaveforms(time)
        if library.isLoading && time - libraryRequestedAt > LinkController.libraryTimeout {
            library.requestID = nil
            library.error = "The desktop didn't answer."
        }
        pollLibrary(time)
        if youTube.isSearching && time - youTubeRequestedAt > LinkController.youTubeTimeout {
            youTube.requestID = nil
            youTube.error = "The search took too long."
        }
        for (deck, started) in loadRequestedAt
        where loading[deck] != nil && time - started > LinkController.loadTimeout {
            loading[deck] = nil
        }
    }

    private func planWaveforms(_ time: Double) {
        for deck in DeckID.allCases {
            guard let track = tracks[deck.index] else {
                continue
            }
            let requests = waveforms.plan(
                trackID: track.id, positionS: playheads[deck.index].position(at: time),
                lookaheadS: 20, now: time, nextRequestID: { self.nextRequestID() })
            for request in requests {
                _ = send(.waveformRequest(request), expecting: .waveform)
            }
        }
    }

    func showToast(_ text: String, _ isWarning: Bool) {
        guard toasts.last?.text != text else {
            return
        }
        lastToastID += 1
        toasts.append(
            Toast(id: lastToastID, text: text, isWarning: isWarning, expires: now + 4))
        if toasts.count > 3 {
            toasts.removeFirst()
        }
    }

    // MARK: - Incoming state

    private func apply(_ message: LinkMessage) {
        guard session.phase == .live else {
            return
        }
        switch message {
        case .deckState(let state):
            applyDeckState(state)
        case .deckPosition(let position):
            applyPosition(position)
        case .mixerState(let state):
            if mixer != state {
                mixer = state
            }
        case .trackInfo(let deck, let track, _):
            applyTrackInfo(deck, track)
        case .controlRole(let role, let controller):
            applyRole(ControlRoleState(role: role, controller: controller))
        case .meters(let meters):
            let time = now
            deckMeters[0].update(meters.deckA, now: time)
            deckMeters[1].update(meters.deckB, now: time)
            masterMeters[0].update(meters.masterL, now: time)
            masterMeters[1].update(meters.masterR, now: time)
        case .pong:
            updateRoundTrip()
        case .waveformData(let data):
            _ = waveforms.receive(data)
        case .libraryResults(let requestID, let total, let offset, let page):
            if requestID == libraryPollID {
                applyLibraryPoll(page)
            } else if library.receive(
                requestID: requestID, total: Int(total), offset: Int(offset), page: page)
            {
                expectLibraryChanges(from: Int(offset))
            }
        case .playlists(_, let playlists):
            library.playlists = playlists
        case .youTubeResults(let requestID, let results):
            if youTube.requestID == requestID {
                youTube.requestID = nil
                youTube.results = results
                youTube.error = results.isEmpty ? "No results." : nil
            }
        case .downloadProgress(let requestID, let stage, let percent, let trackID, let text):
            applyDownload(requestID, stage, percent, trackID, text)
        case .cueStreamConfig(let config):
            applyCueConfig(config)
        case .cueAudio(let packet):
            if packet.streamID == cueReceiver?.streamID {
                lastCueAudioAt = now
                if cueStalled {
                    cueStalled = false
                }
            }
            cueReceiver?.receive(packet)
            if cueReceiver?.isFailing == true {
                cuePlaybackFailed()
            }
        case .error(let code, let refSeq, let text):
            applyError(code: code, refSeq: refSeq, text: text)
        case .notice(let level, let text):
            showToast(text, level == .warning)
        default:
            break
        }
    }

    // MARK: - Who is in control

    /// Takes over from whichever iPad is in control. The desktop answers with our new role.
    func takeControl() {
        guard isViewer else {
            return
        }
        send(.takeControl)
    }

    private func applyRole(_ role: ControlRoleState) {
        let hadControl = controlRole.canControl
        if controlRole != role {
            controlRole = role
        }
        if hadControl && !role.canControl {
            lostControl()
        }
    }

    /// Another iPad took over, perhaps with our fingers still on the controls. The desktop has
    /// already let go of everything we held.
    private func lostControl() {
        echo.reset()
        replaceRequest = nil
        for deck in platterHeld {
            platterReleased(deck)
        }
        cueHeld = []
        platterHeldOnServer = []
        cueHeldOnServer = []
        if cueMonitor == .requesting || cueMonitor == .playing {
            // Its button is out of reach for a viewer.
            stopCueMonitor()
        }
    }

    private func updateRoundTrip() {
        guard let micros = session.clock.lastRoundTripUs else {
            return
        }
        let rounded = Int((Double(micros) / 1000).rounded())
        if roundTripMs != rounded {
            roundTripMs = rounded
        }
    }

    private func applyDeckState(_ state: DeckState) {
        let index = state.deck.index
        let previous = decks[index]
        if previous != state {
            decks[index] = state
        }
        if replaceRequest?.deck == state.deck,
            !state.playing || previous.trackID != state.trackID
        {
            // The question was about a deck that has since stopped or changed.
            replaceRequest = nil
        }
        playheads[index].durationS = state.durationS
        playheads[index].isHeld = state.jogTouched || platterHeld.contains(state.deck)
        if state.loopActive, let start = state.loopInS, let end = state.loopOutS, start < end {
            playheads[index].loop = start...end
        } else {
            playheads[index].loop = nil
        }
        if previous.trackID != state.trackID {
            let time = now
            playheads[index].update(
                positionS: state.positionS, playing: state.playing,
                tempo: Double(state.tempoRatio), sampledAt: time, now: time)
        }
    }

    private func applyPosition(_ position: DeckPosition) {
        let time = now
        let sampledAt = session.clock.clientSeconds(serverUs: position.serverTimeUs) ?? time
        playheads[position.deck.index].update(
            positionS: position.positionS, playing: position.playing,
            tempo: Double(position.effectiveTempo), sampledAt: sampledAt, now: time)
    }

    private func applyTrackInfo(_ deck: DeckID, _ track: TrackSummary?) {
        tracks[deck.index] = track
        loading[deck] = nil
        waveforms.retain(Set(tracks.compactMap { $0?.id }))
        planWaveforms(now)
    }

    private func applyDownload(
        _ requestID: UInt32, _ stage: DownloadStage, _ percent: Float, _ trackID: UInt64?,
        _ text: String
    ) {
        guard let index = downloads.firstIndex(where: { $0.id == requestID }) else {
            return
        }
        downloads[index].stage = stage
        downloads[index].percent = Double(percent)
        downloads[index].trackID = trackID
        downloads[index].message = text
        if stage == .done {
            if !text.isEmpty {
                downloads[index].title = text
            }
            refreshLibrary()
        }
    }

    private func applyError(code: UInt16, refSeq: UInt32, text: String) {
        let request = pending.removeValue(forKey: refSeq)
        switch request {
        case .none where code == LinkErrorCode.notActive.rawValue:
            // A control that crossed with a handover. The viewing banner explains it.
            break
        case .library(let requestID):
            if library.requestID == requestID {
                library.requestID = nil
                library.error = text
            }
        case .youTubeSearch(let requestID):
            if youTube.requestID == requestID {
                youTube.requestID = nil
                youTube.error = text
            }
        case .download(let requestID):
            applyDownload(requestID, .failed, 0, nil, text)
        case .load(let deck):
            loading[deck] = nil
            showToast("Deck \(deck.label): \(text)", true)
        case .waveform:
            // Usually "track no longer loaded". The planner asks again if it still matters.
            break
        case .cueStream(let requestID):
            guard cueAnswers.isCurrent(requestID) else {
                break
            }
            // Desktops from before Opus call the request malformed (§10.2).
            if cueMonitor == .requesting && !retryCueStreamAsPCM() {
                stopCueOutput()
                cueUnavailable(text.isEmpty ? "The desktop refused the request." : text)
            }
        case .libraryPoll:
            // Nobody asked for it; the next one may work.
            libraryPollID = nil
        case .playlists, .none:
            showToast(text, true)
        }
    }

    // MARK: - Controls with local echo

    func value(_ id: ControlID) -> Float {
        return echo.localValue(id, now: now) ?? id.value(mixer: mixer, decks: decks)
    }

    func beginEdit(_ id: ControlID) {
        guard canControl else {
            return
        }
        echo.begin(id, value: value(id))
    }

    func edit(_ id: ControlID, _ newValue: Float) {
        let clamped = id.clamp(newValue)
        guard canControl, clamped != value(id) else {
            return
        }
        echo.change(id, value: clamped, now: now)
        send(id.message(value: clamped, pitchRangePct: pitchRange(for: id)))
    }

    func endEdit(_ id: ControlID) {
        echo.end(id, now: now)
    }

    func resetControl(_ id: ControlID) {
        edit(id, id.defaultValue)
    }

    /// What the channel's headphone button should show.
    func cueStatus(_ deck: DeckID) -> CueToggleStatus {
        return CueToggleStatus(
            isCued: value(.headphoneCue(deck)) > 0.5, monitor: cueMonitor,
            hasHeadphones: hasHeadphones, isStalled: cueStalled)
    }

    /// Cues the channel on the desktop and makes sure the cue reaches this iPad: the first channel
    /// cued starts the headphone stream (or retries one that failed), and un-cueing the last one
    /// stops a stream started this way. Before bug session M this only routed the channel to the
    /// desktop's cue bus, which nothing was listening to unless "iPad phones" had been tapped too.
    func toggleHeadphoneCue(_ deck: DeckID) {
        guard isLive else {
            showToast("Headphone cue: not connected to the desktop.", true)
            return
        }
        guard canControl else {
            showToast("Viewing only: take control to cue a deck.", true)
            return
        }
        let id = ControlID.headphoneCue(deck)
        let cueing = value(id) <= 0.5
        edit(id, cueing ? 1 : 0)
        if cueing {
            switch cueMonitor {
            case .off, .unavailable:
                if startCueMonitor() {
                    cueStartedByDeck = true
                }
            case .requesting, .playing:
                break
            }
        } else if cueStartedByDeck,
            !DeckID.allCases.contains(where: { $0 != deck && value(.headphoneCue($0)) > 0.5 })
        {
            stopCueMonitor()
        }
    }

    /// Changes the fader range without changing the tempo (as far as the new range allows).
    func setPitchRange(_ deck: DeckID, _ rangePct: UInt8) {
        let state = decks[deck.index]
        let position = PitchMath.position(forRatio: state.tempoRatio, rangePct: rangePct)
        send(.pitch(deck, position: position, rangePct: rangePct))
    }

    func setCrossfaderCurve(_ curve: CrossfaderCurve) {
        send(.crossfaderCurve(curve))
    }

    private func pitchRange(for id: ControlID) -> UInt8 {
        if case .pitch(let deck) = id {
            return decks[deck.index].pitchRangePct
        }
        return 0
    }

    // MARK: - Deck controls

    func togglePlay(_ deck: DeckID) {
        send(.transport(deck, .togglePlay))
    }

    func cuePressed(_ deck: DeckID) {
        guard controlRole.canControl else {
            return
        }
        cueHeld.insert(deck)
        sendCue(deck, down: true)
    }

    func cueReleased(_ deck: DeckID) {
        cueHeld.remove(deck)
        sendCue(deck, down: false)
    }

    private func sendCue(_ deck: DeckID, down: Bool) {
        guard send(.transport(deck, down ? .cueDown : .cueUp)) != nil else {
            return
        }
        if down {
            cueHeldOnServer.insert(deck)
        } else {
            cueHeldOnServer.remove(deck)
        }
    }

    func jumpToStart(_ deck: DeckID) {
        send(.transport(deck, .jumpToStart))
    }

    func seek(_ deck: DeckID, to positionS: Double) {
        let duration = decks[deck.index].durationS
        guard decks[deck.index].trackID != nil, duration > 0 else {
            return
        }
        send(.seek(deck, positionS: min(max(0, positionS), duration)))
    }

    func hotCue(_ deck: DeckID, _ index: Int, _ action: HotCueAction) {
        guard (0..<LinkProtocol.hotCueCount).contains(index) else {
            return
        }
        send(.hotCue(deck, index: UInt8(index), action))
    }

    func loop(_ deck: DeckID, _ action: LoopAction, beats: Float = 0) {
        send(.loop(deck, action, beats: beats))
    }

    func toggleSync(_ deck: DeckID) {
        send(.sync(deck, decks[deck.index].syncEnabled ? .disable : .enable))
    }

    func toggleFX(_ deck: DeckID, _ kind: FXKind) {
        let slot = decks[deck.index].slot(kind)
        send(.fx(deck, kind, slot.enabled ? .off : .on, amount: slot.amount, beats: slot.beats))
    }

    func setFX(_ deck: DeckID, _ kind: FXKind, amount: Float? = nil, beats: Float? = nil) {
        let slot = decks[deck.index].slot(kind)
        send(
            .fx(
                deck, kind, .setParams, amount: amount ?? slot.amount, beats: beats ?? slot.beats))
    }

    // MARK: - Jog wheel

    func platterGrabbed(_ deck: DeckID) {
        guard controlRole.canControl else {
            return
        }
        let time = now
        let playhead = playheads[deck.index].position(at: time)
        platterHeld.insert(deck)
        playheads[deck.index].isHeld = true
        platters[deck.index].grab(playhead: playhead)
        sendPlatter(deck, touched: true)
    }

    func platterReleased(_ deck: DeckID) {
        guard platterHeld.remove(deck) != nil else {
            return
        }
        playheads[deck.index].isHeld = decks[deck.index].jogTouched
        platters[deck.index].release(playhead: playheads[deck.index].position(at: now))
        sendPlatter(deck, touched: false)
    }

    private func sendPlatter(_ deck: DeckID, touched: Bool) {
        guard send(.jogTouch(deck, touched: touched)) != nil else {
            return
        }
        if touched {
            platterHeldOnServer.insert(deck)
        } else {
            platterHeldOnServer.remove(deck)
        }
    }

    /// One display frame of accumulated jog movement.
    func jogMoved(_ deck: DeckID, _ delta: JogTracker.Delta) {
        guard controlRole.canControl else {
            return
        }
        let index = deck.index
        if delta.mode == .scratch {
            platters[index].rotate(byRevs: delta.revs)
        }
        guard send(.jog(deck, delta.mode, deltaRevs: Float(delta.revs))) != nil,
            decks[index].trackID != nil
        else {
            return
        }
        // Scratching moves the record; so does the ring while the deck is paused (search).
        if delta.mode == .scratch || !playheads[index].isPlaying {
            playheads[index].scrub(bySeconds: delta.revs * LinkProtocol.secondsPerRevolution)
        }
    }

    func playheadPosition(_ deck: DeckID) -> Double {
        return playheads[deck.index].position(at: now)
    }

    func platterRevolutions(_ deck: DeckID) -> Double {
        return platters[deck.index].revolutions(playhead: playheadPosition(deck))
    }

    // MARK: - Library

    func searchLibrary(_ query: String) {
        library.query = query
        library.playlist = nil
        requestLibraryPage(offset: 0)
    }

    func openPlaylist(_ playlist: PlaylistSummary?) {
        library.playlist = playlist
        library.query = ""
        requestLibraryPage(offset: 0)
    }

    func refreshLibrary() {
        requestLibraryPage(offset: 0)
    }

    func loadMoreLibrary() {
        if library.canLoadMore {
            requestLibraryPage(offset: library.tracks.count)
        }
    }

    private func requestLibraryPage(offset: Int) {
        let id = nextRequestID()
        if send(libraryPageMessage(id: id, offset: offset), expecting: .library(requestID: id)) {
            library.requestID = id
            library.error = nil
            libraryRequestedAt = now
        }
    }

    private func libraryPageMessage(id: UInt32, offset: Int) -> LinkMessage {
        let limit = LibraryState.pageSize
        if let playlist = library.playlist {
            return .playlistTracksRequest(
                requestID: id, playlistID: playlist.id, offset: UInt32(offset), limit: limit)
        }
        return .libraryQuery(
            requestID: id, query: library.query, offset: UInt32(offset), limit: limit)
    }

    // The protocol has no message for "a track was analysed", so while the list is on screen and
    // shows tracks without a BPM or key, the page they are on is fetched again in the background.

    func setLibraryVisible(_ visible: Bool) {
        isLibraryVisible = visible
        if visible {
            expectLibraryChanges(from: 0)
            libraryPollAt = now
        }
    }

    /// Check again soon, starting with the page at `row`.
    private func expectLibraryChanges(from row: Int) {
        libraryPollDelay = LinkController.libraryPollDelays.first
        libraryPollAt = now + libraryPollDelay
        libraryPollRow = row
    }

    private func pollLibrary(_ time: Double) {
        guard isLibraryVisible, !library.isLoading, time >= libraryPollAt,
            let row = library.unanalysedRow(from: libraryPollRow)
        else {
            return
        }
        let id = nextRequestID()
        if send(libraryPageMessage(id: id, offset: row), expecting: .libraryPoll) {
            libraryPollID = id
            libraryPollRow = row + Int(LibraryState.pageSize)
            libraryPollAt = time + libraryPollDelay
            libraryPollDelay = min(
                libraryPollDelay * 2, LinkController.libraryPollDelays.longest)
        }
    }

    private func applyLibraryPoll(_ page: [TrackSummary]) {
        libraryPollID = nil
        var updated = library
        if updated.updateRows(from: page) {
            library = updated
            expectLibraryChanges(from: libraryPollRow)
        }
    }

    func requestPlaylists() {
        _ = send(.playlistsRequest(requestID: nextRequestID()), expecting: .playlists)
    }

    /// A playing deck is protected: loading would stop it dead. `load` asks for a second tap there.
    func canLoad(_ deck: DeckID) -> Bool {
        return canControl && !decks[deck.index].playing
    }

    func load(_ track: TrackSummary, on deck: DeckID) {
        guard canControl else {
            return
        }
        guard canLoad(deck) || isConfirmingReplace(track, on: deck) else {
            replaceRequest = ReplaceRequest(
                deck: deck, trackID: track.id, expires: now + ReplaceRequest.window)
            return
        }
        replaceRequest = nil
        let isReload = decks[deck.index].trackID == track.id
        if send(.loadTrack(deck, trackID: track.id), expecting: .load(deck)), !isReload {
            // Reloading the same track sends no new TrackInfo, so there is nothing to wait for.
            loading[deck] = track
            loadRequestedAt[deck] = now
        }
    }

    /// True while a tap would replace what `deck` is playing with `track`.
    func isConfirmingReplace(_ track: TrackSummary, on deck: DeckID) -> Bool {
        guard let request = replaceRequest else {
            return false
        }
        return request.deck == deck && request.trackID == track.id && request.expires > now
    }

    // MARK: - YouTube

    func searchYouTube(_ query: String) {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return
        }
        let id = nextRequestID()
        let message = LinkMessage.youTubeSearch(requestID: id, query: trimmed, limit: 20)
        if send(message, expecting: .youTubeSearch(requestID: id)) {
            youTube.query = trimmed
            youTube.requestID = id
            youTube.error = nil
            youTube.results = []
            youTubeRequestedAt = now
        }
    }

    func download(_ result: YouTubeResult) {
        download(url: result.url, title: result.title)
    }

    func retryDownload(_ item: DownloadItem) {
        guard canControl else {
            return
        }
        downloads.removeAll { $0.id == item.id }
        download(url: item.url, title: item.title)
    }

    func downloadItem(forURL url: String) -> DownloadItem? {
        return downloads.last { $0.url == url }
    }

    private func download(url: String, title: String) {
        if let existing = downloadItem(forURL: url), existing.isActive {
            return
        }
        let id = nextRequestID()
        let message = LinkMessage.youTubeDownload(requestID: id, url: url)
        if send(message, expecting: .download(requestID: id)) {
            downloads.append(DownloadItem(id: id, url: url, title: title))
        }
    }

    // MARK: - Headphone monitoring

    /// The "iPad phones" button. From "unavailable" it tries again: the cause (a busy engine, the
    /// desktop's sound card, a dropped link) is often gone by the next tap.
    func toggleCueMonitor() {
        switch cueMonitor {
        case .off, .unavailable:
            startCueMonitor()
        case .requesting, .playing:
            stopCueMonitor()
        }
        cueStartedByDeck = false
    }

    /// Asks for the stream, or says why it can't. False if nothing was sent.
    @discardableResult
    private func startCueMonitor() -> Bool {
        // Not `isLive`: that is published after the effects run, and this runs in `becameLive`.
        guard session.phase == .live else {
            showToast("Headphone cue: not connected to the desktop.", true)
            return false
        }
        guard requestCueStream(CueCodecTable.request) else {
            cueUnavailable("The request couldn't be sent to the desktop.")
            return false
        }
        updateHeadphones()
        if !hasHeadphones {
            showToast("Plug headphones into the iPad to hear the cue.", false)
        }
        return true
    }

    private func stopCueMonitor() {
        sendCueRequest(.stop)
        stopCueOutput()
        cueMonitor = .off
        cueStalled = false
        cueStartedByDeck = false
    }

    /// Every way the stream fails ends here, so none of them is silent.
    private func cueUnavailable(_ reason: String) {
        cueMonitor = .unavailable(reason)
        cueStalled = false
        showToast("Headphone cue: \(reason)", true)
    }

    /// Unanswered requests and streams that went quiet.
    private func checkCueStream(_ time: Double) {
        if cueMonitor == .requesting && time - cueRequestedAt > LinkController.cueAnswerTimeout {
            // A late answer is then for an overtaken request and ignored.
            sendCueRequest(.stop)
            stopCueOutput()
            cueUnavailable("The desktop didn't answer.")
        }
        let stalled =
            cueMonitor == .playing && time - lastCueAudioAt > LinkController.cueStallTimeout
        if cueStalled != stalled {
            cueStalled = stalled
        }
    }

    /// Numbers the request, so that its answer can be told from those to earlier ones.
    @discardableResult
    private func sendCueRequest(_ request: CueStreamRequest) -> Bool {
        var numbered = request
        numbered.requestID = nextRequestID()
        let expected = PendingRequest.cueStream(requestID: numbered.requestID)
        guard send(.cueStreamRequest(numbered), expecting: expected) else {
            return false
        }
        cueAnswers.sent(numbered.requestID)
        return true
    }

    @discardableResult
    private func requestCueStream(_ request: CueStreamRequest) -> Bool {
        guard sendCueRequest(request) else {
            return false
        }
        cueRequest = request
        cueRequestedAt = now
        cueMonitor = .requesting
        return true
    }

    /// Falls back to the codec that always works. False if that was what failed.
    private func retryCueStreamAsPCM() -> Bool {
        guard cueRequest != .pcmFallback else {
            return false
        }
        stopCueOutput()
        // A new request replaces the running stream, so there is nothing to stop first.
        return requestCueStream(.pcmFallback)
    }

    /// `detail` is the system's reason, when there is one worth showing.
    private func cuePlaybackFailed(detail: String? = nil) {
        if retryCueStreamAsPCM() {
            return
        }
        sendCueRequest(.stop)
        stopCueOutput()
        let reason = "This iPad can't play the stream the desktop offered."
        cueUnavailable(detail.map { "\(reason) (\($0))" } ?? reason)
    }

    private func applyCueConfig(_ config: CueStreamConfig) {
        guard cueAnswers.isCurrent(config.requestID) else {
            return
        }
        // The reply to a stop request arrives after we've already switched off.
        guard cueMonitor == .requesting || cueMonitor == .playing else {
            return
        }
        guard config.accepted else {
            stopCueOutput()
            cueUnavailable(
                config.reason.isEmpty ? "The desktop has no headphone stream." : config.reason)
            return
        }
        let receiver: CueStreamReceiver
        do {
            receiver = try CueStreamReceiver(config: config)
        } catch {
            cuePlaybackFailed()
            return
        }
        do {
            // Audio session and engine: their errors are the only clue, so pass them on.
            try cueOutput.start(buffer: receiver.buffer, sampleRate: Double(config.sampleRate))
        } catch {
            cuePlaybackFailed(detail: error.localizedDescription)
            return
        }
        cueReceiver = receiver
        lastCueAudioAt = now
        cueStalled = false
        cueMonitor = .playing
        updateHeadphones()
    }

    private func stopCueOutput() {
        cueReceiver = nil
        cueOutput.stop()
    }

    private func updateHeadphones() {
        let connected = cueOutput.hasHeadphones
        if hasHeadphones != connected {
            hasHeadphones = connected
        }
    }
}
