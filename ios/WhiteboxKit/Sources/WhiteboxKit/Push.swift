// Push alerts (docs/security.md, "Push alerts"). The phone makes a 32-byte
// key per camera and gives it to the camera sealed; the camera seals each
// alert's note with it, and the relay hands Apple only that ciphertext. The
// notification service extension opens it with the key, from a keychain item
// both share (readable after first unlock, so alerts open on a locked phone).
import CryptoKit
import Foundation
import Security

public enum PushBox {
    static func aad(_ camera: String) -> Data { Data("whitebox.v2 push\u{0}\(camera)".utf8) }

    /// Open a note the camera with key id `camera` sealed with `key`.
    public static func open(key: Data, camera: String, payload: String) throws -> PushNote {
        guard key.count == 32, let b = Data(base64URL: payload), b.count > 12 + 16 else { throw TrustError.open }
        let pt: Data
        do {
            let box = try AES.GCM.SealedBox(nonce: AES.GCM.Nonce(data: b.prefix(12)), ciphertext: b.dropFirst(12).dropLast(16), tag: b.suffix(16))
            pt = try AES.GCM.open(box, using: SymmetricKey(data: key), authenticating: aad(camera))
        } catch {
            throw TrustError.open
        }
        let note = try JSONDecoder().decode(PushNote.self, from: pt)
        guard note.camera == camera else { throw TrustError.rejected("push note names another camera") }
        return note
    }

    /// A presence report for the camera with this push key: whether this
    /// phone (`device`, its key id) is home, at `ts` (ms). Sent with
    /// `POST /api/presence`; needs no Secure Enclave key, so it works while
    /// the phone is locked.
    public static func sealPresence(key: Data, device: String, home: Bool, ts: UInt64, nonce: Data = Data.random(12)) throws -> String {
        let presenceKey = HKDF<SHA256>.deriveKey(inputKeyMaterial: SymmetricKey(data: key), info: Data("whitebox.v2 presence".utf8), outputByteCount: 32)
        let body = Data(#"{"home":\#(home),"ts":\#(ts)}"#.utf8)
        let box = try AES.GCM.seal(body, using: presenceKey, nonce: AES.GCM.Nonce(data: nonce), authenticating: Data("whitebox.v2 presence\u{0}\(device)".utf8))
        return (Data(box.nonce) + box.ciphertext + box.tag).base64URL
    }

    /// Seal `note` (the camera's side; for tests).
    public static func seal(key: Data, camera: String, note: Data, nonce: Data = Data.random(12)) throws -> String {
        let box = try AES.GCM.seal(note, using: SymmetricKey(data: key), nonce: AES.GCM.Nonce(data: nonce), authenticating: aad(camera))
        return (Data(box.nonce) + box.ciphertext + box.tag).base64URL
    }
}

/// An alert's picture (docs/security.md, "Push alerts"): the relay keeps it
/// sealed with a key only the alerted phones' notes carry, and the AAD ties it
/// to that one alert (camera, picture id, time).
public enum AlertImage {
    public static let padded = 40 * 1024
    public static let blobSize = 12 + padded + 16

    static func aad(camera: String, id: String, atMs: UInt64) -> Data {
        Data("whitebox.v2 alert-image\u{0}\(camera)\u{0}\(id)\u{0}\(atMs)".utf8)
    }

    /// The JPEG in `blob`, if it is the picture of the alert `note` from `camera`.
    public static func open(_ ref: AlertImageRef, camera: String, atMs: UInt64, blob: Data) throws -> Data {
        guard blob.count == blobSize, let key = Data(base64URL: ref.key), key.count == 32 else { throw TrustError.open }
        let pt: Data
        do {
            let box = try AES.GCM.SealedBox(nonce: AES.GCM.Nonce(data: blob.prefix(12)), ciphertext: blob.dropFirst(12).dropLast(16), tag: blob.suffix(16))
            pt = try AES.GCM.open(box, using: SymmetricKey(data: key), authenticating: aad(camera: camera, id: ref.id, atMs: atMs))
        } catch {
            throw TrustError.open
        }
        let b = [UInt8](pt)
        let len = Int(b[0]) | Int(b[1]) << 8 | Int(b[2]) << 16 | Int(b[3]) << 24
        guard len <= b.count - 4 else { throw TrustError.open }
        return Data(b[4..<(4 + len)])
    }

    /// Fetch and open it (`GET /api/alert-image`). The id is the only thing
    /// asked for: no Secure Enclave key, so it works on a locked phone.
    public static func fetch(_ ref: AlertImageRef, relay: PushRelay, camera: String, atMs: UInt64) async throws -> Data {
        var c = URLComponents(url: relay.server.appending(path: "api/alert-image"), resolvingAgainstBaseURL: false)!
        c.queryItems = [URLQueryItem(name: "camera", value: relay.hubID), URLQueryItem(name: "id", value: ref.id)]
        var r = URLRequest(url: c.url!)
        r.timeoutInterval = 10
        r.cachePolicy = .reloadIgnoringLocalCacheData
        let (data, resp) = try await URLSession.shared.data(for: r)
        guard (resp as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.badServerResponse) }
        return try open(ref, camera: camera, atMs: atMs, blob: data)
    }
}

/// Where a camera's relay is, for the notification extension (it can't read
/// the app's settings): in a keychain item shared with it. No secrets.
public struct PushRelay: Codable, Sendable, Equatable {
    public var server: URL
    public var hubID: String

    public init(server: URL, hubID: String) {
        self.server = server
        self.hubID = hubID
    }
}

public enum PushRelays {
    static func query() -> [String: Any] {
        var q = PushKeys.query()
        q[kSecAttrAccount as String] = "push-relays"
        return q
    }

    /// By camera key id.
    public static func all() -> [String: PushRelay] {
        var q = query()
        q[kSecReturnData as String] = true
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { return [:] }
        return (try? JSONDecoder().decode([String: PushRelay].self, from: data)) ?? [:]
    }

    public static func set(_ relays: [String: PushRelay]) {
        guard relays != all(), let data = try? JSONEncoder().encode(relays) else { return }
        let attrs: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        if SecItemUpdate(query() as CFDictionary, attrs as CFDictionary) == errSecItemNotFound {
            SecItemAdd(query().merging(attrs) { $1 } as CFDictionary, nil)
        }
    }
}

/// This phone's push keys, one per camera (by camera key id), in a keychain
/// item shared with the notification extension.
public enum PushKeys {
    static let account = "push-keys"

    /// The shared keychain access group (`WBKeychainGroup` in Info.plist:
    /// `$(AppIdentifierPrefix)sh.whitebox.shared`); nil in tests.
    static var group: String? {
        guard let g = Bundle.main.object(forInfoDictionaryKey: "WBKeychainGroup") as? String, !g.isEmpty, !g.hasPrefix("$(") else { return nil }
        return g
    }

    static func query() -> [String: Any] {
        var q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Keychain.service,
            kSecAttrAccount as String: account,
            kSecUseDataProtectionKeychain as String: true,
        ]
        if let group { q[kSecAttrAccessGroup as String] = group }
        return q
    }

    public static func all() -> [String: Data] {
        var q = query()
        q[kSecReturnData as String] = true
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data,
              let dict = try? JSONDecoder().decode([String: String].self, from: data) else { return [:] }
        return dict.compactMapValues { Data(base64URL: $0) }
    }

    public static func key(camera: String) -> Data? { all()[camera] }

    /// This camera's key, made on first use.
    public static func keyOrCreate(camera: String) throws -> Data {
        var keys = all()
        if let k = keys[camera] { return k }
        let k = Data.random(32)
        keys[camera] = k
        try save(keys)
        return k
    }

    public static func remove(camera: String) {
        var keys = all()
        guard keys.removeValue(forKey: camera) != nil else { return }
        try? save(keys)
    }

    static func save(_ keys: [String: Data]) throws {
        let data = try JSONEncoder().encode(keys.mapValues(\.base64URL))
        let attrs: [String: Any] = [
            kSecValueData as String: data,
            // The extension runs while the phone is locked.
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        var status = SecItemUpdate(query() as CFDictionary, attrs as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query().merging(attrs) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }
}
