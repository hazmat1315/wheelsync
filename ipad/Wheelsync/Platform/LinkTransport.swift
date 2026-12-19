import Foundation
import Network

enum TransportEvent {
    case opened
    case message(Data)
    case closed(String)
}

/// One WebSocket connection. All calls and events happen on the main actor.
@MainActor
protocol LinkTransport: AnyObject {
    var onEvent: ((TransportEvent) -> Void)? { get set }
    func open()
    func send(_ data: Data)
    /// Sends a last frame, then closes once it has left.
    func sendAndClose(_ data: Data)
    func close()
}

/// WebSocket over plain TCP with Nagle disabled (PROTOCOL.md §3), on Network.framework.
@MainActor
final class WebSocketTransport: LinkTransport {
    var onEvent: ((TransportEvent) -> Void)?

    private let connection: NWConnection
    private var isFinished = false

    init(address: DesktopAddress) {
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        let parameters = NWParameters(tls: nil, tcp: tcp)
        parameters.serviceClass = .responsiveData
        let webSocket = NWProtocolWebSocket.Options()
        webSocket.autoReplyPing = true
        webSocket.maximumMessageSize = 8 * 1024 * 1024
        parameters.defaultProtocolStack.applicationProtocols.insert(webSocket, at: 0)
        connection = NWConnection(
            to: WebSocketTransport.endpoint(for: address), using: parameters)
    }

    static func endpoint(for address: DesktopAddress) -> NWEndpoint {
        switch address {
        case .bonjour(let name, let type, let domain):
            return .service(name: name, type: type, domain: domain, interface: nil)
        case .hostPort(let host, let port):
            // The WebSocket handshake needs a URL endpoint: with a plain host/port endpoint
            // Network.framework aborts the connection.
            if let url = webSocketURL(for: address) {
                return .url(url)
            }
            return .hostPort(host: NWEndpoint.Host(host), port: NWEndpoint.Port(integerLiteral: port))
        }
    }

    static func webSocketURL(for address: DesktopAddress) -> URL? {
        guard case .hostPort = address else {
            return nil
        }
        // `display` brackets IPv6 addresses. A zone id ("fe80::1%en0") must be escaped in a URL.
        let authority = address.display.replacingOccurrences(of: "%", with: "%25")
        return URL(string: "ws://\(authority)/")
    }

    func open() {
        connection.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                self?.stateChanged(state)
            }
        }
        connection.start(queue: .main)
    }

    func send(_ data: Data) {
        guard !isFinished else {
            return
        }
        connection.send(
            content: data, contentContext: WebSocketTransport.binaryContext(), isComplete: true,
            completion: .contentProcessed({ [weak self] error in
                guard let error = error else {
                    return
                }
                MainActor.assumeIsolated {
                    self?.finish(error.localizedDescription)
                }
            }))
    }

    func sendAndClose(_ data: Data) {
        guard !isFinished else {
            return
        }
        isFinished = true
        onEvent = nil
        connection.stateUpdateHandler = nil
        let closing = connection
        closing.send(
            content: data, contentContext: WebSocketTransport.binaryContext(), isComplete: true,
            completion: .contentProcessed({ _ in
                closing.cancel()
            }))
        // A dead link never reports completion; don't leave the socket open for it.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
            closing.cancel()
        }
    }

    func close() {
        isFinished = true
        onEvent = nil
        connection.stateUpdateHandler = nil
        connection.cancel()
    }

    private static func binaryContext() -> NWConnection.ContentContext {
        let metadata = NWProtocolWebSocket.Metadata(opcode: .binary)
        return NWConnection.ContentContext(identifier: "frame", metadata: [metadata])
    }

    private func stateChanged(_ state: NWConnection.State) {
        switch state {
        case .ready:
            onEvent?(.opened)
            receiveNext()
        case .waiting(let error), .failed(let error):
            // `waiting` means refused/unreachable. Retrying is the session's job (backoff), and a new
            // connection also re-resolves the Bonjour name.
            finish(error.localizedDescription)
        case .cancelled:
            finish("cancelled")
        default:
            break
        }
    }

    private func receiveNext() {
        guard !isFinished else {
            return
        }
        connection.receiveMessage { [weak self] content, context, _, error in
            let metadata =
                context?.protocolMetadata(definition: NWProtocolWebSocket.definition)
                as? NWProtocolWebSocket.Metadata
            let opcode = metadata?.opcode
            let problem = error?.localizedDescription
            MainActor.assumeIsolated {
                self?.received(content, opcode: opcode, problem: problem)
            }
        }
    }

    private func received(
        _ content: Data?, opcode: NWProtocolWebSocket.Opcode?, problem: String?
    ) {
        guard !isFinished else {
            return
        }
        if let data = content, opcode == .binary {
            onEvent?(.message(data))
        }
        if let text = problem {
            finish(text)
        } else if opcode == .close || (content == nil && opcode == nil) {
            finish("closed by the desktop")
        } else {
            receiveNext()
        }
    }

    private func finish(_ reason: String) {
        guard !isFinished else {
            return
        }
        isFinished = true
        connection.stateUpdateHandler = nil
        connection.cancel()
        let handler = onEvent
        onEvent = nil
        handler?(.closed(reason))
    }
}
