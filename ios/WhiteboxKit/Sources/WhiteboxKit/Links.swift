// whitebox://join links (an owner's invite) carry the camera's public keys:
// the trust anchor that keeps the hub from substituting its own. Setup codes
// go the other way: the phone shows one to the camera's lens
// (docs/security.md).
import CryptoKit
import Foundation

public struct WhiteboxLink: Sendable, Equatable, Hashable {
    public enum Kind: String, Sendable { case join }

    public var kind: Kind
    /// The hub's https origin.
    public var server: URL
    public var hubID: String
    public var name: String
    public var sigPub: Data
    public var kemPub: Data
    public var secret: String
    /// Join links: the owner device that made the invite.
    public var invitedBy: String?

    public init(kind: Kind, server: URL, hubID: String, name: String, sigPub: Data, kemPub: Data, secret: String, invitedBy: String? = nil) {
        (self.kind, self.server, self.hubID, self.name) = (kind, server, hubID, name)
        (self.sigPub, self.kemPub, self.secret, self.invitedBy) = (sigPub, kemPub, secret, invitedBy)
    }

    /// The camera as this link describes it.
    public var camera: CameraInfo {
        CameraInfo(id: Trust.keyID(sigPub), hubID: hubID, name: name, sigPub: sigPub.base64URL, kemPub: kemPub.base64URL)
    }

    public init?(string: String) {
        guard let url = URL(string: string.trimmingCharacters(in: .whitespacesAndNewlines)) else { return nil }
        self.init(url: url)
    }

    public init?(url: URL) {
        guard url.scheme == "whitebox", let kind = Kind(rawValue: url.host() ?? ""),
              let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems
        else { return nil }
        func q(_ k: String) -> String? { items.first { $0.name == k }?.value.flatMap { $0.isEmpty ? nil : $0 } }
        guard q("v") == "2",
              let hub = q("hub"), let server = URL(string: hub), server.scheme == "https", // tokens must never travel in the clear
              let cam = q("cam"),
              let sig = q("sig").flatMap(Data.init(base64URL:)), (try? Trust.checkPoint(sig)) != nil,
              let kem = q("kem").flatMap(Data.init(base64URL:)), (try? Trust.checkPoint(kem)) != nil,
              let secret = q("s"), Data(base64URL: secret)?.count == 16
        else { return nil }
        self.init(kind: kind, server: server, hubID: cam, name: q("name") ?? "Camera", sigPub: sig, kemPub: kem, secret: secret, invitedBy: q("by"))
    }

    public var url: URL {
        var c = URLComponents()
        c.scheme = "whitebox"
        c.host = kind.rawValue
        c.queryItems = [
            URLQueryItem(name: "v", value: "2"),
            URLQueryItem(name: "hub", value: server.absoluteString),
            URLQueryItem(name: "cam", value: hubID),
            URLQueryItem(name: "name", value: name),
            URLQueryItem(name: "sig", value: sigPub.base64URL),
            URLQueryItem(name: "kem", value: kemPub.base64URL),
            URLQueryItem(name: "s", value: secret),
        ] + (invitedBy.map { [URLQueryItem(name: "by", value: $0)] } ?? [])
        // URLComponents leaves "+" alone in queries; encode it so names survive.
        c.percentEncodedQuery = c.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        return c.url!
    }
}

/// A sealed conversation with one camera whose keys are pinned.
public struct CameraChannel: Sendable {
    public let keys: any DeviceKeys
    public let camera: CameraInfo
    let cameraSig: Data
    let cameraKem: Data

    public init(keys: any DeviceKeys, camera: CameraInfo) throws {
        guard let sig = Data(base64URL: camera.sigPub), let kem = Data(base64URL: camera.kemPub) else {
            throw TrustError.encoding("camera keys")
        }
        try Trust.checkPoint(sig)
        try Trust.checkPoint(kem)
        guard Trust.keyID(sig) == camera.id else { throw TrustError.rejected("camera id does not match its key") }
        (self.keys, self.camera, cameraSig, cameraKem) = (keys, camera, sig, kem)
    }

    /// A hub frame carrying `msg`, sealed to the camera and signed by us.
    public func seal(_ msg: SealedMsg, now: Date = Date()) throws -> HubFrame {
        let body = SealedBody(from: keys.id, to: camera.id, ts: UInt64(now.timeIntervalSince1970 * 1000), n: Data.random(16).base64URL, msg: msg)
        let bytes = try Wire.encoder.encode(body)
        let (enc, ct) = try Trust.seal(body: bytes, toKEM: cameraKem, signer: keys)
        return HubFrame(.sealed(enc: enc.base64URL, ct: ct.base64URL), to: camera.hubID)
    }

    /// Open and verify a sealed box from the camera.
    public func open(enc: String, ct: String) throws -> SealedBody {
        guard let e = Data(base64URL: enc), let c = Data(base64URL: ct) else { throw TrustError.encoding("sealed box") }
        let (sig, body) = try Trust.open(enc: e, ct: c, keys: keys)
        guard Trust.verify(sigPub: cameraSig, message: Trust.signedBytes(enc: e, body: body), signature: sig) else {
            throw TrustError.badSignature
        }
        let parsed = try JSONDecoder().decode(SealedBody.self, from: body)
        guard parsed.from == camera.id else { throw TrustError.rejected("message from another camera") }
        guard parsed.to == keys.id else { throw TrustError.rejected("message for another device") }
        return parsed
    }
}

/// The code a phone shows the camera's lens to set it up (format and
/// derivations in crates/wb-trust setup.rs): `WB2:<secret>[:<ssid>:<password>]`.
/// Small on purpose (QR version 3–5) so the camera's fixed-focus lens reads
/// it from a phone held close. The camera answers with a hello sealed with a
/// key derived from the secret, at a rendezvous derived from it.
public struct SetupCode: Sendable, Equatable {
    /// 16 random bytes, b64u.
    public var secret: String
    public var wifi: Wifi?

    public struct Wifi: Sendable, Equatable {
        public var ssid: String
        public var password: String
        public init(ssid: String, password: String) { (self.ssid, self.password) = (ssid, password) }

        /// Same rule as the camera (wb-trust `setup::wifi_ok`): it refuses
        /// anything else. A name may not contain control characters, `"` or
        /// `\`, nor start with `-` (thingino writes it into wpa_supplicant.conf
        /// unescaped). A password is 8–63 printable ASCII characters, not
        /// starting with `-`.
        public var isValid: Bool {
            let s = Array(ssid.unicodeScalars)
            let ssidOK = !ssid.isEmpty && ssid.utf8.count <= 32 && s.first != "-"
                && !s.contains { CharacterSet.controlCharacters.contains($0) || $0 == "\"" || $0 == "\\" }
            let p = Array(password.utf8)
            let passOK = (8...63).contains(p.count) && p.first != UInt8(ascii: "-") && p.allSatisfy { (0x20...0x7e).contains($0) }
            return ssidOK && passOK
        }
    }

    public init(secret: String = Data.random(16).base64URL, wifi: Wifi?) {
        (self.secret, self.wifi) = (secret, wifi)
    }

    static func encode(_ s: String) -> String {
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~ ")
        return s.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
    }

    public var text: String {
        guard let w = wifi, !w.ssid.isEmpty else { return "WB2:\(secret)" }
        return "WB2:\(secret):\(Self.encode(w.ssid)):\(Self.encode(w.password))"
    }

    private var secretKey: SymmetricKey { SymmetricKey(data: Data(base64URL: secret) ?? Data()) }

    private func derive(_ info: String, _ count: Int) -> SymmetricKey {
        HKDF<SHA256>.deriveKey(inputKeyMaterial: secretKey, info: Data(info.utf8), outputByteCount: count)
    }

    /// Where to wait on the hub for the camera's hello.
    public var rendezvous: String {
        derive("whitebox.v2 setup rendezvous", 12).withUnsafeBytes { Data($0) }.base64URL
    }

    /// Open the camera's hello: its info, which only a camera that read this
    /// code could have sealed.
    public func openHello(_ hello: String) throws -> CameraInfo {
        guard let b = Data(base64URL: hello), b.count > 12 + 16 else { throw TrustError.open }
        let box = try AES.GCM.SealedBox(nonce: AES.GCM.Nonce(data: b.prefix(12)), ciphertext: b.dropFirst(12).dropLast(16), tag: b.suffix(16))
        let pt: Data
        do {
            pt = try AES.GCM.open(box, using: derive("whitebox.v2 setup key", 32), authenticating: Data("whitebox.v2 setup hello".utf8))
        } catch {
            throw TrustError.open
        }
        let cam = try JSONDecoder().decode(CameraInfo.self, from: pt)
        guard let sig = Data(base64URL: cam.sigPub), Trust.keyID(sig) == cam.id else { throw TrustError.rejected("camera id mismatch") }
        try Trust.checkPoint(sig)
        return cam
    }
}
