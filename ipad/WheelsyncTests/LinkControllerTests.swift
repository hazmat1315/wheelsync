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

    /// Answers the last library request, as the desktop does.
    private func answer(_ rig: Rig, _ tracks: [TrackSummary], offset: UInt32 = 0, total: Int) throws {
        let id = try #require(requestID(rig))
        rig.transport.serverSends(
            .libraryResults(requestID: id, total: UInt32(total), offset: offset, tracks: tracks))
    }

    /// Time passes on a healthy link.
    private func wait(_ rig: Rig, _ seconds: Double) {
        rig.transport.serverSends(
            .pong(clientTimeUs: LinkSession.micros(rig.time), serverTimeUs: 1))
        rig.advance(seconds)
    }

    private func queries(_ rig: Rig) -> [UInt32] {
        return rig.transport.messages.compactMap { message in
            if case .libraryQuery(_, _, let offset, _) = message {
                return offset
            }
            return nil
        }
    }

    @Test func bpmAndKeyAppearWhenTheDesktopHasAnalysedATrack() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.setLibraryVisible(true)
        rig.link.searchLibrary("a")
        var tracks = page(1...3)
        tracks[0].key = MusicalKey(wire: 14)
        tracks[1].bpm = nil
        tracks[2].key = MusicalKey(wire: 14)
        try answer(rig, tracks, total: 3)
        rig.transport.clearSent()

        wait(rig, 1)
        #expect(queries(rig).isEmpty)
        wait(rig, 1.1)
        // Only the rows from the unfinished one on; no spinner and no page reset.
        let id = try #require(requestID(rig))
        #expect(
            rig.transport.messages.contains(
                .libraryQuery(requestID: id, query: "a", offset: 1, limit: 100)))
        #expect(!rig.link.library.isLoading)

        tracks[1].bpm = 128
        tracks[1].key = MusicalKey(wire: 3)
        // A track that isn't listed yet doesn't push the others around.
        try answer(rig, [tracks[1], tracks[2]] + page(9...9), offset: 1, total: 4)
        #expect(rig.link.library.tracks == tracks)
        #expect(rig.link.library.total == 3)

        // Everything is known now.
        rig.transport.clearSent()
        for _ in 0..<20 {
            wait(rig, 1)
        }
        #expect(queries(rig).isEmpty)
    }

    @Test func libraryChecksSlowDownAndStopWhenTheListIsHidden() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.searchLibrary("")
        let tracks = page(1...1)
        try answer(rig, tracks, total: 1)
        rig.transport.clearSent()
        wait(rig, 2.5)
        #expect(queries(rig).isEmpty)

        rig.link.setLibraryVisible(true)
        var times: [Int] = []
        for second in 0..<40 {
            rig.transport.clearSent()
            wait(rig, 1)
            if !queries(rig).isEmpty {
                times.append(second)
                try answer(rig, tracks, total: 1)
            }
        }
        // This track has no key and never will: 2, 4, 8, then every 10 seconds.
        #expect(times == [0, 2, 6, 14, 24, 34])

        rig.link.setLibraryVisible(false)
        rig.transport.clearSent()
        for _ in 0..<15 {
            wait(rig, 1)
        }
        #expect(queries(rig).isEmpty)
        #expect(rig.link.isLive)
    }

    @Test func longListsAreCheckedPageByPageAndErrorsStayQuiet() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.setLibraryVisible(true)
        rig.link.searchLibrary("")
        try answer(rig, page(1...100), total: 150)
        rig.link.loadMoreLibrary()
        try answer(rig, page(101...150), offset: 100, total: 150)
        rig.transport.clearSent()
        wait(rig, 2)
        let polls = rig.transport.sent.filter { frame in
            if case .libraryQuery = frame.message {
                return true
            }
            return false
        }
        let seq = try #require(polls.last?.seq)
        rig.transport.serverSends(.error(code: 14, refSeq: seq, message: "database is locked"))
        #expect(rig.link.library.error == nil)
        #expect(rig.link.toasts.isEmpty)
        wait(rig, 2)
        #expect(queries(rig) == [100, 0])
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

    // MARK: Who is in control

    private func goViewing(_ rig: Rig, controller: String = "Booth") {
        rig.goLive()
        rig.transport.serverSends(.controlRole(.viewer, controller: controller))
        rig.transport.clearSent()
    }

    @Test func viewersCannotChangeAnything() {
        let rig = Rig()
        goViewing(rig)
        rig.loadTrack(5, on: .a)
        rig.transport.clearSent()
        #expect(rig.link.controlRole == .viewer(controller: "Booth"))
        #expect(rig.link.isViewer)
        #expect(rig.link.isLive)
        #expect(!rig.link.canControl)

        let link = rig.link
        link.beginEdit(.crossfader)
        link.edit(.crossfader, 1)
        link.endEdit(.crossfader)
        link.toggleHeadphoneCue(.a)
        link.setPitchRange(.a, 16)
        link.setCrossfaderCurve(.sharp)
        link.togglePlay(.a)
        link.cuePressed(.a)
        link.cueReleased(.a)
        link.jumpToStart(.a)
        link.seek(.a, to: 10)
        link.hotCue(.a, 0, .set)
        link.loop(.a, .autoBeat, beats: 4)
        link.toggleSync(.a)
        link.toggleFX(.a, .echo)
        link.setFX(.a, .echo, amount: 1)
        let input = JogInput(link: link, deck: .a)
        input.began(id: 1, x: 50, y: 0, radius: 100)
        input.moved(id: 1, x: 0, y: 50)
        input.ended(id: 1)
        link.load(page(2...2)[0], on: .b)
        link.download(GoldenFrames.video)
        #expect(rig.transport.messages.isEmpty)
        #expect(link.value(.crossfader) == 0)
        #expect(link.playheadPosition(.a) == 60)
        #expect(link.loading.isEmpty)
        #expect(link.downloads.isEmpty)
    }

    @Test func viewersStillBrowseAndSeeTheDecks() {
        let rig = Rig()
        goViewing(rig)
        rig.link.searchLibrary("a")
        #expect(requestID(rig) != nil)
        rig.loadTrack(5, on: .a, playing: true)
        #expect(rig.link.decks[0].playing)
        var server = MixerState()
        server.crossfader = -1
        rig.transport.serverSends(.mixerState(server))
        #expect(rig.link.value(.crossfader) == -1)
    }

    @Test func takingControlWaitsForTheDesktopsAnswer() {
        let rig = Rig()
        goViewing(rig)
        rig.link.takeControl()
        #expect(rig.transport.messages == [.takeControl])
        #expect(!rig.link.canControl)
        rig.transport.serverSends(.controlRole(.active, controller: "Test iPad"))
        #expect(rig.link.controlRole == .active)
        rig.link.togglePlay(.a)
        #expect(rig.transport.messages.last == .transport(.a, .togglePlay))

        // Nothing to take any more.
        rig.transport.clearSent()
        rig.link.takeControl()
        #expect(rig.transport.messages.isEmpty)
    }

    @Test func losingControlLetsGoOfEverything() {
        let rig = Rig()
        rig.goLive()
        rig.transport.serverSends(.controlRole(.active, controller: "Test iPad"))
        rig.loadTrack(5, on: .a, playing: true)
        rig.link.toggleCueMonitor()
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        rig.link.beginEdit(.crossfader)
        rig.link.edit(.crossfader, 0.5)
        let input = JogInput(link: rig.link, deck: .a)
        input.began(id: 1, x: 50, y: 0, radius: 100)
        rig.transport.clearSent()

        rig.transport.serverSends(.controlRole(.viewer, controller: "Booth"))
        #expect(rig.link.value(.crossfader) == 0)
        #expect(!rig.link.platters[0].isHeld)
        #expect(rig.link.cueMonitor == .off)
        #expect(cueRequests(rig) == [.stop])

        // The finger is still down, and the last movement crosses with the handover.
        rig.transport.clearSent()
        input.moved(id: 1, x: 0, y: 50)
        input.ended(id: 1)
        rig.link.edit(.crossfader, 0.6)
        #expect(rig.transport.messages.isEmpty)
        rig.transport.serverSends(.error(code: 15, refSeq: 99, message: "only viewing"))
        #expect(rig.link.toasts.isEmpty)
    }

    @Test func theRoleIsAskedAfreshOnEveryConnection() {
        let rig = Rig()
        goViewing(rig, controller: "")
        #expect(rig.link.controlRole == .viewer(controller: nil))
        rig.transport.serverCloses()
        #expect(!rig.link.isViewer)
        #expect(!rig.link.canControl)
        rig.advance(1)
        rig.finishHandshake()
        // A desktop from before roles never sends one: everybody may control.
        #expect(rig.link.controlRole == .unannounced)
        #expect(rig.link.canControl)
    }

    // MARK: Headphone cue stream

    /// As from a desktop that predates `request_id`.
    private static var refusal: CueStreamConfig {
        var config = GoldenFrames.cueConfig
        config.requestID = 0
        return config
    }

    /// The requests so far, without their numbers.
    private func cueRequests(_ rig: Rig) -> [CueStreamRequest] {
        return rig.transport.messages.compactMap { message in
            guard case .cueStreamRequest(var request) = message else {
                return nil
            }
            request.requestID = 0
            return request
        }
    }

    private func cueRequestIDs(_ rig: Rig) -> [UInt32] {
        return rig.transport.messages.compactMap { message in
            if case .cueStreamRequest(let request) = message {
                return request.requestID
            }
            return nil
        }
    }

    private static let pcmStream = CueStreamConfig(
        accepted: true, streamID: 3, codec: .pcmS16, sampleRate: 48_000, channels: 2,
        bitrateKbps: 1536, framesPerPacket: 2, codecConfig: [], reason: "")

    /// Off and on again before the desktop has answered "off". That answer says `accepted = false`,
    /// which used to be shown as "Not available".
    @Test(arguments: [true, false])
    func theAnswerToOffIsNotTakenForTheAnswerToOn(_ desktopNumbersAnswers: Bool) throws {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        #expect(rig.link.cueMonitor == .playing)
        rig.link.toggleCueMonitor()
        rig.link.toggleCueMonitor()
        #expect(rig.link.cueMonitor == .requesting)

        let ids = cueRequestIDs(rig)
        #expect(ids.count == 3)
        #expect(Set(ids).count == 3)
        var stopped = Self.refusal
        stopped.reason = "cue stream stopped"
        var started = Self.pcmStream
        started.streamID = 4
        if desktopNumbersAnswers {
            stopped.requestID = ids[1]
            started.requestID = ids[2]
        }
        rig.transport.serverSends(.cueStreamConfig(stopped))
        #expect(rig.link.cueMonitor == .requesting)
        rig.transport.serverSends(.cueStreamConfig(started))
        #expect(rig.link.cueMonitor == .playing)
        #expect(rig.cueOutput.buffer != nil)
    }

    /// On, off, on: the desktop accepts the first "on", but that stream is already on its way out.
    @Test func overtakenAnswersAreIgnoredWhateverTheySay() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        rig.link.toggleCueMonitor()
        rig.link.toggleCueMonitor()
        var first = Self.pcmStream
        first.requestID = cueRequestIDs(rig)[0]
        rig.transport.serverSends(.cueStreamConfig(first))
        #expect(rig.link.cueMonitor == .requesting)
        #expect(rig.cueOutput.buffer == nil)
    }

    @Test func aStreamTheDesktopEndsIsReported() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        var config = Self.pcmStream
        config.requestID = cueRequestIDs(rig)[0]
        rig.transport.serverSends(.cueStreamConfig(config))
        config.accepted = false
        config.reason = "engine stopped"
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(rig.link.cueMonitor == .unavailable("engine stopped"))
    }

    @Test func cueStreamAsksForOpusAndAcceptsARefusal() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        #expect(cueRequests(rig) == [.opus])
        // How a desktop turns a stream down.
        rig.transport.serverSends(.cueStreamConfig(Self.refusal))
        #expect(rig.link.cueMonitor == .unavailable("not yet"))
        #expect(rig.cueOutput.buffer == nil)
    }

    @Test func desktopsFromBeforeOpusAreAskedForPCM() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        let seq = try #require(rig.transport.sent.last?.seq)
        rig.transport.serverSends(.error(code: 1, refSeq: seq, message: "invalid CueCodec"))
        #expect(cueRequests(rig).last == .pcmFallback)
        #expect(rig.link.cueMonitor == .requesting)
        #expect(rig.link.toasts.isEmpty)

        let retry = try #require(rig.transport.sent.last?.seq)
        rig.transport.serverSends(.error(code: 1, refSeq: retry, message: "no"))
        #expect(rig.link.cueMonitor == .unavailable("no"))
    }

    @Test func opusThatDoesNotPlayFallsBackToPCM() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        var config = Self.refusal
        config.accepted = true
        config.streamID = 3
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(rig.link.cueMonitor == .playing)
        for seq in 0..<10 {
            rig.transport.serverSends(
                .cueAudio(CueAudio(streamID: 3, seq: UInt32(seq), ptsSamples: 0, payload: [])))
        }
        #expect(cueRequests(rig).last == .pcmFallback)
        #expect(rig.link.cueMonitor == .requesting)
        #expect(rig.cueOutput.buffer == nil)
    }

    @Test func aCodecThisVersionDoesNotKnowIsTurnedDown() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        var config = Self.refusal
        config.accepted = true
        config.codec = CueCodec(rawValue: 200)
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(cueRequests(rig).last == .pcmFallback)
        rig.transport.serverSends(.cueStreamConfig(config))
        #expect(cueRequests(rig).last == .stop)
        #expect(
            rig.link.cueMonitor
                == .unavailable("This iPad can't play the stream the desktop offered."))
    }

    @Test func acceptedCueStreamReachesTheOutputAndStops() throws {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        #expect(rig.link.cueMonitor == .playing)
        rig.transport.serverSends(
            .cueAudio(CueAudio(streamID: 3, seq: 0, ptsSamples: 0, payload: [0, 0, 0, 0])))
        #expect(rig.cueOutput.buffer?.queuedFrames == 1)

        rig.link.toggleCueMonitor()
        #expect(cueRequests(rig).last == .stop)
        #expect(rig.link.cueMonitor == .off)
        #expect(rig.cueOutput.buffer == nil)
    }

    // MARK: Channel headphone buttons (bug session M)

    private func mixer(cued decks: Set<DeckID>) -> LinkMessage {
        var state = MixerState()
        for deck in decks {
            state.channels[deck.index].cue = true
        }
        return .mixerState(state)
    }

    private func headphoneCues(_ rig: Rig) -> [LinkMessage] {
        return rig.transport.messages.filter { message in
            if case .headphoneCue = message {
                return true
            }
            return false
        }
    }

    /// The owner's report: the channel button cued the deck on the desktop, but nothing played on
    /// the iPad until a second button ("iPad phones") was also found and tapped.
    @Test func cueingADeckStartsTheHeadphoneStream() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.b)
        #expect(headphoneCues(rig) == [.headphoneCue(.b, enabled: true)])
        #expect(cueRequests(rig) == [.opus])
        #expect(rig.link.cueMonitor == .requesting)
        #expect(rig.link.cueStatus(.b) == .requesting)
        #expect(rig.link.cueStatus(.a) == .off)

        rig.transport.serverSends(mixer(cued: [.b]))
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        #expect(rig.link.cueMonitor == .playing)
        #expect(rig.cueOutput.buffer != nil)
        #expect(rig.link.cueStatus(.b) == .streaming)
        #expect(rig.link.toasts.isEmpty)

        // Un-cueing the last channel stops the stream it started.
        rig.advance(0.5)
        rig.link.toggleHeadphoneCue(.b)
        #expect(headphoneCues(rig).last == .headphoneCue(.b, enabled: false))
        #expect(cueRequests(rig).last == .stop)
        #expect(rig.link.cueMonitor == .off)
        #expect(rig.cueOutput.buffer == nil)
    }

    @Test func theStreamStaysWhileAnotherChannelIsCued() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.link.toggleHeadphoneCue(.b)
        #expect(cueRequests(rig) == [.opus], "one stream for both")
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        rig.transport.serverSends(mixer(cued: [.a, .b]))
        rig.advance(0.5)
        rig.link.toggleHeadphoneCue(.a)
        #expect(cueRequests(rig) == [.opus])
        #expect(rig.link.cueMonitor == .playing)
    }

    @Test func aStreamStartedWithItsOwnButtonOutlivesTheChannelButtons() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        rig.link.toggleHeadphoneCue(.a)
        rig.transport.serverSends(mixer(cued: [.a]))
        rig.advance(0.5)
        rig.link.toggleHeadphoneCue(.a)
        #expect(cueRequests(rig) == [.opus])
        #expect(rig.link.cueMonitor == .playing)
    }

    @Test func aDeclineShowsOnTheChannelAndAsAToastAndCanBeRetried() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.transport.serverSends(mixer(cued: [.a]))
        rig.transport.serverSends(.cueStreamConfig(Self.refusal))
        #expect(rig.link.cueMonitor == .unavailable("not yet"))
        #expect(rig.link.cueStatus(.a) == .unavailable("not yet"))
        #expect(rig.link.cueStatus(.a).isWarning)
        #expect(rig.link.toasts.last?.text == "Headphone cue: not yet")
        #expect(rig.link.toasts.last?.isWarning == true)

        // Not a dead end: the monitor button asks again.
        rig.link.toggleCueMonitor()
        #expect(cueRequests(rig) == [.opus, .opus])
        #expect(rig.link.cueMonitor == .requesting)
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        #expect(rig.link.cueStatus(.a) == .streaming)
    }

    @Test func cueingAgainAfterAFailureRetries() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.transport.serverSends(mixer(cued: [.a]))
        rig.transport.serverSends(.cueStreamConfig(Self.refusal))
        rig.advance(0.5)
        rig.link.toggleHeadphoneCue(.a)
        #expect(headphoneCues(rig).last == .headphoneCue(.a, enabled: false))
        #expect(rig.link.cueMonitor == .off)
        rig.transport.serverSends(mixer(cued: []))
        rig.advance(0.5)
        rig.link.toggleHeadphoneCue(.a)
        #expect(cueRequests(rig) == [.opus, .stop, .opus])
        #expect(rig.link.cueMonitor == .requesting)
    }

    @Test func anUnansweredRequestIsReportedWithinTwoSeconds() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.advance(1)
        #expect(rig.link.cueMonitor == .requesting)
        rig.advance(1.1)
        #expect(rig.link.cueMonitor == .unavailable("The desktop didn't answer."))
        #expect(cueRequests(rig).last == .stop)
        #expect(rig.link.toasts.contains { $0.text.contains("didn't answer") })
    }

    @Test func aStreamThatGoesQuietIsFlaggedUntilAudioReturns() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.transport.serverSends(mixer(cued: [.a]))
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        rig.advance(0.6)
        #expect(!rig.link.cueStalled)
        rig.advance(0.6)
        #expect(rig.link.cueStalled)
        #expect(rig.link.cueStatus(.a) == .stalled)
        rig.transport.serverSends(
            .cueAudio(CueAudio(streamID: 3, seq: 0, ptsSamples: 0, payload: [0, 0, 0, 0])))
        #expect(!rig.link.cueStalled)
        #expect(rig.link.cueStatus(.a) == .streaming)
        // Another stream's packets don't count.
        rig.advance(1.2)
        rig.transport.serverSends(
            .cueAudio(CueAudio(streamID: 9, seq: 0, ptsSamples: 0, payload: [0, 0, 0, 0])))
        #expect(rig.link.cueStalled)
    }

    @Test func withoutHeadphonesTheChannelSaysSo() {
        let rig = Rig()
        rig.cueOutput.hasHeadphones = false
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        #expect(rig.link.toasts.last?.text == "Plug headphones into the iPad to hear the cue.")
        rig.transport.serverSends(mixer(cued: [.a]))
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        #expect(rig.link.cueStatus(.a) == .noHeadphones)

        // Wired or Bluetooth, plugging them in is noticed.
        rig.cueOutput.hasHeadphones = true
        rig.cueOutput.onRouteChange?()
        #expect(rig.link.cueStatus(.a) == .streaming)
        rig.cueOutput.hasHeadphones = false
        rig.cueOutput.onRouteChange?()
        #expect(rig.link.cueStatus(.a) == .noHeadphones)
    }

    @Test func aDeckCuedElsewhereSaysThisIPadIsNotListening() {
        let rig = Rig()
        rig.goLive()
        rig.transport.serverSends(mixer(cued: [.b]))
        #expect(rig.link.cueStatus(.b) == .notMonitored)
        #expect(rig.link.cueStatus(.a) == .off)
    }

    @Test func playbackThatCannotStartSaysWhy() {
        let rig = Rig()
        rig.cueOutput.startError = CueDecoderError.unsupportedFormat("audio session")
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        // Opus was asked for first, so PCM is tried before giving up.
        #expect(cueRequests(rig).last == .pcmFallback)
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        var reason = ""
        if case .unavailable(let text) = rig.link.cueMonitor {
            reason = text
        }
        #expect(reason.hasPrefix("This iPad can't play the stream the desktop offered. ("))
        #expect(rig.link.toasts.contains { $0.text.contains("can't play") })
    }

    @Test func theChannelButtonIsNeverSilentWhenItCannotWork() {
        let rig = Rig()
        rig.link.toggleHeadphoneCue(.a)
        #expect(rig.link.toasts.last?.text == "Headphone cue: not connected to the desktop.")
        goViewing(rig)
        rig.link.toggleHeadphoneCue(.a)
        #expect(rig.transport.messages.isEmpty)
        #expect(rig.link.toasts.last?.text == "Viewing only: take control to cue a deck.")
    }

    @Test func theStreamComesBackAfterALinkDrop() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleHeadphoneCue(.a)
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        #expect(rig.link.cueMonitor == .playing)
        rig.transport.serverCloses()
        #expect(rig.link.cueMonitor == .off)
        #expect(rig.cueOutput.buffer == nil)
        rig.advance(1)
        rig.finishHandshake()
        #expect(cueRequests(rig) == [.opus])
        #expect(rig.link.cueMonitor == .requesting)
    }

    @Test func aDeliberateDisconnectDoesNotResumeTheStream() {
        let rig = Rig()
        rig.goLive()
        rig.link.toggleCueMonitor()
        rig.transport.serverSends(.cueStreamConfig(Self.pcmStream))
        rig.link.disconnect()
        rig.link.connect(to: Rig.desktop())
        rig.finishHandshake()
        #expect(cueRequests(rig).isEmpty)
        #expect(rig.link.cueMonitor == .off)
    }
}
