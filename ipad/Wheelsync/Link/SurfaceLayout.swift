import Foundation

/// How the DJ screen divides its height. While browsing, the library sheet takes the waveforms' place
/// and grows downwards only as far as the decks and the mixer allow: they are never covered.
struct SurfaceLayout: Equatable {
    static let topBarHeight: CGFloat = 38
    static let bannerHeight: CGFloat = 40
    static let spacing: CGFloat = 6
    static let padding: CGFloat = 6

    /// Below this a list is useless, so the decks and mixer switch to their compact form instead.
    static let comfortableSheetHeight: CGFloat = 260

    /// Waveform height, the same whether or not the sheet is covering them.
    let waveformHeight: CGFloat
    /// Height of the area the waveforms and the library sheet share.
    let topHeight: CGFloat
    /// Height left for the decks and the mixer.
    let controlsHeight: CGFloat
    /// Compact decks drop the loop and FX rows; the compact landscape mixer sets its volume faders
    /// beside the knobs. Transport, pitch, jog, hot cues and every mixer control stay.
    let isCompact: Bool

    init(size: CGSize, isBrowsing: Bool, showsBanner: Bool) {
        let isLandscape = size.width > size.height
        var available =
            size.height - 2 * SurfaceLayout.padding - SurfaceLayout.topBarHeight
            - 2 * SurfaceLayout.spacing
        if showsBanner {
            available -= SurfaceLayout.bannerHeight + SurfaceLayout.spacing
        }
        available = max(available, 0)
        // The two stacked waveforms get ~22 % of the height, but only from room the full
        // (non-compact) decks and mixer don't need; never less than the old 16 % band.
        let baseline = min(max(size.height * 0.16, 100), 190)
        let spare = available - SurfaceLayout.controlsMinimum(isLandscape, compact: false)
        let waveforms = max(baseline, min(min(max(size.height * 0.22, 120), 280), spare))

        var top = waveforms
        var compact = false
        if isBrowsing {
            let beside = available - SurfaceLayout.controlsMinimum(isLandscape, compact: false)
            if beside >= SurfaceLayout.comfortableSheetHeight {
                top = beside
            } else {
                compact = true
                // In a window too small for everything the controls win, not the list.
                top = max(
                    available - SurfaceLayout.controlsMinimum(isLandscape, compact: true),
                    waveforms)
            }
        }
        waveformHeight = waveforms
        topHeight = top
        controlsHeight = max(available - top, 0)
        isCompact = compact
    }

    /// Height the decks and mixer need. `SurfaceFitTests` measures the real views against these.
    static func controlsMinimum(_ isLandscape: Bool, compact: Bool) -> CGFloat {
        if isLandscape {
            return compact ? 356 : 500
        }
        return deckMinimum(compact: compact) + spacing + portraitMixerHeight
    }

    static let portraitMixerHeight: CGFloat = 290

    static func deckMinimum(compact: Bool) -> CGFloat {
        return compact ? 352 : 454
    }

    /// Whether letting go of the grab handle closes the sheet. Distances are downwards, in points.
    static func shouldDismiss(
        dragged: CGFloat, predicted: CGFloat, sheetHeight: CGFloat
    ) -> Bool {
        return dragged > sheetHeight * 0.3 || (dragged > 0 && predicted > sheetHeight * 0.6)
    }
}
