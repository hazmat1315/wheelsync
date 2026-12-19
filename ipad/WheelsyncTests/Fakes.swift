import Foundation

@testable import Wheelsync

@MainActor
final class FakeTransport: LinkTransport {
    var onEvent: ((TransportEvent) -> Void)?
    let address: DesktopAddress
    private(set) var isClosed = false
    private(set) var sent: [LinkFrame] = []
    private var serverSequencer = FrameSequencer()

    init(address: DesktopAddress) {
        self.address = address
    }

    var messages: [LinkMessage] {
        return sent.map { $0.message }
    }

    func open() {}

    func send(_ data: Data) {
        if let frame = try? FrameCodec.decode(data) {
            sent.append(frame)
        }
    }

    func sendAndClose(_ data: Data) {
        send(data)
        isClosed = true
    }

    func close() {
        isClosed = true
    }

    func clearSent() {
        sent.removeAll()
    }

    // MARK: The desktop's side

    func serverOpens() {
        onEvent?(.opened)
    }

    func serverCloses() {
        onEvent?(.closed("test"))
    }

    /// Goes through the real codec, like traffic from a desktop.
    func serverSends(_ message: LinkMessage) {
        if let data = try? FrameCodec.encode(message, seq: serverSequencer.next()) {
            onEvent?(.message(data))
        }
    }

    func serverSendsRaw(_ bytes: [UInt8]) {
        onEvent?(.message(Data(bytes)))
    }
}

@MainActor
final class FakeStore: PairingStore {
    let clientID = [UInt8](repeating: 1, count: 16)
    var lastServerID: String?
    var typedAddresses: [String] = []
    var customDeviceName = ""
    var tokens: [String: String] = [:]
    var servers: [String: String] = [:]

    func token(forServer serverID: String) -> String? {
        return tokens[serverID]
    }

    func setToken(_ token: String?, forServer serverID: String) {
        tokens[serverID] = token
    }

    func serverID(forAddress address: String) -> String? {
        return servers[address]
    }

    func setServerID(_ serverID: String, forAddress address: String) {
        servers[address] = serverID
    }
}

@MainActor
final class FakeBrowser: DesktopBrowsing {
    var onChange: (([DiscoveredDesktop]) -> Void)?
    var onIssue: ((String?) -> Void)?

    func start() {}
    func stop() {}
}

@MainActor
final class FakeCueOutput: CueOutput {
    var onRouteChange: (() -> Void)?
    var hasHeadphones = true
    /// Thrown by `start`, as the audio session or engine might.
    var startError: Error?
    private(set) var buffer: CueJitterBuffer?

    func start(buffer: CueJitterBuffer, sampleRate: Double) throws {
        if let error = startError {
            throw error
        }
        self.buffer = buffer
    }

    func stop() {
        buffer = nil
    }
}

/// A controller wired to fakes, with a hand-cranked clock.
@MainActor
final class Rig {
    static let serverID = String(repeating: "cd", count: 16)

    static let device = DeviceName.Device(
        systemName: "Test iPad", model: "iPad mini A17 Pro", systemVersion: "26.1")

    let store = FakeStore()
    let browser = FakeBrowser()
    let cueOutput = FakeCueOutput()
    private(set) var transports: [FakeTransport] = []
    private(set) var time = 1000.0
    private var controller: LinkController?

    var link: LinkController {
        if let existing = controller {
            return existing
        }
        let created = LinkController(
            store: store, browser: browser, cueOutput: cueOutput, device: Rig.device,
            appVersion: "0.1.0",
            clock: { [unowned self] in
                MainActor.assumeIsolated {
                    self.time
                }
            },
            makeTransport: { [unowned self] address in
                let transport = FakeTransport(address: address)
                self.transports.append(transport)
                return transport
            })
        controller = created
        return created
    }

    var transport: FakeTransport {
        return transports[transports.count - 1]
    }

    func advance(_ seconds: Double) {
        time += seconds
        link.tick()
    }

    static func ack(_ status: HelloStatus) -> LinkMessage {
        return .helloAck(
            HelloAck(
                protocolVersion: 1, serverID: Hex.bytes(serverID) ?? [], serverName: "Studio",
                appVersion: "0.1.0", status: status, sessionID: 1))
    }

    static func desktop(instance: String = "Studio") -> DiscoveredDesktop {
        return DiscoveredDesktop(
            instanceName: instance, type: "_wheelsync._tcp", domain: "local.",
            txt: ["pv": "1", "pmin": "1", "name": "Studio", "id": serverID])
    }

    /// Paired and live, with the opening traffic cleared.
    func goLive() {
        store.tokens[Rig.serverID] = "tok"
        link.connect(to: Rig.desktop())
        finishHandshake()
        transport.clearSent()
    }

    func finishHandshake() {
        transport.serverOpens()
        transport.serverSends(Rig.ack(.accepted))
    }

    func loadTrack(_ id: UInt64, on deck: DeckID, playing: Bool = false) {
        var state = DeckState(deck: deck)
        state.trackID = id
        state.durationS = 300
        state.playing = playing
        transport.serverSends(.deckState(state))
        let track = TrackSummary(
            id: id, title: "T\(id)", artist: "", durationMs: 300_000, bpm: nil, key: nil,
            source: .local)
        transport.serverSends(.trackInfo(deck, track: track, beatOffsetS: 0))
        transport.serverSends(
            .deckPosition(
                DeckPosition(
                    deck: deck, playing: playing, positionS: 60, effectiveTempo: 1,
                    serverTimeUs: 0)))
    }
}
