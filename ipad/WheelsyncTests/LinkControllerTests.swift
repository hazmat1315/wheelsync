import Foundation
import Testing

@testable import Wheelsync

@MainActor
struct LinkControllerTests {
    // MARK: Connecting

    @Test func pairsStoresTheTokenAndAsksForTheLibrary() {
        let rig = Rig()
        rig.link.connect(to: Rig.desktop())
        rig.transport.serverOpens()
        rig.transport.serverSends(Rig.ack(.pinRequired))
        #expect(rig.link.phase == .awaitingPin(attemptsRemaining: nil))
        #expect(!rig.link.showsSurface)

        rig.link.submitPin("012345")
        #expect(rig.transport.messages.last == .pairPin("012345"))
        rig.transport.serverSends(.pairResult(success: true, token: "t0k", attemptsRemaining: 5))

        #expect(rig.link.isLive)
        #expect(rig.link.showsSurface)
        #expect(rig.store.tokens[Rig.serverID] == "t0k")
        #expect(rig.store.lastServerID == Rig.serverID)
        let asksForLibrary = rig.transport.messages.contains { message in
            if case .libraryQuery = message {
                return true
            }
            return false
        }
        #expect(asksForLibrary)
        #expect(rig.transport.sent.map { $0.seq } == Array(1...UInt32(rig.transport.sent.count)))
    }

    @Test func reconnectsToTheLastDesktopWhenItAppears() {
        let rig = Rig()
        rig.store.tokens[Rig.serverID] = "tok"
        rig.store.lastServerID = Rig.serverID
        _ = rig.link
        rig.browser.onChange?([Rig.desktop()])
        #expect(rig.transports.count == 1)
        #expect(rig.link.phase == .connecting)
    }

    @Test func doesNotJumpBackInAfterTheUserDisconnects() {
        let rig = Rig()
        rig.goLive()
        rig.link.disconnect()
        #expect(rig.transport.messages == [.goodbye(reason: .normal, message: "")])
        #expect(rig.transport.isClosed)
        #expect(!rig.link.showsSurface)
        rig.browser.onChange?([Rig.desktop()])
        rig.advance(60)
        #expect(rig.transports.count == 1)
    }

    @Test func linkLossKeepsTheSurfaceAndReconnectsThroughMDNS() {
        let rig = Rig()
        rig.goLive()
        rig.transport.serverCloses()
        #expect(rig.link.showsSurface)
        #expect(!rig.link.isLive)

        // The desktop came back under another instance name.
        rig.browser.onChange?([Rig.desktop(instance: "Studio (2)")])
        rig.advance(0.5)
        #expect(rig.transports.count == 1)
        rig.advance(0.5)
        #expect(rig.transports.count == 2)
        #expect(rig.transport.address == Rig.desktop(instance: "Studio (2)").address)
        rig.finishHandshake()
        #expect(rig.link.isLive)
    }

    @Test func eventsFromAnOldSocketAreIgnored() {
        let rig = Rig()
        rig.goLive()
        let old = rig.transport
        old.serverCloses()
        rig.advance(1)
        rig.finishHandshake()
        old.serverSends(.goodbye(reason: .replaced, message: ""))
        old.serverCloses()
        #expect(rig.link.isLive)
    }

    @Test func rememberedTypedAddressSendsItsTokenStraightAway() {
        let rig = Rig()
        rig.store.tokens[Rig.serverID] = "tok"
        rig.store.servers["10.0.0.2:47290"] = Rig.serverID
        #expect(rig.link.connect(typed: "10.0.0.2"))
        rig.transport.serverOpens()
        guard case .hello(let hello)? = rig.transport.messages.first else {
            Issue.record("expected Hello first")
            return
        }
        #expect(hello.pairingToken == "tok")
        #expect(rig.link.typedAddresses == ["10.0.0.2:47290"])
        #expect(!rig.link.connect(typed: "not an address"))
    }

    @Test func backgroundingSaysGoodbyeAndForegroundingReconnects() {
        let rig = Rig()
        rig.goLive()
        rig.link.suspend()
        #expect(rig.transport.messages.last == .goodbye(reason: .normal, message: ""))
        #expect(rig.link.showsSurface)
        rig.link.resume()
        #expect(rig.transports.count == 2)
        rig.finishHandshake()
        #expect(rig.link.isLive)
    }

    @Test func malformedAndUnknownFramesAreHarmless() {
        let rig = Rig()
        rig.goLive()
        rig.transport.serverSendsRaw([])
        rig.transport.serverSendsRaw([0x77, 0x77, 0, 0, 1, 0, 0, 0])
        rig.transport.serverSendsRaw([0x00, 0x03, 0, 0, 1, 0, 0, 0, 9])
        #expect(rig.link.isLive)
    }

    // MARK: Local echo

    @Test func fadersEchoLocallyThenTheServerWins() {
        let rig = Rig()
        rig.goLive()
        rig.link.beginEdit(.crossfader)
        rig.link.edit(.crossfader, 0.5)
        #expect(rig.transport.messages == [.crossfader(0.5)])

        var server = MixerState()
        server.crossfader = -1
        rig.transport.serverSends(.mixerState(server))
        #expect(rig.link.value(.crossfader) == 0.5)

        rig.link.endEdit(.crossfader)
        rig.advance(0.2)
        #expect(rig.link.value(.crossfader) == 0.5)
        rig.advance(0.2)
        #expect(rig.link.value(.crossfader) == -1)
    }

    @Test func unchangedValuesAreNotSentAgain() {
        let rig = Rig()
        rig.goLive()
        rig.link.beginEdit(.masterVolume)
        rig.link.edit(.masterVolume, 2)
        rig.link.edit(.masterVolume, 3)
        #expect(rig.transport.messages == [.masterVolume(1)])
    }

    @Test func controlsAreDroppedWhileDisconnected() {
        let rig = Rig()
        rig.goLive()
        rig.transport.serverCloses()
        rig.link.edit(.crossfader, 1)
        rig.link.togglePlay(.a)
        rig.advance(1)
        rig.finishHandshake()
        let stale = rig.transport.messages.contains { message in
            return message == .crossfader(1) || message == .transport(.a, .togglePlay)
        }
        #expect(!stale)
        #expect(rig.link.value(.crossfader) == 0)
    }

    // MARK: Jog

    @Test func scratchingSendsTouchDeltasAndReleaseInOrder() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(5, on: .a, playing: true)
        rig.transport.clearSent()
        let input = JogInput(link: rig.link, deck: .a)
        input.began(id: 1, x: 50, y: 0, radius: 100)
        input.moved(id: 1, x: 35.355339, y: 35.355339)
        input.moved(id: 1, x: 0, y: 50)
        input.flush()
        input.flush()
        input.moved(id: 1, x: -50, y: 0)
        input.ended(id: 1)

        let messages = rig.transport.messages
        #expect(messages.count == 4)
        #expect(messages.first == .jogTouch(.a, touched: true))
        #expect(messages.last == .jogTouch(.a, touched: false))
        for message in messages.dropFirst().dropLast() {
            guard case .jog(.a, .scratch, let revs) = message else {
                Issue.record("expected a scratch jog")
                continue
            }
            #expect(abs(revs - 0.25) < 1e-5)
        }
        // Half a turn is 0.9 s of audio, shown before the server confirms.
        #expect(abs(rig.link.playheadPosition(.a) - 60.9) < 1e-5)
    }

    @Test func ringBendsWithoutTouchMessages() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(5, on: .b, playing: true)
        rig.transport.clearSent()
        let input = JogInput(link: rig.link, deck: .b)
        input.began(id: 1, x: 90, y: 0, radius: 100)
        input.moved(id: 1, x: 0, y: 90)
        input.ended(id: 1)
        guard case .jog(.b, .bend, _)? = rig.transport.messages.first else {
            Issue.record("expected a bend")
            return
        }
        #expect(rig.transport.messages.count == 1)
        #expect(rig.link.playheadPosition(.b) == 60)
    }

    @Test func aRecordHeldDuringALinkDropIsReleasedAfterwards() {
        let rig = Rig()
        rig.goLive()
        rig.link.platterGrabbed(.a)
        rig.link.cuePressed(.b)
        rig.transport.serverCloses()
        rig.link.platterReleased(.a)
        rig.link.cueReleased(.b)
        rig.advance(1)
        rig.finishHandshake()
        #expect(rig.transport.messages.contains(.jogTouch(.a, touched: false)))
        #expect(rig.transport.messages.contains(.transport(.b, .cueUp)))
    }

    // MARK: Library

    private func requestID(_ rig: Rig) -> UInt32? {
        for message in rig.transport.messages.reversed() {
            if case .libraryQuery(let id, _, _, _) = message {
                return id
            }
        }
        return nil
    }

    private func page(_ ids: ClosedRange<UInt64>) -> [TrackSummary] {
        return ids.map { id in
            TrackSummary(
                id: id, title: "T\(id)", artist: "", durationMs: 1000, bpm: 120, key: nil,
                source: .local)
        }
    }

    @Test func librarySearchPagesAndIgnoresStaleReplies() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.searchLibrary("a")
        let stale = try #require(requestID(rig))
        rig.link.searchLibrary("ab")
        let current = try #require(requestID(rig))
        rig.transport.serverSends(
            .libraryResults(requestID: stale, total: 1, offset: 0, tracks: page(9...9)))
        #expect(rig.link.library.isLoading)
        rig.transport.serverSends(
            .libraryResults(requestID: current, total: 3, offset: 0, tracks: page(1...2)))
        #expect(rig.link.library.tracks.map { $0.id } == [1, 2])
        #expect(rig.link.library.canLoadMore)

        rig.link.loadMoreLibrary()
        let next = try #require(requestID(rig))
        #expect(
            rig.transport.messages.last
                == .libraryQuery(requestID: next, query: "ab", offset: 2, limit: 100))
        rig.transport.serverSends(
            .libraryResults(requestID: next, total: 3, offset: 2, tracks: page(3...3)))
        #expect(rig.link.library.tracks.map { $0.id } == [1, 2, 3])
        #expect(!rig.link.library.canLoadMore)
    }

    @Test func playingDecksAreProtectedFromLoading() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(1, on: .a, playing: true)
        rig.transport.clearSent()
        rig.link.load(page(2...2)[0], on: .a)
        #expect(rig.transport.messages.isEmpty)
        #expect(rig.link.loading[.a] == nil)
        rig.link.load(page(2...2)[0], on: .b)
        #expect(rig.transport.messages == [.loadTrack(.b, trackID: 2)])
        #expect(rig.link.loading[.b]?.id == 2)
    }

    @Test func aSecondTapReplacesThePlayingDeck() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(1, on: .a, playing: true)
        rig.transport.clearSent()
        let track = page(2...2)[0]
        rig.link.load(track, on: .a)
        #expect(rig.link.isConfirmingReplace(track, on: .a))
        #expect(!rig.link.isConfirmingReplace(track, on: .b))
        rig.link.load(track, on: .a)
        #expect(rig.transport.messages == [.loadTrack(.a, trackID: 2)])
        #expect(rig.link.loading[.a]?.id == 2)
        #expect(rig.link.replaceRequest == nil)
    }

    @Test func confirmingADifferentTrackAsksAgain() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(1, on: .a, playing: true)
        rig.transport.clearSent()
        let tracks = page(2...3)
        rig.link.load(tracks[0], on: .a)
        rig.link.load(tracks[1], on: .a)
        #expect(rig.transport.messages.isEmpty)
        #expect(!rig.link.isConfirmingReplace(tracks[0], on: .a))
        #expect(rig.link.isConfirmingReplace(tracks[1], on: .a))
    }

    @Test func theReplaceQuestionExpires() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(1, on: .a, playing: true)
        let track = page(2...2)[0]
        rig.link.load(track, on: .a)
        rig.advance(ReplaceRequest.window / 2)
        // Without an answer to the heartbeat the link would drop, which also ends the question.
        rig.transport.serverSends(
            .pong(clientTimeUs: LinkSession.micros(rig.time), serverTimeUs: 1))
        #expect(rig.link.isConfirmingReplace(track, on: .a))
        rig.advance(ReplaceRequest.window / 2 + 0.1)
        #expect(rig.link.isLive)
        #expect(rig.link.replaceRequest == nil)
        rig.link.load(track, on: .a)
        let loads = rig.transport.messages.contains(.loadTrack(.a, trackID: 2))
        #expect(!loads)
        #expect(rig.link.isConfirmingReplace(track, on: .a))
    }

    @Test func theReplaceQuestionEndsWhenTheDeckStopsOrTheLinkDrops() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(1, on: .a, playing: true)
        let track = page(2...2)[0]
        rig.link.load(track, on: .a)
        rig.loadTrack(1, on: .a, playing: false)
        #expect(rig.link.replaceRequest == nil)

        rig.loadTrack(1, on: .a, playing: true)
        rig.link.load(track, on: .a)
        rig.transport.serverCloses()
        #expect(rig.link.replaceRequest == nil)
    }

    @Test func loadErrorsAreMatchedBySequenceNumber() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.load(page(2...2)[0], on: .b)
        let seq = try #require(rig.transport.sent.last?.seq)
        rig.transport.serverSends(.error(code: 9, refSeq: seq, message: "decode failed"))
        #expect(rig.link.loading[.b] == nil)
        #expect(rig.link.toasts.last?.text == "Deck B: decode failed")
    }

    @Test func downloadsReportProgressAndSurviveLinkLossHonestly() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.searchYouTube("strobe")
        guard case .youTubeSearch(let searchID, _, _)? = rig.transport.messages.last else {
            Issue.record("expected a search")
            return
        }
        rig.transport.serverSends(
            .youTubeResults(requestID: searchID, results: [GoldenFrames.video]))
        let video = try #require(rig.link.youTube.results.first)

        rig.link.download(video)
        rig.link.download(video)
        #expect(rig.link.downloads.count == 1)
        let id = try #require(rig.link.downloads.first?.id)
        rig.transport.serverSends(
            .downloadProgress(
                requestID: id, stage: .downloading, percent: 42, trackID: nil, message: ""))
        #expect(rig.link.downloads[0].statusText == "Downloading 42%")

        rig.transport.serverCloses()
        #expect(rig.link.downloads[0].isInterrupted)
        rig.advance(1)
        rig.finishHandshake()
        rig.link.retryDownload(rig.link.downloads[0])
        let retryID = try #require(rig.link.downloads.first?.id)
        #expect(retryID != id)
        rig.transport.serverSends(
            .downloadProgress(
                requestID: retryID, stage: .done, percent: 100, trackID: 43, message: "Strobe"))
        #expect(rig.link.downloads[0].trackID == 43)
        #expect(!rig.link.downloads[0].isActive)
    }

    @Test func waveformsAreRequestedWhenATrackLoads() {
        let rig = Rig()
        rig.goLive()
        rig.loadTrack(5, on: .a)
        let requests = rig.transport.messages.compactMap { message -> WaveformRequest? in
            if case .waveformRequest(let request) = message {
                return request
            }
            return nil
        }
        #expect(requests.map { $0.kind } == [.overview])
        #expect(requests.first?.trackID == 5)
    }

    // MARK: Headphone cue stream

    @Test func cueStreamAsksForPCMAndAcceptsARefusal() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        #expect(rig.transport.messages == [.cueStreamRequest(.pcmFallback)])
        #expect(CueStreamRequest.pcmFallback.codec == .pcmS16)
        // What the v1 desktop answers today.
        var config = GoldenFrames.cueConfig
        config.codec = .pcmS16
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(rig.link.cueMonitor == .unavailable("not yet"))
        #expect(rig.cueOutput.buffer == nil)
    }

    @Test func aCodecThisVersionDoesNotKnowIsTurnedDown() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        var config = GoldenFrames.cueConfig
        config.accepted = true
        config.codec = CueCodec(rawValue: 200)
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(rig.transport.messages.last == .cueStreamRequest(.stop))
        #expect(
            rig.link.cueMonitor
                == .unavailable("This iPad can't play the stream the desktop offered."))
    }

    @Test func acceptedCueStreamReachesTheOutputAndStops() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        let config = CueStreamConfig(
            accepted: true, streamID: 3, codec: .pcmS16, sampleRate: 48_000, channels: 2,
            bitrateKbps: 1536, framesPerPacket: 2, codecConfig: [], reason: "")
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(rig.link.cueMonitor == .playing)
        rig.transport.serverSends(
            .cueAudio(CueAudio(streamID: 3, seq: 0, ptsSamples: 0, payload: [0, 0, 0, 0])))
        #expect(rig.cueOutput.buffer?.queuedFrames == 1)

        rig.link.toggleCueMonitor()
        #expect(rig.transport.messages.last == .cueStreamRequest(.stop))
        #expect(rig.link.cueMonitor == .off)
        #expect(rig.cueOutput.buffer == nil)
    }
}
