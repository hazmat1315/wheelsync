import Foundation
import Network
import Testing

@testable import Wheelsync

/// A tiny stand-in desktop on Network.framework: answers Hello with HelloAck, and Ping with Pong.
@MainActor
private final class LoopbackDesktop {
    let listener: NWListener
    private var connections: [NWConnection] = []
    private(set) var received: [LinkMessage] = []
    private(set) var isReady = false
    private var sequencer = FrameSequencer()

    init(serviceName: String?) throws {
        let parameters = NWParameters(tls: nil, tcp: NWProtocolTCP.Options())
        let webSocket = NWProtocolWebSocket.Options()
        parameters.defaultProtocolStack.applicationProtocols.insert(webSocket, at: 0)
        listener = try NWListener(using: parameters, on: .any)
        if let name = serviceName {
            listener.service = NWListener.Service(name: name, type: LinkProtocol.serviceType)
        }
        listener.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                if case .ready = state {
                    self?.isReady = true
                }
            }
        }
        listener.newConnectionHandler = { [weak self] connection in
            MainActor.assumeIsolated {
                self?.accept(connection)
            }
        }
        listener.start(queue: .main)
    }

    func stop() {
        for connection in connections {
            connection.cancel()
        }
        listener.cancel()
    }

    private func accept(_ connection: NWConnection) {
        connections.append(connection)
        connection.start(queue: .main)
        receive(on: connection)
    }

    private func receive(on connection: NWConnection) {
        connection.receiveMessage { [weak self] content, _, _, error in
            let failed = error != nil
            MainActor.assumeIsolated {
                if let data = content, let frame = try? FrameCodec.decode(data) {
                    self?.answer(frame.message, on: connection)
                }
                if !failed {
                    self?.receive(on: connection)
                }
            }
        }
    }

    private func answer(_ message: LinkMessage, on connection: NWConnection) {
        received.append(message)
        switch message {
        case .hello:
            send(Rig.ack(.accepted), on: connection)
            // Larger than any TCP segment: checks message reassembly.
            let waveform = WaveformData(
                requestID: 1, trackID: 1, kind: .detail, sampleRate: 44_100, samplesPerBin: 256,
                totalBins: 8192, startBin: 0, bins: [UInt8](repeating: 5, count: 32_768))
            send(.waveformData(waveform), on: connection)
        case .ping(let clientTimeUs):
            send(.pong(clientTimeUs: clientTimeUs, serverTimeUs: 1), on: connection)
        default:
            break
        }
    }

    private func send(_ message: LinkMessage, on connection: NWConnection) {
        guard let data = try? FrameCodec.encode(message, seq: sequencer.next()) else {
            return
        }
        let metadata = NWProtocolWebSocket.Metadata(opcode: .binary)
        let context = NWConnection.ContentContext(identifier: "test", metadata: [metadata])
        connection.send(
            content: data, contentContext: context, isComplete: true, completion: .idempotent)
    }
}

/// The real transport against a real WebSocket server on this machine.
@MainActor
struct WebSocketTransportTests {
    private func wait(
        upTo seconds: Double = 15, until condition: @MainActor () -> Bool
    ) async -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if condition() {
                return true
            }
            try? await Task.sleep(nanoseconds: 20_000_000)
        }
        return condition()
    }

    private func exchange(with address: DesktopAddress, desktop: LoopbackDesktop) async {
        let transport = WebSocketTransport(address: address)
        var opened = false
        var closed = false
        var messages: [LinkMessage] = []
        transport.onEvent = { event in
            switch event {
            case .opened:
                opened = true
                let hello = Hello(
                    clientID: [UInt8](repeating: 1, count: 16), deviceName: "iPad",
                    appVersion: "0.1.0", pairingToken: "")
                if let data = try? FrameCodec.encode(.hello(hello), seq: 1) {
                    transport.send(data)
                }
            case .message(let data):
                if let frame = try? FrameCodec.decode(data) {
                    messages.append(frame.message)
                }
            case .closed(let reason):
                closed = true
                Issue.record("closed: \(reason)")
            }
        }
        transport.open()
        let reached1 = await wait { messages.count == 2 || closed }
        #expect(reached1)
        guard !closed else {
            return
        }
        #expect(opened)
        #expect(messages.first == Rig.ack(.accepted))
        if case .waveformData(let waveform)? = messages.last {
            #expect(waveform.bins.count == 32_768)
        } else {
            Issue.record("expected the large frame second")
        }

        // A Goodbye must leave before the socket closes.
        let goodbye = LinkMessage.goodbye(reason: .normal, message: "")
        if let data = try? FrameCodec.encode(goodbye, seq: 2) {
            transport.sendAndClose(data)
        }
        let reached2 = await wait { desktop.received.contains(goodbye) }
        #expect(reached2)
    }

    @Test func buildsWebSocketURLs() {
        let expected = [
            "192.168.1.20": "ws://192.168.1.20:47290/",
            "studio.local:81": "ws://studio.local:81/",
            "[fe80::1%en0]:81": "ws://[fe80::1%25en0]:81/",
        ]
        for (typed, url) in expected {
            let address = DesktopAddress.parse(typed)
            let built = address.flatMap { WebSocketTransport.webSocketURL(for: $0) }
            #expect(built?.absoluteString == url)
        }
    }

    @Test(arguments: ["127.0.0.1", "::1", "localhost"])
    func exchangesFramesOverARealSocket(host: String) async throws {
        let desktop = try LoopbackDesktop(serviceName: nil)
        defer {
            desktop.stop()
        }
        let reached3 = await wait { desktop.isReady }
        #expect(reached3)
        let port = try #require(desktop.listener.port)
        await exchange(
            with: .hostPort(host: host, port: port.rawValue), desktop: desktop)
    }

    @Test func exchangesFramesWithABonjourService() async throws {
        let name = "Test \(UUID().uuidString.prefix(8))"
        let desktop = try LoopbackDesktop(serviceName: name)
        defer {
            desktop.stop()
        }
        let reached4 = await wait { desktop.isReady }
        #expect(reached4)
        await exchange(
            with: .bonjour(name: name, type: LinkProtocol.serviceType, domain: "local."),
            desktop: desktop)
    }

    @Test func refusedConnectionsReportClosed() async throws {
        // Port 9 (discard) has no listener on a test machine.
        let transport = WebSocketTransport(address: .hostPort(host: "127.0.0.1", port: 9))
        var closed = false
        transport.onEvent = { event in
            if case .closed = event {
                closed = true
            }
        }
        transport.open()
        let reached5 = await wait { closed }
        #expect(reached5)
    }
}
