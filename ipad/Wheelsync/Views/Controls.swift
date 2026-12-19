import SwiftUI

/// Acts on touch-down, not on lift like `Button`: pads and transport have to feel instant.
/// The release callback always fires, including when the system cancels the touch.
struct PressPad<Label: View>: View {
    let name: String
    var onPress: @MainActor () -> Void
    var onRelease: @MainActor () -> Void = {}
    @ViewBuilder var label: (Bool) -> Label

    @GestureState private var isTouching = false
    @State private var isDown = false

    var body: some View {
        label(isDown)
            .contentShape(Rectangle())
            .gesture(press)
            .onChange(of: isTouching) { _, touching in
                if !touching {
                    release()
                }
            }
            .onDisappear {
                release()
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(name)
            .accessibilityAddTraits(.isButton)
            .accessibilityAction {
                onPress()
                onRelease()
            }
    }

    private var press: some Gesture {
        return DragGesture(minimumDistance: 0)
            .updating($isTouching) { _, state, _ in
                state = true
            }
            .onChanged { _ in
                if !isDown {
                    isDown = true
                    onPress()
                }
            }
    }

    private func release() {
        if isDown {
            isDown = false
            onRelease()
        }
    }
}

/// Standard look for a pad: lit when `isOn`, brighter while pressed.
struct PadFace: View {
    let text: String
    var symbol: String?
    var tint: Color = .white
    var isOn = false
    var isPressed = false

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 6)
                .fill(isOn ? tint : Theme.control)
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(tint.opacity(isOn ? 0 : 0.45), lineWidth: 1)
            content
                .foregroundStyle(isOn ? Color.black : tint)
        }
        .brightness(isPressed ? 0.18 : 0)
        .scaleEffect(isPressed ? 0.97 : 1)
    }

    @ViewBuilder
    private var content: some View {
        if let symbol = symbol {
            Image(systemName: symbol)
                .font(.system(size: 17, weight: .bold))
        } else {
            Text(text)
                .font(.system(size: 12, weight: .bold))
                .lineLimit(1)
                .minimumScaleFactor(0.6)
                .padding(.horizontal, 2)
        }
    }
}

/// Dragging for any `ControlID`, relative to where the finger lands, with local echo.
struct ControlDrag: ViewModifier {
    let id: ControlID
    /// Points of travel for the control's full range.
    let travel: CGFloat
    let isVertical: Bool
    /// True when dragging down (or left) increases the value.
    var isReversed = false

    @EnvironmentObject private var link: LinkController
    @GestureState private var isTouching = false
    @State private var startValue: Float? = nil

    func body(content: Content) -> some View {
        content
            .contentShape(Rectangle())
            .gesture(drag)
            .simultaneousGesture(
                TapGesture(count: 2).onEnded {
                    link.resetControl(id)
                }
            )
            .onChange(of: isTouching) { _, touching in
                if !touching {
                    finish()
                }
            }
            .onDisappear {
                finish()
            }
            .accessibilityElement(children: .ignore)
            .accessibilityAdjustableAction { direction in
                adjust(direction)
            }
    }

    private var drag: some Gesture {
        return DragGesture(minimumDistance: 0)
            .updating($isTouching) { _, state, _ in
                state = true
            }
            .onChanged { gesture in
                changed(gesture.translation)
            }
    }

    private func changed(_ translation: CGSize) {
        let start: Float
        if let existing = startValue {
            start = existing
        } else {
            start = link.value(id)
            startValue = start
            link.beginEdit(id)
        }
        // Screen y grows downwards; "up" should increase the value.
        var movement = isVertical ? -translation.height : translation.width
        if isReversed {
            movement = -movement
        }
        guard movement != 0 else {
            return
        }
        let span = id.range.upperBound - id.range.lowerBound
        link.edit(id, start + Float(movement / max(travel, 1)) * span)
    }

    private func finish() {
        if startValue != nil {
            startValue = nil
            link.endEdit(id)
        }
    }

    private func adjust(_ direction: AccessibilityAdjustmentDirection) {
        let step = (id.range.upperBound - id.range.lowerBound) / 20
        switch direction {
        case .increment:
            link.edit(id, link.value(id) + step)
        case .decrement:
            link.edit(id, link.value(id) - step)
        @unknown default:
            break
        }
    }
}

struct Knob: View {
    let id: ControlID
    let label: String
    var tint: Color = .white
    var size: CGFloat = 40

    @EnvironmentObject private var link: LinkController

    private static let sweep = 0.75

    private func fraction(_ value: Float) -> Double {
        let range = id.range
        return Double((value - range.lowerBound) / (range.upperBound - range.lowerBound))
    }

    var body: some View {
        let position = fraction(link.value(id))
        let rest = fraction(id.defaultValue)
        // Unipolar knobs (headphone mix, master) fill from the left stop.
        let origin = id.range.lowerBound < 0 ? rest : 0
        return VStack(spacing: 2) {
            ZStack {
                arc(from: 0, to: 1, color: Theme.track)
                arc(from: min(origin, position), to: max(origin, position), color: tint)
                Circle()
                    .fill(Theme.control)
                    .padding(6)
                pointer(position)
            }
            .frame(width: size, height: size)
            Text(label)
                .font(.system(size: 9, weight: .semibold))
                .foregroundStyle(Theme.dimText)
                .lineLimit(1)
        }
        .modifier(ControlDrag(id: id, travel: 180, isVertical: true))
        .accessibilityLabel(label)
        .accessibilityValue("\(Int(position * 100)) percent")
    }

    private func arc(from start: Double, to end: Double, color: Color) -> some View {
        return Circle()
            .trim(from: start * Knob.sweep, to: end * Knob.sweep)
            .stroke(color, style: StrokeStyle(lineWidth: 4, lineCap: .butt))
            .rotationEffect(.degrees(135))
            .padding(2)
    }

    private func pointer(_ position: Double) -> some View {
        return Capsule()
            .fill(Color.white)
            .frame(width: 2.5, height: size * 0.24)
            .offset(y: -size * 0.2)
            .rotationEffect(.degrees(-135 + 270 * position))
    }
}

/// Vertical fader: channel volume, or pitch (`isReversed`: down = faster, as on real decks).
struct VerticalFader: View {
    let id: ControlID
    let label: String
    var tint: Color = .white
    var isReversed = false
    var showsCentre = false

    @EnvironmentObject private var link: LinkController

    private static let capHeight: CGFloat = 30

    var body: some View {
        GeometryReader { geometry in
            fader(geometry.size)
        }
        .accessibilityLabel(label)
    }

    private func fader(_ size: CGSize) -> some View {
        let range = id.range
        let span = range.upperBound - range.lowerBound
        let raw = CGFloat((link.value(id) - range.lowerBound) / span)
        let fromTop = isReversed ? raw : 1 - raw
        let travel = max(size.height - VerticalFader.capHeight, 1)
        return ZStack(alignment: .top) {
            Capsule()
                .fill(Theme.track)
                .frame(width: 6)
                .frame(maxHeight: .infinity)
            if showsCentre {
                Rectangle()
                    .fill(Theme.dimText)
                    .frame(width: size.width * 0.8, height: 1)
                    .offset(y: size.height / 2)
            }
            cap
                .offset(y: fromTop * travel)
        }
        .frame(width: size.width, height: size.height)
        .modifier(
            ControlDrag(id: id, travel: travel, isVertical: true, isReversed: isReversed))
    }

    private var cap: some View {
        return RoundedRectangle(cornerRadius: 5)
            .fill(Color(white: 0.3))
            .overlay(Rectangle().fill(tint).frame(height: 3))
            .frame(height: VerticalFader.capHeight)
            .frame(maxWidth: 46)
    }
}

struct CrossfaderView: View {
    @EnvironmentObject private var link: LinkController

    private static let capWidth: CGFloat = 40

    var body: some View {
        GeometryReader { geometry in
            fader(geometry.size)
        }
        .accessibilityLabel("Crossfader")
    }

    private func fader(_ size: CGSize) -> some View {
        let raw = CGFloat((link.value(.crossfader) + 1) / 2)
        let travel = max(size.width - CrossfaderView.capWidth, 1)
        return ZStack(alignment: .leading) {
            Capsule()
                .fill(Theme.track)
                .frame(height: 6)
            Rectangle()
                .fill(Theme.dimText)
                .frame(width: 1, height: size.height * 0.6)
                .offset(x: size.width / 2)
            RoundedRectangle(cornerRadius: 5)
                .fill(Color(white: 0.32))
                .overlay(Rectangle().fill(Color.white).frame(width: 3))
                .frame(width: CrossfaderView.capWidth)
                .offset(x: raw * travel)
        }
        .frame(width: size.width, height: size.height)
        .modifier(ControlDrag(id: .crossfader, travel: travel, isVertical: false))
    }
}

/// Peak meter with ballistics; redraws itself instead of publishing 30 Hz state.
struct MeterView: View {
    let level: @MainActor () -> Double

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30.0)) { _ in
            bar(MeterBallistics.meterFraction(level()))
        }
        .frame(width: 6)
        .accessibilityHidden(true)
    }

    private func bar(_ fraction: Double) -> some View {
        return GeometryReader { geometry in
            ZStack(alignment: .bottom) {
                Capsule().fill(Theme.track)
                Capsule()
                    .fill(color(fraction))
                    .frame(height: geometry.size.height * fraction)
            }
        }
    }

    private func color(_ fraction: Double) -> Color {
        if fraction > 0.97 {
            return .red
        }
        return fraction > 0.85 ? Theme.warning : Theme.play
    }
}
