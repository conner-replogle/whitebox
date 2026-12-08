// Keys, signatures and sealed boxes for protocol v2 (docs/security.md).
// Byte-for-byte compatible with crates/wb-trust; checked against its vectors.
import CryptoKit
import Foundation

public extension Data {
    /// base64url without padding.
    init?(base64URL s: String) {
        var b = s.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        if b.contains("=") { return nil }
        while b.count % 4 != 0 { b += "=" }
        self.init(base64Encoded: b)
    }

    var base64URL: String {
        base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    static func random(_ count: Int) -> Data {
        var g = SystemRandomNumberGenerator()
        return Data((0..<count).map { _ in UInt8.random(in: 0...255, using: &g) })
    }
}

public enum TrustError: Error, Equatable, LocalizedError {
    case encoding(String)
    case open
    case badSignature
    case rejected(String)
    case replay

    public var errorDescription: String? {
        switch self {
        case .encoding(let what): "Bad encoding: \(what)"
        case .open: "A message from the camera could not be decrypted."
        case .badSignature: "A message failed its signature check."
        case .rejected(let why): why
        case .replay: "A message was received twice."
        }
    }
}

public enum Trust {
    static let sealInfo = Data("whitebox.v2 sealed".utf8)
    static let bodyContext = Data("whitebox.v2 sealed-body\u{0}".utf8)
    static let hubAuthContext = "whitebox.v2 hub-auth\u{0}"
    static let safetyContext = Data("whitebox.v2 safety\u{0}".utf8)
    static let suite = HPKE.Ciphersuite.P256_SHA256_AES_GCM_256

    /// `b64u(SHA-256(sig_pub)[0..16])`.
    public static func keyID(_ sigPub: Data) -> String {
        Data(SHA256.hash(data: sigPub).prefix(16)).base64URL
    }

    /// The 8-digit code both phones show while a join waits for approval.
    public static func safetyCode(cameraSigPub: Data, deviceSigPub: Data) -> String {
        var h = SHA256()
        h.update(data: safetyContext)
        h.update(data: cameraSigPub)
        h.update(data: deviceSigPub)
        let n = h.finalize().prefix(8).reduce(UInt64(0)) { $0 << 8 | UInt64($1) } % 100_000_000
        let s = String(n)
        return String(repeating: "0", count: 8 - s.count) + s
    }

    /// `1234 5678`.
    public static func formatSafety(_ code: String) -> String {
        code.count == 8 ? "\(code.prefix(4)) \(code.suffix(4))" : code
    }

    /// ECDSA P-256 / SHA-256 over `message`, raw `r‖s`. Accepts high-S.
    public static func verify(sigPub: Data, message: Data, signature: Data) -> Bool {
        guard let key = try? P256.Signing.PublicKey(x963Representation: sigPub),
              let sig = try? P256.Signing.ECDSASignature(rawRepresentation: signature)
        else { return false }
        return key.isValidSignature(sig, for: message)
    }

    /// A public key must be an uncompressed P-256 point.
    public static func checkPoint(_ bytes: Data) throws {
        guard bytes.count == 65, bytes.first == 4, (try? P256.Signing.PublicKey(x963Representation: bytes)) != nil else {
            throw TrustError.encoding("public key")
        }
    }

    static func signedBytes(enc: Data, body: Data) -> Data {
        bodyContext + enc + body
    }

    /// Seal `body` to `kemPub`, signed by `signer`.
    public static func seal(body: Data, toKEM kemPub: Data, signer: some DeviceKeys) throws -> (enc: Data, ct: Data) {
        let pk = try P256.KeyAgreement.PublicKey(x963Representation: kemPub)
        var sender = try HPKE.Sender(recipientKey: pk, ciphersuite: suite, info: sealInfo)
        let enc = sender.encapsulatedKey
        let sig = try signer.sign(signedBytes(enc: enc, body: body))
        let ct = try sender.seal(sig + body, authenticating: Data())
        return (enc, ct)
    }

    /// Decrypt a box with `keys`; returns the unverified signature and body.
    public static func open(enc: Data, ct: Data, keys: some DeviceKeys) throws -> (signature: Data, body: Data) {
        let pt: Data
        do {
            pt = try keys.openHPKE(enc: enc, ciphertext: ct, info: sealInfo)
        } catch {
            throw TrustError.open
        }
        guard pt.count > 64 else { throw TrustError.open }
        return (Data(pt.prefix(64)), Data(pt.dropFirst(64)))
    }
}

// MARK: - Device keys

/// A device's two P-256 key pairs: ECDSA signing and HPKE key agreement.
public protocol DeviceKeys: Sendable {
    /// X9.63 uncompressed.
    var sigPub: Data { get }
    var kemPub: Data { get }
    func sign(_ message: Data) throws -> Data
    func openHPKE(enc: Data, ciphertext: Data, info: Data) throws -> Data
}

public extension DeviceKeys {
    var id: String { Trust.keyID(sigPub) }
}

/// Keys in memory (simulator, tests, vectors). Raw 32-byte scalars.
public struct SoftwareKeys: DeviceKeys {
    let sig: P256.Signing.PrivateKey
    let kem: P256.KeyAgreement.PrivateKey

    public init() {
        sig = P256.Signing.PrivateKey()
        kem = P256.KeyAgreement.PrivateKey()
    }

    public init(sigRaw: Data, kemRaw: Data) throws {
        sig = try P256.Signing.PrivateKey(rawRepresentation: sigRaw)
        kem = try P256.KeyAgreement.PrivateKey(rawRepresentation: kemRaw)
    }

    public var sigRaw: Data { sig.rawRepresentation }
    public var kemRaw: Data { kem.rawRepresentation }
    public var sigPub: Data { sig.publicKey.x963Representation }
    public var kemPub: Data { kem.publicKey.x963Representation }

    public func sign(_ message: Data) throws -> Data {
        try sig.signature(for: message).rawRepresentation
    }

    public func openHPKE(enc: Data, ciphertext: Data, info: Data) throws -> Data {
        var r = try HPKE.Recipient(privateKey: kem, ciphersuite: Trust.suite, info: info, encapsulatedKey: enc)
        return try r.open(ciphertext, authenticating: Data())
    }
}

/// Keys that never leave the Secure Enclave. `dataRepresentation` is an
/// opaque handle only this device's enclave can use.
public struct SecureEnclaveKeys: DeviceKeys, @unchecked Sendable {
    let sig: SecureEnclave.P256.Signing.PrivateKey
    let kem: SecureEnclave.P256.KeyAgreement.PrivateKey

    public static var isAvailable: Bool { SecureEnclave.isAvailable }

    public init() throws {
        sig = try SecureEnclave.P256.Signing.PrivateKey()
        kem = try SecureEnclave.P256.KeyAgreement.PrivateKey()
    }

    public init(sigData: Data, kemData: Data) throws {
        sig = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: sigData)
        kem = try SecureEnclave.P256.KeyAgreement.PrivateKey(dataRepresentation: kemData)
    }

    public var sigData: Data { sig.dataRepresentation }
    public var kemData: Data { kem.dataRepresentation }
    public var sigPub: Data { sig.publicKey.x963Representation }
    public var kemPub: Data { kem.publicKey.x963Representation }

    public func sign(_ message: Data) throws -> Data {
        try sig.signature(for: message).rawRepresentation
    }

    public func openHPKE(enc: Data, ciphertext: Data, info: Data) throws -> Data {
        var r = try HPKE.Recipient(privateKey: kem, ciphersuite: Trust.suite, info: info, encapsulatedKey: enc)
        return try r.open(ciphertext, authenticating: Data())
    }
}

// MARK: - Hub auth

public enum HubAuth {
    /// What a token is for (`p`): the WebSocket, TURN credentials, or E2E cloud storage.
    public enum Purpose: String, Sendable { case ws, ice, cloud }

    private struct Payload: Encodable {
        let d: String, t: UInt64, c: String, p: String, n: String
    }

    /// `b64u({"d":id,"t":ms,"c":camera,"p":purpose,"n":nonce}) "." b64u(sig)`
    /// (see wb-trust hubauth.rs). Good for one request to one camera's
    /// endpoint: the hub refuses a nonce it has seen.
    public static func token(keys: some DeviceKeys, camera: String, purpose: Purpose,
                             nowMs: UInt64 = UInt64(Date().timeIntervalSince1970 * 1000)) throws -> String {
        let p = Payload(d: keys.id, t: nowMs, c: camera, p: purpose.rawValue, n: Data.random(12).base64URL)
        let payload = try JSONEncoder().encode(p).base64URL
        let sig = try keys.sign(Data((Trust.hubAuthContext + payload).utf8))
        return "\(payload).\(sig.base64URL)"
    }
}

// MARK: - Replay

/// The last nonces seen from a camera.
public struct ReplayCache: Sendable {
    private var order: [String] = []
    private var seen: Set<String> = []
    private let limit: Int

    public init(limit: Int = 512) {
        self.limit = limit
    }

    /// False when `nonce` was seen before.
    public mutating func insert(_ nonce: String) -> Bool {
        guard seen.insert(nonce).inserted else { return false }
        order.append(nonce)
        if order.count > limit {
            seen.remove(order.removeFirst())
        }
        return true
    }
}
