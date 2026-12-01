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
              let hub = q("hub"), let server = URL(string: hub), server.scheme == "https" || server.scheme == "http",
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

/// The code a phone shows the camera's lens to set it up (crates/wb-trust
/// setup.rs has the format). Keys are compressed to keep the QR code small.
public struct SetupCode: Sendable, Equatable {
    public var name: String
    public var model: String
    public var secret: String
    public var wifi: (ssid: String, password: String)?

    public init(name: String, model: String, secret: String = Data.random(16).base64URL, wifi: (ssid: String, password: String)?) {
        (self.name, self.model, self.secret, self.wifi) = (name, model, secret, wifi)
    }

    public static func == (a: SetupCode, b: SetupCode) -> Bool {
        a.name == b.name && a.model == b.model && a.secret == b.secret && a.wifi?.ssid == b.wifi?.ssid && a.wifi?.password == b.wifi?.password
    }

    static func encode(_ s: String) -> String {
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")
        return s.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
    }

    public func text(keys: some DeviceKeys) throws -> String {
        let sig = try P256.Signing.PublicKey(x963Representation: keys.sigPub).compressedRepresentation
        let kem = try P256.KeyAgreement.PublicKey(x963Representation: keys.kemPub).compressedRepresentation
        var t = "whitebox://setup?v=2&n=\(Self.encode(name))&m=\(Self.encode(model))&k=\(sig.base64URL)&e=\(kem.base64URL)&s=\(secret)"
        if let w = wifi, !w.ssid.isEmpty {
            t += "&w=\(Self.encode(w.ssid))&p=\(Self.encode(w.password))"
        }
        return t
    }
}

public extension CameraChannel {
    /// The camera's answer to a setup code: `paired` sealed to us, signed by
    /// the camera's key, echoing the code's secret (which only a camera that
    /// read the code can know). Returns the camera to pin.
    static func openSetupAnswer(enc: String, ct: String, keys: some DeviceKeys, secret: String) throws -> (CameraInfo, DeviceRole) {
        guard let e = Data(base64URL: enc), let c = Data(base64URL: ct) else { throw TrustError.encoding("sealed box") }
        let (sig, body) = try Trust.open(enc: e, ct: c, keys: keys)
        let parsed = try JSONDecoder().decode(SealedBody.self, from: body)
        guard case .paired(let camera, let role, let setup) = parsed.msg, setup == secret else {
            throw TrustError.rejected("not the answer to this setup code")
        }
        guard let camSig = Data(base64URL: camera.sigPub) else { throw TrustError.encoding("camera key") }
        try Trust.checkPoint(camSig)
        guard Trust.keyID(camSig) == camera.id, parsed.from == camera.id, parsed.to == keys.id else {
            throw TrustError.rejected("camera identity mismatch")
        }
        guard Trust.verify(sigPub: camSig, message: Trust.signedBytes(enc: e, body: body), signature: sig) else {
            throw TrustError.badSignature
        }
        return (camera, role)
    }
}
