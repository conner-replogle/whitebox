// Keychain storage for this device's keys and its paired cameras. Items are
// `WhenUnlockedThisDeviceOnly`: never backed up, never synced, unreadable
// while the phone is locked.
import Foundation
import Security

public enum Keychain {
    static let service = "sh.whitebox.app"

    public static func read(_ account: String) -> Data? {
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecUseDataProtectionKeychain as String: true,
        ]
        var out: CFTypeRef?
        return SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess ? out as? Data : nil
    }

    public static func write(_ data: Data, _ account: String) throws {
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecUseDataProtectionKeychain as String: true,
        ]
        let attrs: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = SecItemUpdate(q as CFDictionary, attrs as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(q.merging(attrs) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }

    public static func delete(_ account: String) {
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecUseDataProtectionKeychain as String: true,
        ]
        SecItemDelete(q as CFDictionary)
    }
}

public struct KeychainError: Error, LocalizedError {
    public let status: OSStatus
    public var errorDescription: String? {
        "Keychain error \(status): \(SecCopyErrorMessageString(status, nil) as String? ?? "unknown")"
    }
}

/// This device's identity: Secure Enclave keys when the hardware has one,
/// otherwise (simulator) software keys kept in the keychain.
public enum IdentityStore {
    struct Stored: Codable {
        var kind: String
        var sig: Data
        var kem: Data
    }

    public static func loadOrCreate() throws -> any DeviceKeys {
        if let data = Keychain.read("identity"), let s = try? JSONDecoder().decode(Stored.self, from: data) {
            switch s.kind {
            case "se": return try SecureEnclaveKeys(sigData: s.sig, kemData: s.kem)
            default: return try SoftwareKeys(sigRaw: s.sig, kemRaw: s.kem)
            }
        }
        let stored: Stored
        let keys: any DeviceKeys
        if SecureEnclaveKeys.isAvailable, let se = try? SecureEnclaveKeys() {
            keys = se
            stored = Stored(kind: "se", sig: se.sigData, kem: se.kemData)
        } else {
            let sw = SoftwareKeys()
            keys = sw
            stored = Stored(kind: "software", sig: sw.sigRaw, kem: sw.kemRaw)
        }
        try Keychain.write(try JSONEncoder().encode(stored), "identity")
        return keys
    }

    /// Whether the keys live in the Secure Enclave.
    public static var isHardwareBacked: Bool {
        guard let data = Keychain.read("identity"), let s = try? JSONDecoder().decode(Stored.self, from: data) else { return false }
        return s.kind == "se"
    }
}

/// A camera this device is paired with.
public struct PairedCamera: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var server: URL
    public var camera: CameraInfo
    public var role: DeviceRole
    public var pairedAt: Date
    public var id: String { camera.id }

    public init(server: URL, camera: CameraInfo, role: DeviceRole, pairedAt: Date = Date()) {
        (self.server, self.camera, self.role, self.pairedAt) = (server, camera, role, pairedAt)
    }
}

public enum CameraStore {
    public static func load() -> [PairedCamera] {
        guard let data = Keychain.read("cameras") else { return [] }
        return (try? JSONDecoder().decode([PairedCamera].self, from: data)) ?? []
    }

    public static func save(_ cameras: [PairedCamera]) throws {
        try Keychain.write(try JSONEncoder().encode(cameras), "cameras")
    }
}
