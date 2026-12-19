import Foundation
import Testing

@testable import Wheelsync

struct LinkSessionTests {
    private static let serverBytes = [UInt8](repeating: 0xAB, count: 16)
    private static let serverID = String(repeating: "ab", count: 16)
    private static let clientID = [UInt8](repeating: 7, count: 16)

    private func makeSession(tokens: [String: String] = [:]) -> LinkSession {
        let identity = LinkSession.Identity(
            clientID: LinkSessionTests.clientID, deviceName: "iPad", appVersion: "0.1.0")
        return LinkSession(identity: identity) { tokens[$0] }
    }

    private func ack(_ status: HelloStatus) -> LinkMessage {
        return .helloAck(
            HelloAck(
                protocolVersion: 1, serverID: LinkSessionTests.serverBytes, serverName: "Studio",
                appVersion: "0.1.0", status: status, sessionID: 1))
    }

    private func hello(token: String) -> LinkMessage {
        return .hello(
            Hello(
                clientID: LinkSessionTests.clientID, deviceName: "iPad", appVersion: "0.1.0",
                pairingToken: token))
    }

    private func liveSession() -> LinkSession {
        var session = makeSession(tokens: [LinkSessionTests.serverID: "tok"])
        _ = session.start(knownServerID: LinkSessionTests.serverID, now: 100)
        _ = session.transportOpened(now: 100)
        _ = session.received(ack(.accepted), now: 100)
        return session
    }

    private func sessionAwaitingPin() -> LinkSession {
        var session = makeSession()
        _ = session.start(knownServerID: nil, now: 100)
        _ = session.transportOpened(now: 100)
        _ = session.received(ack(.pinRequired), now: 100)
        return session
    }

    // MARK: Handshake

    @Test func knownDesktopGoesLiveWithoutAPin() {
        var session = makeSession(tokens: [LinkSessionTests.serverID: "tok"])
        #expect(
            session.start(knownServerID: LinkSessionTests.serverID, now: 0) == [.openTransport])
        #expect(session.phase == .connecting)
        #expect(session.transportOpened(now: 0.1) == [.send(hello(token: "tok"))])
        #expect(session.phase == .awaitingHelloAck)
        let effects = session.received(ack(.accepted), now: 0.2)
        #expect(effects == [.send(.ping(clientTimeUs: 200_000)), .becameLive])
        #expect(session.phase == .live)
        #expect(session.serverName == "Studio")
    }

    @Test func firstContactPairsWithAPin() {
        var session = makeSession()
        _ = session.start(knownServerID: nil, now: 0)
        #expect(session.transportOpened(now: 0) == [.send(hello(token: ""))])
        _ = session.received(ack(.pinRequired), now: 0)
        #expect(session.phase == .awaitingPin(attemptsRemaining: nil))

        #expect(session.submitPin("042917", now: 1) == [.send(.pairPin("042917"))])
        #expect(session.phase == .verifyingPin)

        let result = LinkMessage.pairResult(success: true, token: "new", attemptsRemaining: 5)
        #expect(
            session.received(result, now: 1) == [
                .saveToken(serverID: LinkSessionTests.serverID, token: "new"), .becameLive,
            ])
        #expect(session.phase == .live)
    }

    @Test func malformedPinsAreNotSent() {
        var session = sessionAwaitingPin()
        for pin in ["", "12345", "1234567", "12a456", "１２３４５６"] {
            #expect(session.submitPin(pin, now: 101).isEmpty)
        }
        #expect(session.phase == .awaitingPin(attemptsRemaining: nil))
    }

    @Test func wrongPinReportsRemainingAttempts() {
        var session = sessionAwaitingPin()
        _ = session.submitPin("111111", now: 101)
        let wrong = LinkMessage.pairResult(success: false, token: "", attemptsRemaining: 4)
        #expect(session.received(wrong, now: 101).isEmpty)
        #expect(session.phase == .awaitingPin(attemptsRemaining: 4))
        #expect(session.submitPin("222222", now: 102) == [.send(.pairPin("222222"))])
    }

    @Test func lockoutStopsAndDoesNotReconnect() {
        var session = sessionAwaitingPin()
        _ = session.submitPin("111111", now: 101)
        let locked = LinkMessage.pairResult(success: false, token: "", attemptsRemaining: 0)
        #expect(session.received(locked, now: 101) == [.closeTransport])
        #expect(session.phase == .stopped(.pairingLocked))
        #expect(session.transportClosed(now: 101).isEmpty)
        #expect(session.tick(now: 500).isEmpty)
    }

    @Test func emptyTokenOnSuccessKeepsTheStoredOne() {
        var session = sessionAwaitingPin()
        _ = session.submitPin("111111", now: 101)
        let paired = LinkMessage.pairResult(success: true, token: "", attemptsRemaining: 0)
        #expect(session.received(paired, now: 101) == [.becameLive])
    }

    @Test func revokedTokenIsForgotten() {
        var session = makeSession(tokens: [LinkSessionTests.serverID: "old"])
        _ = session.start(knownServerID: LinkSessionTests.serverID, now: 0)
        _ = session.transportOpened(now: 0)
        let effects = session.received(ack(.pinRequired), now: 0)
        #expect(effects.first == .forgetToken(serverID: LinkSessionTests.serverID))
        #expect(session.phase == .awaitingPin(attemptsRemaining: nil))
    }

    @Test func typedAddressOfAPairedDesktopRetriesOnceWithItsToken() {
        var session = makeSession(tokens: [LinkSessionTests.serverID: "tok"])
        _ = session.start(knownServerID: nil, now: 0)
        #expect(session.transportOpened(now: 0) == [.send(hello(token: ""))])
        #expect(
            session.received(ack(.pinRequired), now: 0) == [.closeTransport, .openTransport])
        #expect(session.transportOpened(now: 0) == [.send(hello(token: "tok"))])
        // Still refused: ask for the PIN rather than loop.
        _ = session.received(ack(.pinRequired), now: 0)
        #expect(session.phase == .awaitingPin(attemptsRemaining: nil))
    }

    @Test func incompatibleVersionStops() {
        var session = makeSession()
        _ = session.start(knownServerID: nil, now: 0)
        _ = session.transportOpened(now: 0)
        _ = session.received(.error(code: 6, refSeq: 0, message: "server speaks 2"), now: 0)
        let goodbye = LinkMessage.goodbye(reason: .protocolError, message: "")
        #expect(session.received(goodbye, now: 0) == [.closeTransport])
        #expect(session.phase == .stopped(.incompatibleVersion("server speaks 2")))
    }

    // MARK: Heartbeat

    @Test func pingsOncePerSecondWhileLive() {
        var session = liveSession()
        #expect(session.tick(now: 100.5).isEmpty)
        #expect(session.tick(now: 101) == [.send(.ping(clientTimeUs: 101_000_000))])
        #expect(session.tick(now: 101.1).isEmpty)
        _ = session.received(.pong(clientTimeUs: 101_000_000, serverTimeUs: 5), now: 101.2)
        #expect(session.tick(now: 102) == [.send(.ping(clientTimeUs: 102_000_000))])
    }

    @Test func pingsWhileWaitingForAPin() {
        var session = sessionAwaitingPin()
        #expect(session.tick(now: 101) == [.send(.ping(clientTimeUs: 101_000_000))])
    }

    @Test func missingPongsForThreeSecondsDropTheLink() {
        var session = liveSession()
        _ = session.tick(now: 101)
        _ = session.tick(now: 102)
        #expect(session.tick(now: 103) == [.closeTransport, .lostLive])
        #expect(session.phase == .waitingToReconnect(attempt: 1, until: 104))
    }

    @Test func pongsKeepTheLinkAlive() {
        var session = liveSession()
        for second in 1...20 {
            let now = 100 + Double(second)
            _ = session.tick(now: now)
            _ = session.received(
                .pong(clientTimeUs: LinkSession.micros(now), serverTimeUs: 1), now: now + 0.01)
        }
        #expect(session.phase == .live)
    }

    // MARK: Reconnect

    @Test func backoffDoublesToTenSeconds() {
        var backoff = ReconnectBackoff()
        let delays = (0..<7).map { _ in backoff.nextDelay() }
        #expect(delays == [1, 2, 4, 8, 10, 10, 10])
        for _ in 0..<1000 {
            #expect(backoff.nextDelay() == 10)
        }
        backoff.reset()
        #expect(backoff.nextDelay() == 1)
    }

    @Test func socketLossReconnectsWithGrowingDelaysAndResetsOnceLive() {
        var session = liveSession()
        #expect(session.transportClosed(now: 200) == [.closeTransport, .lostLive])
        #expect(session.phase == .waitingToReconnect(attempt: 1, until: 201))
        #expect(session.tick(now: 200.9).isEmpty)
        #expect(session.tick(now: 201) == [.openTransport])

        #expect(session.transportClosed(now: 201) == [.closeTransport])
        #expect(session.phase == .waitingToReconnect(attempt: 2, until: 203))
        _ = session.tick(now: 203)
        _ = session.transportOpened(now: 203)
        _ = session.received(ack(.accepted), now: 203)
        #expect(session.phase == .live)

        _ = session.transportClosed(now: 300)
        #expect(session.phase == .waitingToReconnect(attempt: 1, until: 301))
    }

    @Test func serverShutdownAndTimeoutReconnect() {
        for reason in [GoodbyeReason.serverShutdown, .timeout, .normal, .protocolError] {
            var session = liveSession()
            let effects = session.received(.goodbye(reason: reason, message: ""), now: 200)
            #expect(effects == [.closeTransport, .lostLive])
            #expect(session.phase == .waitingToReconnect(attempt: 1, until: 201))
        }
    }

    @Test func replacedNeverReconnects() {
        var session = liveSession()
        let effects = session.received(.goodbye(reason: .replaced, message: ""), now: 200)
        #expect(effects == [.closeTransport, .lostLive])
        #expect(session.phase == .stopped(.replaced))
        #expect(session.tick(now: 1000).isEmpty)
    }

    @Test func connectAndHelloTimeoutsRetry() {
        var session = makeSession()
        _ = session.start(knownServerID: nil, now: 0)
        #expect(session.tick(now: 7.9).isEmpty)
        #expect(session.tick(now: 8) == [.closeTransport])
        #expect(session.phase == .waitingToReconnect(attempt: 1, until: 9))
        _ = session.tick(now: 9)
        _ = session.transportOpened(now: 9)
        #expect(session.tick(now: 14) == [.closeTransport])
        #expect(session.phase == .waitingToReconnect(attempt: 2, until: 16))
    }

    @Test func retryNowSkipsTheDelay() {
        var session = liveSession()
        #expect(session.retryNow(now: 150).isEmpty)
        _ = session.transportClosed(now: 200)
        #expect(session.retryNow(now: 200.1) == [.openTransport])
    }

    @Test func userStopSaysGoodbyeAndStaysStopped() {
        var session = liveSession()
        #expect(
            session.stop() == [.sendAndClose(.goodbye(reason: .normal, message: "")), .lostLive])
        #expect(session.phase == .stopped(.userDisconnected))
        #expect(session.tick(now: 1000).isEmpty)
        #expect(session.transportClosed(now: 1000).isEmpty)
    }

    @Test func lateMessagesAreIgnoredWhenNotConnected() {
        var session = makeSession()
        #expect(session.received(ack(.accepted), now: 0).isEmpty)
        #expect(session.phase == .idle)
        let pair = LinkMessage.pairResult(success: true, token: "x", attemptsRemaining: 0)
        #expect(session.received(pair, now: 0).isEmpty)
    }
}
