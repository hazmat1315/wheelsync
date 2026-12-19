import Foundation

/// Where to find a desktop on the LAN.
enum DesktopAddress: Equatable, Hashable {
    case bonjour(name: String, type: String, domain: String)
    case hostPort(host: String, port: UInt16)

    var display: String {
        switch self {
        case .bonjour(let name, _, _):
            return name
        case .hostPort(let host, let port):
            return host.contains(":") ? "[\(host)]:\(port)" : "\(host):\(port)"
        }
    }

    /// Parses what a user types: `192.168.1.20`, `studio.local:47290`, `[fe80::1]:47290`,
    /// optionally with `ws://` in front and a path behind. The port defaults to 47290.
    static func parse(_ input: String) -> DesktopAddress? {
        var text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.lowercased().hasPrefix("ws://") {
            text = String(text.dropFirst(5))
        }
        if let slash = text.firstIndex(of: "/") {
            text = String(text[text.startIndex..<slash])
        }
        guard !text.isEmpty, !text.contains(where: { $0.isWhitespace }) else {
            return nil
        }

        var host = text
        var portText: String?
        if text.hasPrefix("[") {
            guard let close = text.firstIndex(of: "]") else {
                return nil
            }
            host = String(text[text.index(after: text.startIndex)..<close])
            let rest = text[text.index(after: close)...]
            if !rest.isEmpty {
                guard rest.hasPrefix(":") else {
                    return nil
                }
                portText = String(rest.dropFirst())
            }
        } else {
            let parts = text.split(separator: ":", omittingEmptySubsequences: false)
            if parts.count == 2 {
                host = String(parts[0])
                portText = String(parts[1])
            }
            // More than one colon without brackets is a bare IPv6 address.
        }
        guard !host.isEmpty else {
            return nil
        }
        guard let portString = portText else {
            return .hostPort(host: host, port: LinkProtocol.defaultPort)
        }
        guard let port = UInt16(portString), port > 0 else {
            return nil
        }
        return .hostPort(host: host, port: port)
    }
}

/// A desktop found by mDNS (PROTOCOL.md §2).
struct DiscoveredDesktop: Equatable, Identifiable {
    /// Server UUID from TXT `id`, or the instance name when the record is missing.
    var id: String
    var serverID: String?
    var name: String
    var appVersion: String?
    var address: DesktopAddress
    var isCompatible: Bool

    init(instanceName: String, type: String, domain: String, txt: [String: String]) {
        let uuid = DiscoveredDesktop.normalizedID(txt["id"])
        serverID = uuid
        id = uuid ?? instanceName
        if let advertised = txt["name"], !advertised.isEmpty {
            name = advertised
        } else {
            name = instanceName
        }
        appVersion = txt["app"]
        address = .bonjour(name: instanceName, type: type, domain: domain)
        isCompatible = DiscoveredDesktop.versionsOverlap(pv: txt["pv"], pmin: txt["pmin"])
    }

    /// Missing or unreadable versions are given the benefit of the doubt: the handshake decides.
    static func versionsOverlap(pv: String?, pmin: String?) -> Bool {
        if let text = pv, let highest = UInt16(text), highest < LinkProtocol.minVersion {
            return false
        }
        if let text = pmin, let lowest = UInt16(text), lowest > LinkProtocol.version {
            return false
        }
        return true
    }

    private static func normalizedID(_ text: String?) -> String? {
        guard let value = text?.lowercased(), value.count == 32, Hex.bytes(value) != nil else {
            return nil
        }
        return value
    }
}
