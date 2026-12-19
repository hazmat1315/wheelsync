import Foundation
import Testing

@testable import Wheelsync

struct ControlEchoTests {
    @Test func touchedControlsIgnoreTheServer() {
        var echo = ControlEcho()
        echo.begin(.crossfader, value: 0)
        echo.change(.crossfader, value: 0.5, now: 1)
        #expect(echo.localValue(.crossfader, now: 500) == 0.5)
        #expect(!echo.hasExpired(now: 500))
    }

    @Test func serverWinsThreeHundredMillisecondsAfterRelease() {
        var echo = ControlEcho()
        echo.begin(.fader(.a), value: 1)
        echo.change(.fader(.a), value: 0.2, now: 1)
        echo.end(.fader(.a), now: 2)
        #expect(echo.localValue(.fader(.a), now: 2.29) == 0.2)
        #expect(echo.localValue(.fader(.a), now: 2.31) == nil)
        #expect(echo.hasExpired(now: 2.31))
        echo.expire(now: 2.31)
        #expect(!echo.hasExpired(now: 2.31))
    }

    @Test func otherControlsFollowTheServerMeanwhile() {
        var echo = ControlEcho()
        echo.begin(.eq(.a, .low), value: -26)
        #expect(echo.localValue(.eq(.b, .low), now: 1) == nil)
        #expect(echo.localValue(.eq(.a, .mid), now: 1) == nil)
    }

    @Test func buttonsHoldForTheReleaseTimeOnly() {
        var echo = ControlEcho()
        echo.change(.headphoneCue(.b), value: 1, now: 5)
        #expect(echo.localValue(.headphoneCue(.b), now: 5.2) == 1)
        #expect(echo.localValue(.headphoneCue(.b), now: 5.4) == nil)
    }

    @Test func regrabbingDuringTheHoldStartsANewTouch() {
        var echo = ControlEcho()
        echo.begin(.crossfader, value: 0.1)
        echo.end(.crossfader, now: 1)
        echo.begin(.crossfader, value: 0.1)
        #expect(echo.localValue(.crossfader, now: 9) == 0.1)
    }

    @Test func valuesAreClampedToTheDocumentedRange() {
        #expect(ControlID.trim(.a).clamp(40) == 12)
        #expect(ControlID.eq(.a, .low).clamp(-99) == -26)
        #expect(ControlID.fader(.a).clamp(.nan) == 1)
        #expect(ControlID.crossfader.clamp(-2) == -1)
    }

    @Test func controlsReadServerStateAndBuildMatchingMessages() {
        var mixer = MixerState()
        mixer.channels[1].eqDb = [1, 2, 3]
        mixer.channels[1].cue = true
        var decks = [DeckState(deck: .a), DeckState(deck: .b)]
        decks[1].pitchPosition = 0.25
        #expect(ControlID.eq(.b, .mid).value(mixer: mixer, decks: decks) == 2)
        #expect(ControlID.headphoneCue(.b).value(mixer: mixer, decks: decks) == 1)
        #expect(ControlID.pitch(.b).value(mixer: mixer, decks: decks) == 0.25)
        #expect(
            ControlID.pitch(.b).message(value: 0.5, pitchRangePct: 16)
                == .pitch(.b, position: 0.5, rangePct: 16))
        #expect(
            ControlID.headphoneCue(.a).message(value: 1, pitchRangePct: 0)
                == .headphoneCue(.a, enabled: true))
    }

    @Test func pitchRangeChangesKeepTheTempo() {
        let ratio = PitchMath.ratio(position: 0.5, rangePct: 8)
        let position = PitchMath.position(forRatio: ratio, rangePct: 16)
        #expect(abs(position - 0.25) < 1e-5)
        #expect(PitchMath.position(forRatio: 1.5, rangePct: 8) == 1)
        #expect(PitchMath.position(forRatio: 1.5, rangePct: 0) == 0)
    }
}
