import Foundation
import Security

/// Persistent identity and pairings (faked in tests).
@MainActor
protocol PairingStore: AnyObject {
    /// Random UUID created once per install (PROTOCOL.md §5.1).
    var clientID: [UInt8] { get }
    /// The desktop to reconnect to at launch.
    var lastServerID: String? { get set }
    /// Addresses the user typed, most recent first.
    var typedAddresses: [String] { get set }
    /// The name the user gave this iPad, as typed. Empty means none.
    var customDeviceName: String { get set }
    func token(forServer serverID: String) -> String?
    func setToken(_ token: String?, forServer serverID: String)
    /// Which desktop answered at a typed address last time.
    func serverID(forAddress address: String) -> String?
    func setServerID(_ serverID: String, forAddress address: String)
}

/// Pairing tokens live in the Keychain; everything that isn't secret lives in UserDefaults.
@MainActor
final class SystemPairingStore: PairingStore {
    private enum Key {
        static let clientID = "clientID"
        static let lastServer = "lastServerID"
        static let typed = "typedAddresses"
        static let serverByAddress = "serverIDByAddress"
        static let deviceName = "customDeviceName"
    }

    private static let service = "au.henry.wheelsync.pairing"

    private let defaults: UserDefaults
    let clientID: [UInt8]

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        if let text = defaults.string(forKey: Key.clientID), let bytes = Hex.bytes(text),
            bytes.count == 16
        {
            clientID = bytes
        } else {
            let uuid = UUID().uuid
            let bytes: [UInt8] = [
                uuid.0, uuid.1, uuid.2, uuid.3, uuid.4, uuid.5, uuid.6, uuid.7,
                uuid.8, uuid.9, uuid.10, uuid.11, uuid.12, uuid.13, uuid.14, uuid.15,
            ]
            defaults.set(Hex.string(bytes), forKey: Key.clientID)
            clientID = bytes
        }
    }

    var lastServerID: String? {
        get { return defaults.string(forKey: Key.lastServer) }
        set { defaults.set(newValue, forKey: Key.lastServer) }
    }

    var typedAddresses: [String] {
        get { return defaults.stringArray(forKey: Key.typed) ?? [] }
        set { defaults.set(newValue, forKey: Key.typed) }
    }

    var customDeviceName: String {
        get { return defaults.string(forKey: Key.deviceName) ?? "" }
        set { defaults.set(newValue, forKey: Key.deviceName) }
    }

    func serverID(forAddress address: String) -> String? {
        return defaults.dictionary(forKey: Key.serverByAddress)?[address] as? String
    }

    func setServerID(_ serverID: String, forAddress address: String) {
        var map = defaults.dictionary(forKey: Key.serverByAddress) ?? [:]
        map[address] = serverID
        defaults.set(map, forKey: Key.serverByAddress)
    }

    func token(forServer serverID: String) -> String? {
        var query = baseQuery(serverID)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess, let data = item as? Data else {
            return nil
        }
        return String(data: data, encoding: .utf8)
    }

    func setToken(_ token: String?, forServer serverID: String) {
        let query = baseQuery(serverID)
        SecItemDelete(query as CFDictionary)
        guard let text = token else {
            return
        }
        var item = query
        item[kSecValueData as String] = Data(text.utf8)
        item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemAdd(item as CFDictionary, nil)
    }

    private func baseQuery(_ serverID: String) -> [String: Any] {
        return [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: SystemPairingStore.service,
            kSecAttrAccount as String: serverID,
        ]
    }
}
