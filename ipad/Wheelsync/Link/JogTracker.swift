import Foundation

/// Touch tracking for one jog wheel (PROTOCOL.md §7.2).
///
/// Touches on the platter scratch (JogTouch is held while any platter touch is down). Touches on the
/// outer ring bend the tempo while playing, or search while paused. Movement is accumulated and
/// handed out once per display frame by `takeDelta()`.
struct JogTracker {
    enum Zone: Equatable {
        case platter
        case ring
    }

    struct Delta: Equatable {
        var mode: JogMode
        var revs: Double
    }

    /// Platter radius as a fraction of the whole wheel; everything outside it is the ring.
    static let platterFraction = 0.8
    /// Ring touches may start slightly outside the drawn wheel.
    static let outerTolerance = 1.12
    /// Too close to the spindle the angle is meaningless.
    static let deadZoneFraction = 0.08

    private struct Touch {
        var id: Int
        var zone: Zone
        /// Last usable angle in radians, nil while inside the dead zone.
        var angle: Double?
    }

    private var touches: [Touch] = []
    private var scratchRevs: Double = 0
    private var bendRevs: Double = 0

    /// Wheel radius in points.
    var radius: Double = 1

    var isPlatterTouched: Bool {
        return touches.contains { $0.zone == .platter }
    }

    var isTouched: Bool {
        return !touches.isEmpty
    }

    static func zone(distanceFraction: Double) -> Zone? {
        if distanceFraction <= platterFraction {
            return .platter
        }
        return distanceFraction <= outerTolerance ? .ring : nil
    }

    /// Coordinates are relative to the wheel centre, y pointing down (UIKit), so increasing angle is
    /// clockwise, which is forward. Returns false when the touch is outside the wheel.
    mutating func began(id: Int, x: Double, y: Double) -> Bool {
        let fraction = distanceFraction(x, y)
        guard let zone = JogTracker.zone(distanceFraction: fraction) else {
            return false
        }
        touches.append(Touch(id: id, zone: zone, angle: usableAngle(x, y)))
        return true
    }

    mutating func moved(id: Int, x: Double, y: Double) {
        guard let index = touches.firstIndex(where: { $0.id == id }) else {
            return
        }
        let newAngle = usableAngle(x, y)
        let oldAngle = touches[index].angle
        touches[index].angle = newAngle
        guard let new = newAngle, let old = oldAngle, drives(index) else {
            return
        }
        let revs = JogTracker.shortestTurn(from: old, to: new)
        if touches[index].zone == .platter {
            scratchRevs += revs
        } else {
            bendRevs += revs
        }
    }

    mutating func ended(id: Int) {
        touches.removeAll { $0.id == id }
    }

    mutating func cancelAll() {
        touches.removeAll()
        scratchRevs = 0
        bendRevs = 0
    }

    /// Movement since the last call, or nil when there was none (zero deltas are never sent).
    /// Platter movement wins over ring movement when a frame contains both.
    mutating func takeDelta() -> Delta? {
        defer {
            scratchRevs = 0
            bendRevs = 0
        }
        if scratchRevs != 0 {
            return Delta(mode: .scratch, revs: scratchRevs)
        }
        if bendRevs != 0 {
            return Delta(mode: .bend, revs: bendRevs)
        }
        return nil
    }

    /// Signed shortest rotation between two angles, in revolutions (−0.5 … 0.5).
    static func shortestTurn(from old: Double, to new: Double) -> Double {
        var difference = new - old
        if difference > Double.pi {
            difference -= 2 * Double.pi
        } else if difference < -Double.pi {
            difference += 2 * Double.pi
        }
        return difference / (2 * Double.pi)
    }

    /// Only one finger drives the rotation, so two fingers don't double the speed. A platter touch
    /// takes priority over ring touches; otherwise the oldest touch drives.
    private func drives(_ index: Int) -> Bool {
        if let platter = touches.firstIndex(where: { $0.zone == .platter }) {
            return platter == index
        }
        return index == 0
    }

    private func distanceFraction(_ x: Double, _ y: Double) -> Double {
        return (x * x + y * y).squareRoot() / max(radius, 1)
    }

    private func usableAngle(_ x: Double, _ y: Double) -> Double? {
        guard distanceFraction(x, y) >= JogTracker.deadZoneFraction else {
            return nil
        }
        return atan2(y, x)
    }
}
