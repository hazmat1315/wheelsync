import SwiftUI
import Testing
import UIKit

@testable import Wheelsync

struct SurfaceLayoutTests {
    /// Full-screen sizes less the home indicator strip: mini, 11-inch and 13-inch.
    private static let landscape = [
        CGSize(width: 1133, height: 724), CGSize(width: 1180, height: 800),
        CGSize(width: 1376, height: 1012),
    ]
    private static let screens =
        landscape + landscape.map { CGSize(width: $0.height + 20, height: $0.width - 44) }

    @Test(arguments: SurfaceLayoutTests.screens, [false, true])
    func decksAndMixerKeepTheirSpaceWhileBrowsing(_ size: CGSize, _ showsBanner: Bool) {
        let layout = SurfaceLayout(size: size, isBrowsing: true, showsBanner: showsBanner)
        let needed = SurfaceLayout.controlsMinimum(
            size.width > size.height, compact: layout.isCompact)
        #expect(layout.controlsHeight >= needed)
        #expect(layout.topHeight >= layout.waveformHeight)
        // Handle, search row and at least three tracks.
        #expect(layout.topHeight >= 220)
    }

    @Test(arguments: SurfaceLayoutTests.screens)
    func closingTheLibraryRestoresTheFullLayout(_ size: CGSize) {
        let layout = SurfaceLayout(size: size, isBrowsing: false, showsBanner: false)
        #expect(!layout.isCompact)
        #expect(layout.topHeight == layout.waveformHeight)
        #expect(
            layout.controlsHeight
                >= SurfaceLayout.controlsMinimum(size.width > size.height, compact: false))
    }

    @Test func largeScreensKeepLoopsAndFXWhileBrowsing() {
        let large = SurfaceLayout(
            size: CGSize(width: 1376, height: 1012), isBrowsing: true, showsBanner: false)
        let mini = SurfaceLayout(
            size: CGSize(width: 1133, height: 724), isBrowsing: true, showsBanner: false)
        #expect(!large.isCompact)
        #expect(mini.isCompact)
    }

    @Test func tinyWindowsNeverGoNegative() {
        let layout = SurfaceLayout(
            size: CGSize(width: 400, height: 60), isBrowsing: true, showsBanner: true)
        #expect(layout.controlsHeight == 0)
        #expect(layout.topHeight >= 0)
    }

    @Test func theSheetClosesOnALongDragOrAFlick() {
        func closes(_ dragged: CGFloat, _ predicted: CGFloat) -> Bool {
            return SurfaceLayout.shouldDismiss(
                dragged: dragged, predicted: predicted, sheetHeight: 300)
        }
        #expect(closes(100, 100))
        #expect(closes(30, 250))
        #expect(!closes(30, 60))
        #expect(!closes(-80, -200))
        #expect(!closes(-5, 250))
    }
}

/// `SurfaceLayout` budgets heights as constants. These measure the real views, so a row added to a
/// deck can't quietly push the crossfader off the screen.
@MainActor
struct SurfaceFitTests {
    /// Kept for the whole run: a Metal view may still draw after its test has finished.
    private static let rig = Rig()

    private func minimumHeight(isLandscape: Bool, isCompact: Bool) -> CGFloat {
        let width: CGFloat = isLandscape ? 1121 : 732
        let view = SurfaceControls(isLandscape: isLandscape, isCompact: isCompact)
            .environmentObject(SurfaceFitTests.rig.link)
        let host = UIHostingController(rootView: view)
        host.safeAreaRegions = []
        return host.sizeThatFits(in: CGSize(width: width, height: 1)).height
    }

    @Test(arguments: [true, false], [true, false])
    func controlsFitTheirBudget(_ isLandscape: Bool, _ isCompact: Bool) {
        let height = minimumHeight(isLandscape: isLandscape, isCompact: isCompact)
        #expect(height > 300)
        #expect(height <= SurfaceLayout.controlsMinimum(isLandscape, compact: isCompact))
    }
}
