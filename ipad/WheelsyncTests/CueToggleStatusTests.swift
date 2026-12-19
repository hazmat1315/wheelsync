import Testing

@testable import Wheelsync

/// The channel headphone button's caption (bug session M).
struct CueToggleStatusTests {
    private func status(
        cued: Bool = true, _ monitor: CueMonitorState, phones: Bool = true, stalled: Bool = false
    ) -> CueToggleStatus {
        return CueToggleStatus(
            isCued: cued, monitor: monitor, hasHeadphones: phones, isStalled: stalled)
    }

    @Test func anUncuedChannelIsOffWhateverTheStream() {
        for monitor in [CueMonitorState.off, .requesting, .playing, .unavailable("x")] {
            #expect(status(cued: false, monitor) == .off)
        }
        #expect(!CueToggleStatus.off.isCued)
        #expect(!CueToggleStatus.off.isWarning)
    }

    @Test func aCuedChannelSaysWhetherItReachesTheHeadphones() {
        #expect(status(.requesting) == .requesting)
        #expect(status(.playing) == .streaming)
        #expect(status(.playing, phones: false) == .noHeadphones)
        #expect(status(.playing, stalled: true) == .stalled)
        #expect(status(.playing, phones: false, stalled: true) == .stalled)
        #expect(status(.off) == .notMonitored)
        #expect(status(.unavailable("engine busy")) == .unavailable("engine busy"))
    }

    @Test func problemsAreWarningsWithTheirReason() {
        #expect(!CueToggleStatus.streaming.isWarning)
        #expect(!CueToggleStatus.requesting.isWarning)
        for problem in [
            CueToggleStatus.noHeadphones, .stalled, .notMonitored, .unavailable("engine busy"),
        ] {
            #expect(problem.isWarning)
            #expect(problem.isCued)
            #expect(!problem.label.isEmpty)
        }
        #expect(CueToggleStatus.unavailable("engine busy").detail.contains("engine busy"))
        #expect(CueToggleStatus.noHeadphones.label == "Plug in phones")
    }
}
