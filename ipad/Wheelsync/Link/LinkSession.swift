import Foundation

/// Connection, pairing, heartbeat and reconnect logic as a pure state machine.
///
/// Events go in (`start`, `transportOpened`, `received`, `tick` …) with the current monotonic time in
/// seconds, and effects come out. `LinkController` performs the effects. There are no sockets or
/// timers in here, so every path is unit-testable.
struct LinkSession {
    enum StopReason: Equatable {
        case userDisconnected
        /// A newer connection from this device took over (§5.3): never auto-reconnect.
        case replaced
        /// No common protocol version.
        case incompatibleVersion(String)
        /// Too many wrong PINs; the desktop now shows a new one.
        case pairingLocked
    }

    enum Phase: Equatable {
        case idle
        case connecting
        case awaitingHelloAck
        /// `attemptsRemaining` is nil until a PIN has been rejected.
        case awaitingPin(attemptsRemaining: Int?)
        case verifyingPin
        case live
        case waitingToReconnect(attempt: Int, until: Double)
        case stopped(StopReason)
    }

    enum Effect: Equatable {
        case openTransport
        /// Drop the socket. Events from it must be ignored from here on.
        case closeTransport
        case send(LinkMessage)
        /// Send one last message, then close once it is flushed.
        case sendAndClose(LinkMessage)
        case saveToken(serverID: String, token: String)
        case forgetToken(serverID: String)
        case becameLive
        /// The live session ended (state on screen is now stale).
        case lostLive
    }

    struct Identity: Equatable {
        var clientID: [UInt8]
        var deviceName: String
        var appVersion: String
    }

    static let connectTimeout: Double = 8
    static let helloTimeout: Double = 5
    static let pingInterval: Double = 1
    static let pongTimeout: Double = 3

    private(set) var phase: Phase = .idle
    private(set) var serverID: String?
    private(set) var serverName: String?
    private(set) var backoff = ReconnectBackoff()
    private(set) var clock = ClockSync()

    private var identity: Identity
    private let tokenForServer: (String) -> String?

    private var phaseStarted: Double = 0
    private var lastPingSent: Double = 0
    private var lastPongReceived: Double = 0
    private var sentToken = ""
    /// Guards the "server turned out to be one we know" retry so it can happen only once per start.
    private var retriedWithStoredToken = false
    private var incompatibleMessage: String?

    init(identity: Identity, tokenForServer: @escaping (String) -> String?) {
        self.identity = identity
        self.tokenForServer = tokenForServer
    }

    /// True while a Ping heartbeat should be running.
    var heartbeatActive: Bool {
        switch phase {
        case .awaitingPin, .verifyingPin, .live:
            return true
        default:
            return false
        }
    }

    // MARK: - User actions

    /// Takes effect with the next Hello: the desktop reads the name only there.
    mutating func rename(to deviceName: String) {
        identity.deviceName = deviceName
    }

    /// Connects to a (new) desktop. `knownServerID` comes from mDNS TXT `id` or a remembered address.
    mutating func start(knownServerID: String?, now: Double) -> [Effect] {
        var effects = leaveCurrentSession()
        serverID = knownServerID
        serverName = nil
        backoff.reset()
        retriedWithStoredToken = false
        effects.append(contentsOf: open(now: now))
        return effects
    }

    /// User-requested disconnect.
    mutating func stop() -> [Effect] {
        let effects = leaveCurrentSession()
        phase = .stopped(.userDisconnected)
        return effects
    }

    mutating func submitPin(_ pin: String, now: Double) -> [Effect] {
        guard case .awaitingPin = phase, PairingPin.isValid(pin) else {
            return []
        }
        enter(.verifyingPin, now: now)
        return [.send(.pairPin(pin))]
    }

    /// Skips the remaining backoff delay.
    mutating func retryNow(now: Double) -> [Effect] {
        guard case .waitingToReconnect = phase else {
            return []
        }
        return open(now: now)
    }

    // MARK: - Transport events

    mutating func transportOpened(now: Double) -> [Effect] {
        guard phase == .connecting else {
            return []
        }
        var token = ""
        if let id = serverID, let stored = tokenForServer(id) {
            token = stored
        }
        sentToken = token
        enter(.awaitingHelloAck, now: now)
        let hello = Hello(
            clientID: identity.clientID, deviceName: identity.deviceName,
            appVersion: identity.appVersion, pairingToken: token)
        return [.send(.hello(hello))]
    }

    /// The socket failed or was closed by the other side.
    mutating func transportClosed(now: Double) -> [Effect] {
        switch phase {
        case .idle, .stopped, .waitingToReconnect:
            return []
        case .connecting, .awaitingHelloAck, .awaitingPin, .verifyingPin, .live:
            if let text = incompatibleMessage {
                return halt(.incompatibleVersion(text))
            }
            return scheduleReconnect(now: now)
        }
    }

    mutating func received(_ message: LinkMessage, now: Double) -> [Effect] {
        switch message {
        case .helloAck(let ack):
            return handleHelloAck(ack, now: now)
        case .pairResult(let success, let token, let attemptsRemaining):
            return handlePairResult(
                success: success, token: token, attemptsRemaining: Int(attemptsRemaining), now: now)
        case .pong(let clientTimeUs, let serverTimeUs):
            guard heartbeatActive else {
                return []
            }
            lastPongReceived = now
            clock.addSample(
                clientSentUs: clientTimeUs, serverUs: serverTimeUs, nowUs: LinkSession.micros(now))
            return []
        case .goodbye(let reason, let text):
            return handleGoodbye(reason, text: text, now: now)
        case .error(let code, _, let text):
            return handleError(code: code, text: text)
        default:
            return []
        }
    }

    /// Call about ten times a second.
    mutating func tick(now: Double) -> [Effect] {
        switch phase {
        case .idle, .stopped:
            return []
        case .connecting:
            if now - phaseStarted >= LinkSession.connectTimeout {
                return scheduleReconnect(now: now)
            }
            return []
        case .awaitingHelloAck:
            if now - phaseStarted >= LinkSession.helloTimeout {
                return scheduleReconnect(now: now)
            }
            return []
        case .waitingToReconnect(_, let until):
            if now >= until {
                return open(now: now)
            }
            return []
        case .awaitingPin, .verifyingPin, .live:
            if now - lastPongReceived >= LinkSession.pongTimeout {
                return scheduleReconnect(now: now)
            }
            if now - lastPingSent >= LinkSession.pingInterval {
                lastPingSent = now
                return [.send(.ping(clientTimeUs: LinkSession.micros(now)))]
            }
            return []
        }
    }

    static func micros(_ seconds: Double) -> UInt64 {
        return UInt64(max(0, seconds) * 1_000_000)
    }

    // MARK: - Internals

    private mutating func enter(_ newPhase: Phase, now: Double) {
        phase = newPhase
        phaseStarted = now
    }

    private mutating func open(now: Double) -> [Effect] {
        enter(.connecting, now: now)
        incompatibleMessage = nil
        clock.reset()
        return [.openTransport]
    }

    /// Ends whatever is in progress because the user chose to, saying Goodbye when possible.
    private mutating func leaveCurrentSession() -> [Effect] {
        switch phase {
        case .idle, .stopped, .waitingToReconnect:
            return []
        case .connecting:
            return [.closeTransport]
        case .awaitingHelloAck, .awaitingPin, .verifyingPin:
            return [.sendAndClose(.goodbye(reason: .normal, message: ""))]
        case .live:
            return [.sendAndClose(.goodbye(reason: .normal, message: "")), .lostLive]
        }
    }

    private mutating func scheduleReconnect(now: Double) -> [Effect] {
        let wasLive = phase == .live
        let delay = backoff.nextDelay()
        enter(.waitingToReconnect(attempt: backoff.attempt, until: now + delay), now: now)
        return wasLive ? [.closeTransport, .lostLive] : [.closeTransport]
    }

    private mutating func halt(_ reason: StopReason) -> [Effect] {
        let wasLive = phase == .live
        phase = .stopped(reason)
        return wasLive ? [.closeTransport, .lostLive] : [.closeTransport]
    }

    private mutating func startHeartbeat(now: Double) -> Effect {
        lastPingSent = now
        lastPongReceived = now
        return .send(.ping(clientTimeUs: LinkSession.micros(now)))
    }

    private mutating func handleHelloAck(_ ack: HelloAck, now: Double) -> [Effect] {
        guard phase == .awaitingHelloAck else {
            return []
        }
        let id = Hex.string(ack.serverID)
        serverID = id
        serverName = ack.serverName

        switch ack.status {
        case .accepted:
            backoff.reset()
            enter(.live, now: now)
            return [startHeartbeat(now: now), .becameLive]
        case .pinRequired:
            let stored = tokenForServer(id)
            if sentToken.isEmpty && stored != nil && !retriedWithStoredToken {
                // Typed address or changed id: it is a desktop we already paired with, so say Hello
                // again with its token instead of asking for a PIN.
                retriedWithStoredToken = true
                return [.closeTransport] + open(now: now)
            }
            enter(.awaitingPin(attemptsRemaining: nil), now: now)
            let ping = startHeartbeat(now: now)
            if !sentToken.isEmpty && stored == sentToken {
                // The desktop revoked the pairing.
                return [.forgetToken(serverID: id), ping]
            }
            return [ping]
        }
    }

    private mutating func handlePairResult(
        success: Bool, token: String, attemptsRemaining: Int, now: Double
    ) -> [Effect] {
        guard phase == .verifyingPin else {
            return []
        }
        if success {
            backoff.reset()
            enter(.live, now: now)
            // An empty token means "already paired": keep the one we have.
            if let id = serverID, !token.isEmpty {
                return [.saveToken(serverID: id, token: token), .becameLive]
            }
            return [.becameLive]
        }
        if attemptsRemaining == 0 {
            return halt(.pairingLocked)
        }
        enter(.awaitingPin(attemptsRemaining: attemptsRemaining), now: now)
        return []
    }

    private mutating func handleGoodbye(
        _ reason: GoodbyeReason, text: String, now: Double
    ) -> [Effect] {
        switch phase {
        case .idle, .stopped, .waitingToReconnect:
            return []
        default:
            break
        }
        if reason == .replaced {
            return halt(.replaced)
        }
        if let incompatible = incompatibleMessage {
            return halt(.incompatibleVersion(incompatible))
        }
        return scheduleReconnect(now: now)
    }

    private mutating func handleError(code: UInt16, text: String) -> [Effect] {
        switch LinkErrorCode(rawValue: code) {
        case .incompatibleVersion:
            // Goodbye(ProtocolError) follows; remember why so we don't loop on it.
            incompatibleMessage = text
            return []
        case .pairingLocked:
            switch phase {
            case .awaitingPin, .verifyingPin:
                return halt(.pairingLocked)
            default:
                return []
            }
        default:
            return []
        }
    }
}

/// The 6-digit desktop PIN. Kept as text so leading zeros survive.
enum PairingPin {
    static let length = 6

    static func isValid(_ pin: String) -> Bool {
        return pin.utf8.count == length && pin.utf8.allSatisfy { $0 >= 48 && $0 <= 57 }
    }
}
