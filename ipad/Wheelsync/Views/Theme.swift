import SwiftUI

enum Theme {
    static let background = Color(red: 0.035, green: 0.038, blue: 0.045)
    static let panel = Color(red: 0.085, green: 0.09, blue: 0.105)
    static let control = Color(red: 0.16, green: 0.17, blue: 0.195)
    static let track = Color(red: 0.05, green: 0.053, blue: 0.062)
    static let dimText = Color(white: 0.62)
    static let warning = Color(red: 1, green: 0.62, blue: 0.1)
    static let play = Color(red: 0.25, green: 0.9, blue: 0.45)

    static func accentRGBA(_ deck: DeckID) -> SIMD4<Float> {
        switch deck {
        case .a: return SIMD4<Float>(0.10, 0.78, 0.96, 1)
        case .b: return SIMD4<Float>(1.00, 0.45, 0.28, 1)
        }
    }

    static func accent(_ deck: DeckID) -> Color {
        return color(accentRGBA(deck))
    }

    static func hotCue(_ index: Int) -> Color {
        return color(CuePalette.rgba(index))
    }

    private static func color(_ rgba: SIMD4<Float>) -> Color {
        return Color(red: Double(rgba.x), green: Double(rgba.y), blue: Double(rgba.z))
    }
}

enum Format {
    /// `m:ss.t`
    static func time(_ seconds: Double) -> String {
        let tenths = Int(max(0, seconds) * 10)
        let minutes = tenths / 600
        let wholeSeconds = tenths / 10 % 60
        return String(format: "%d:%02d.%d", minutes, wholeSeconds, tenths % 10)
    }

    /// `m:ss`, or a dash when unknown.
    static func duration(seconds: Int) -> String {
        guard seconds > 0 else {
            return "–"
        }
        return String(format: "%d:%02d", seconds / 60, seconds % 60)
    }

    static func bpm(_ value: Float?) -> String {
        guard let bpm = value else {
            return "–"
        }
        return String(format: "%.1f", Double(bpm))
    }

    static func beats(_ value: Float) -> String {
        if value >= 1 {
            return String(format: "%.0f", Double(value))
        }
        return "1/\(Int((1 / max(value, 0.03125)).rounded()))"
    }
}
