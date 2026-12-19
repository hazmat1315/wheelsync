import Foundation

/// The name this iPad goes by on the desktop and on its own connection screen. Since iOS 16 the system
/// reports every iPad as just "iPad", so the user can set a name, and the model, system version and a short id tell them apart:
/// `iPad (iPad Pro 11-inch M4, iOS 26.1) #3F9A`.
enum DeviceName {
    /// What the system says about this device.
    struct Device: Equatable {
        var systemName: String
        var model: String
        var systemVersion: String
    }

    /// Longest custom name sent to the desktop.
    static let maximumLength = 40

    /// `custom` is what the user typed; the system's name is used if it is blank.
    static func compose(custom: String, device: Device, clientID: [UInt8]) -> String {
        let name = cleaned(custom)
        return compose(
            name: name.isEmpty ? device.systemName : name, model: device.model,
            systemVersion: device.systemVersion, clientID: clientID)
    }

    /// One line without surrounding spaces, cut to `maximumLength`.
    static func cleaned(_ custom: String) -> String {
        let words = custom.components(separatedBy: .whitespacesAndNewlines).filter { !$0.isEmpty }
        return String(words.joined(separator: " ").prefix(maximumLength))
    }

    static func compose(
        name: String, model: String, systemVersion: String, clientID: [UInt8]
    ) -> String {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let base = "\(trimmed.isEmpty ? "iPad" : trimmed) (\(model), iOS \(systemVersion))"
        let suffix = shortID(clientID)
        return suffix.isEmpty ? base : "\(base) #\(suffix)"
    }

    /// The first four hex digits of the per-install client id, so it never changes while a pairing
    /// lasts.
    static func shortID(_ clientID: [UInt8]) -> String {
        return Hex.string(Array(clientID.prefix(2))).uppercased()
    }

    /// Marketing name for a hardware identifier such as `iPad16,3`. Models newer than this table keep
    /// their identifier, which is still more use than "iPad".
    static func model(forIdentifier identifier: String) -> String {
        return models[identifier] ?? (identifier.isEmpty ? "iPad" : identifier)
    }

    /// `iPad16,3`, or the simulated model when running in the simulator.
    static var hardwareIdentifier: String {
        if let simulated = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] {
            return simulated
        }
        var info = utsname()
        uname(&info)
        return withUnsafeBytes(of: &info.machine) { buffer in
            String(decoding: buffer.prefix(while: { $0 != 0 }), as: UTF8.self)
        }
    }

    private static let models: [String: String] = {
        let families: [(String, [String])] = [
            ("iPad Pro 11-inch 1st gen", ["iPad8,1", "iPad8,2", "iPad8,3", "iPad8,4"]),
            ("iPad Pro 12.9-inch 3rd gen", ["iPad8,5", "iPad8,6", "iPad8,7", "iPad8,8"]),
            ("iPad Pro 11-inch 2nd gen", ["iPad8,9", "iPad8,10"]),
            ("iPad Pro 12.9-inch 4th gen", ["iPad8,11", "iPad8,12"]),
            ("iPad mini 5th gen", ["iPad11,1", "iPad11,2"]),
            ("iPad Air 3rd gen", ["iPad11,3", "iPad11,4"]),
            ("iPad 8th gen", ["iPad11,6", "iPad11,7"]),
            ("iPad 9th gen", ["iPad12,1", "iPad12,2"]),
            ("iPad Air 4th gen", ["iPad13,1", "iPad13,2"]),
            ("iPad Pro 11-inch M1", ["iPad13,4", "iPad13,5", "iPad13,6", "iPad13,7"]),
            ("iPad Pro 12.9-inch M1", ["iPad13,8", "iPad13,9", "iPad13,10", "iPad13,11"]),
            ("iPad Air M1", ["iPad13,16", "iPad13,17"]),
            ("iPad 10th gen", ["iPad13,18", "iPad13,19"]),
            ("iPad mini 6th gen", ["iPad14,1", "iPad14,2"]),
            ("iPad Pro 11-inch M2", ["iPad14,3", "iPad14,4"]),
            ("iPad Pro 12.9-inch M2", ["iPad14,5", "iPad14,6"]),
            ("iPad Air 11-inch M2", ["iPad14,8", "iPad14,9"]),
            ("iPad Air 13-inch M2", ["iPad14,10", "iPad14,11"]),
            ("iPad Air 11-inch M3", ["iPad15,3", "iPad15,4"]),
            ("iPad Air 13-inch M3", ["iPad15,5", "iPad15,6"]),
            ("iPad A16", ["iPad15,7", "iPad15,8"]),
            ("iPad mini A17 Pro", ["iPad16,1", "iPad16,2"]),
            ("iPad Pro 11-inch M4", ["iPad16,3", "iPad16,4"]),
            ("iPad Pro 13-inch M4", ["iPad16,5", "iPad16,6"]),
            ("iPad Pro 11-inch M5", ["iPad17,1", "iPad17,2"]),
            ("iPad Pro 13-inch M5", ["iPad17,3", "iPad17,4"]),
        ]
        var table: [String: String] = [:]
        for (name, identifiers) in families {
            for identifier in identifiers {
                table[identifier] = name
            }
        }
        return table
    }()
}
