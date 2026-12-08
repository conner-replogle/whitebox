import CryptoKit
import Foundation
import Testing
@testable import WhiteboxKit

/// The repository root (ios/WhiteboxKit/Tests/WhiteboxKitTests/ → ../../../..).
let repo = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appending(path: "../../../..").standardizedFileURL
let fixtures = repo.appending(path: "proto/fixtures")

func json(_ data: Data) throws -> NSObject {
    try JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) as! NSObject
}

@Suite struct Wire {
    /// Every golden fixture decodes and re-encodes to the same JSON value.
    @Test func goldenFixturesRoundTrip() throws {
        let files = try FileManager.default.contentsOfDirectory(at: fixtures, includingPropertiesForKeys: nil).filter { $0.pathExtension == "json" }
        #expect(files.count >= 20)
        for f in files {
            let data = try Data(contentsOf: f)
            let name = f.lastPathComponent
            let again: Data
            if name.hasPrefix("hub.") {
                let frame = try JSONDecoder().decode(HubFrame.self, from: data)
                #expect(frame.msg != .unknown, "\(name)")
                again = try JSONEncoder().encode(frame)
            } else if name.hasPrefix("sealed.") {
                let body = try JSONDecoder().decode(SealedBody.self, from: data)
                #expect(body.msg != .unknown, "\(name)")
                again = try JSONEncoder().encode(body)
            } else {
                let frame = try JSONDecoder().decode(ControlFrame.self, from: data)
                #expect(frame.msg != .unknown, "\(name)")
                again = try JSONEncoder().encode(frame)
            }
            #expect(try json(again) == json(data), "\(name)")
        }
    }

    @Test func unknownTypesAndFieldsAreTolerated() throws {
        let f = try HubFrame.decode(#"{"v":2,"type":"teleport","x":1}"#)
        #expect(f.msg == .unknown)
        let c = try JSONDecoder().decode(ControlFrame.self, from: Data(#"{"v":2,"id":7,"type":"zoom","x":2}"#.utf8))
        #expect(c.id == 7 && c.msg == .unknown)
        let e = try JSONDecoder().decode(HubFrame.self, from: Data(#"{"v":2,"type":"error","code":"brand_new","message":"m"}"#.utf8))
        #expect(e.msg == .error(session: nil, code: .unknown, message: "m"))
    }

    @Test func pingTextIsCanonical() throws {
        // Same JSON value (the client sends the literal text; key order differs).
        #expect(try json(Data(HubFrame(.ping).encoded().utf8)) == json(Data(WhiteboxKit.Wire.pingText.utf8)))
    }
}

// MARK: - Crypto

struct Party: Codable {
    var sig_priv: String, kem_priv: String, sig_pub: String, kem_pub: String, id: String
}

struct SealedVector: Codable {
    var direction: String, enc: String, ct: String, body: String
}

struct HubAuthVector: Codable {
    var token: String, device_id: String, t: UInt64
}

struct Vectors: Codable {
    var camera: Party, device: Party, safety: String, boxes: [SealedVector], hub_auth: HubAuthVector
    /// A setup code (Swift vectors); wb-trust must parse it.
    var setup_code: String?
    /// The camera's hello (Rust vectors); Swift must open it.
    var setup_hello: SetupHelloVector?
}

struct SetupHelloVector: Codable {
    var secret: String, rendezvous: String, hello: String
}

func load(_ p: Party) throws -> SoftwareKeys {
    let k = try SoftwareKeys(sigRaw: Data(base64URL: p.sig_priv)!, kemRaw: Data(base64URL: p.kem_priv)!)
    #expect(k.sigPub.base64URL == p.sig_pub)
    #expect(k.kemPub.base64URL == p.kem_pub)
    #expect(k.id == p.id)
    return k
}

func party(_ k: SoftwareKeys) -> Party {
    Party(sig_priv: k.sigRaw.base64URL, kem_priv: k.kemRaw.base64URL, sig_pub: k.sigPub.base64URL, kem_pub: k.kemPub.base64URL, id: k.id)
}

@Suite struct Crypto {
    @Test func sealOpenRoundTrip() throws {
        let cam = SoftwareKeys(), dev = SoftwareKeys()
        let camera = CameraInfo(id: cam.id, hubID: "pan", name: "Pan", sigPub: cam.sigPub.base64URL, kemPub: cam.kemPub.base64URL)
        let channel = try CameraChannel(keys: dev, camera: camera)
        let frame = try channel.seal(.hangup(session: "s"))
        guard case .sealed(let enc, let ct) = frame.msg else { Issue.record("not sealed"); return }
        #expect(frame.to == "pan")
        let (sig, body) = try Trust.open(enc: Data(base64URL: enc)!, ct: Data(base64URL: ct)!, keys: cam)
        #expect(Trust.verify(sigPub: dev.sigPub, message: Trust.signedBytes(enc: Data(base64URL: enc)!, body: body), signature: sig))
        let parsed = try JSONDecoder().decode(SealedBody.self, from: body)
        #expect(parsed.msg == .hangup(session: "s") && parsed.from == dev.id && parsed.to == cam.id)
        // Someone else can't open it.
        #expect(throws: TrustError.open) { try Trust.open(enc: Data(base64URL: enc)!, ct: Data(base64URL: ct)!, keys: SoftwareKeys()) }
    }

    @Test func replayCache() {
        var r = ReplayCache(limit: 2)
        #expect(r.insert("a") && r.insert("b") && !r.insert("a"))
        #expect(r.insert("c") && r.insert("a"))
    }

    /// Boxes, signatures, safety code and hub token made by crates/wb-trust.
    @Test func rustVectors() throws {
        let v = try JSONDecoder().decode(Vectors.self, from: Data(contentsOf: fixtures.appending(path: "crypto/rust-vectors.json")))
        let cam = try load(v.camera), dev = try load(v.device)
        #expect(Trust.safetyCode(cameraSigPub: cam.sigPub, deviceSigPub: dev.sigPub) == v.safety)
        for b in v.boxes {
            let (to, from): (SoftwareKeys, SoftwareKeys) = b.direction == "device_to_camera" ? (cam, dev) : (dev, cam)
            let enc = Data(base64URL: b.enc)!
            let (sig, body) = try Trust.open(enc: enc, ct: Data(base64URL: b.ct)!, keys: to)
            #expect(String(decoding: body, as: UTF8.self) == b.body)
            #expect(Trust.verify(sigPub: from.sigPub, message: Trust.signedBytes(enc: enc, body: body), signature: sig), "\(b.direction)")
            let parsed = try JSONDecoder().decode(SealedBody.self, from: body)
            #expect(parsed.msg != .unknown)
            if b.direction == "camera_to_device" {
                let camera = CameraInfo(id: cam.id, hubID: "pan", name: "x", sigPub: cam.sigPub.base64URL, kemPub: cam.kemPub.base64URL)
                _ = try CameraChannel(keys: dev, camera: camera).open(enc: b.enc, ct: b.ct)
            }
        }
        // Hub token: verify the Rust-made signature with CryptoKit.
        // The camera's setup hello: same rendezvous, opens with the secret.
        let h = try #require(v.setup_hello)
        let code = SetupCode(secret: h.secret, wifi: nil)
        #expect(code.rendezvous == h.rendezvous)
        #expect(try code.openHello(h.hello).sigPub == cam.sigPub.base64URL)
        #expect(throws: TrustError.self) { try SetupCode(wifi: nil).openHello(h.hello) }
        let parts = v.hub_auth.token.split(separator: ".").map(String.init)
        #expect(Trust.verify(sigPub: dev.sigPub, message: Data("whitebox.v2 hub-auth\u{0}\(parts[0])".utf8), signature: Data(base64URL: parts[1])!))
    }

    /// Writes swift-vectors.json (when missing or WB_WRITE_VECTORS is set);
    /// crates/wb-trust/tests/vectors.rs opens and verifies them.
    @Test func swiftVectors() throws {
        let path = fixtures.appending(path: "crypto/swift-vectors.json")
        if ProcessInfo.processInfo.environment["WB_WRITE_VECTORS"] != nil || !FileManager.default.fileExists(atPath: path.path) {
            let cam = SoftwareKeys(), dev = SoftwareKeys()
            let device = DeviceInfo(id: dev.id, name: "Swift iPhone", model: "iPhone18,1", sigPub: dev.sigPub.base64URL, kemPub: dev.kemPub.base64URL)
            let cases: [(String, SoftwareKeys, SoftwareKeys, SealedMsg)] = [
                ("device_to_camera", dev, cam, .offer(session: "s-1", sdp: "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\n")),
                ("device_to_camera", dev, cam, .join(secret: Data(repeating: 9, count: 16).base64URL, device: device)),
                ("camera_to_device", cam, dev, .joinPending(requestID: "r-1", safety: "12345678")),
                ("camera_to_device", cam, dev, .revoked),
            ]
            var boxes: [SealedVector] = []
            for (dir, from, to, msg) in cases {
                let body = try WhiteboxKit.Wire.encoder.encode(SealedBody(from: from.id, to: to.id, ts: 1_764_547_200_000, n: Data(repeating: 2, count: 16).base64URL, msg: msg))
                let (enc, ct) = try Trust.seal(body: body, toKEM: to.kemPub, signer: from)
                boxes.append(SealedVector(direction: dir, enc: enc.base64URL, ct: ct.base64URL, body: String(decoding: body, as: UTF8.self)))
            }
            let t: UInt64 = 1_764_547_200_000
            let v = Vectors(
                camera: party(cam), device: party(dev),
                safety: Trust.safetyCode(cameraSigPub: cam.sigPub, deviceSigPub: dev.sigPub),
                boxes: boxes,
                hub_auth: HubAuthVector(token: try HubAuth.token(keys: dev, camera: "pan", purpose: .ws, nowMs: t), device_id: dev.id, t: t),
                setup_code: SetupCode(secret: Data(repeating: 7, count: 16).base64URL,
                                      wifi: .init(ssid: "the Matrix: ☕", password: "pa:ss%w0rd!")).text,
                setup_hello: nil
            )
            let e = JSONEncoder()
            e.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
            try (e.encode(v) + Data("\n".utf8)).write(to: path)
        }
        let v = try JSONDecoder().decode(Vectors.self, from: Data(contentsOf: path))
        _ = try load(v.camera)
        #expect(v.boxes.count == 4)
    }

    /// The camera's push note (crates/wb-trust push.rs): open it, and seal the
    /// same bytes with the same nonce to the same payload.
    @Test func pushVector() throws {
        struct V: Decodable { var key, camera, nonce, note, payload, device, presence, presence_blob, image_id, image_key, image_jpeg, image_blob: String }
        let v = try JSONDecoder().decode(V.self, from: Data(contentsOf: fixtures.appending(path: "crypto/push.json")))
        let key = try #require(Data(base64URL: v.key))
        let note = try PushBox.open(key: key, camera: v.camera, payload: v.payload)
        #expect(note.name == "Front door ☕" && note.kind == "motion" && note.atMs == 1_764_547_200_000)
        #expect(try PushBox.seal(key: key, camera: v.camera, note: Data(v.note.utf8), nonce: Data(base64URL: v.nonce)!) == v.payload)
        #expect(throws: TrustError.self) { try PushBox.open(key: key, camera: "another", payload: v.payload) }
        #expect(throws: TrustError.self) { try PushBox.open(key: Data(repeating: 1, count: 32), camera: v.camera, payload: v.payload) }
        // Presence: the camera opens what this seals (same bytes as Rust's).
        #expect(v.presence == #"{"home":true,"ts":1764547200123}"#)
        #expect(try PushBox.sealPresence(key: key, device: v.device, home: true, ts: 1_764_547_200_123, nonce: Data(base64URL: v.nonce)!) == v.presence_blob)
        // The alert's picture: the note carries its id and key; it opens only for this alert.
        let img = try #require(note.img)
        #expect(img.id == v.image_id && img.key == v.image_key)
        let blob = try #require(Data(base64URL: v.image_blob))
        #expect(try AlertImage.open(img, camera: v.camera, atMs: note.atMs, blob: blob) == Data(base64URL: v.image_jpeg))
        #expect(throws: TrustError.self) { try AlertImage.open(img, camera: v.camera, atMs: note.atMs + 1, blob: blob) }
        #expect(throws: TrustError.self) { try AlertImage.open(img, camera: "another", atMs: note.atMs, blob: blob) }
        #expect(throws: TrustError.self) { try AlertImage.open(img, camera: v.camera, atMs: note.atMs, blob: blob.dropLast()) }
    }

    @Test func thumbReply() throws {
        var b = Data([1, 0, 1, 0, 7, 0, 0, 0])
        b += withUnsafeBytes(of: UInt64(1_764_547_200_000).littleEndian) { Data($0) }
        b += withUnsafeBytes(of: UInt64(1_764_547_201_234).littleEndian) { Data($0) }
        b += Data([0xff, 0xd8])
        let r = try #require(ThumbReply(b))
        #expect(r.req == 7 && r.askedMs == 1_764_547_200_000 && r.wallMs == 1_764_547_201_234 && r.motion && r.jpeg == Data([0xff, 0xd8]))
        // Sliced Data (non-zero startIndex) must parse identically without crashing.
        let prefixed = Data([0xde, 0xad, 0xbe, 0xef]) + b
        let sliced = try #require(ThumbReply(prefixed.dropFirst(4)))
        #expect(sliced == r)
        var none = b.prefix(24)
        none[1] = 1
        #expect(try #require(ThumbReply(none)).jpeg == nil)
        #expect(ThumbReply(b.prefix(10)) == nil)
    }

    @Test func safetyCodeFormat() {
        let code = Trust.safetyCode(cameraSigPub: Data(repeating: 4, count: 65), deviceSigPub: Data(repeating: 5, count: 65))
        #expect(code.count == 8 && code.allSatisfy(\.isNumber))
        #expect(Trust.formatSafety("12345678") == "1234 5678")
    }

    @Test func cloudVector() throws {
        struct CloudVector: Decodable {
            let camera: Party
            let device: Party
            let epoch: UInt32
            let epoch_key: String
            let keyring: CloudKeyring
            let manifest: CloudManifest
            let envelope: CloudManifestEnvelope
        }
        let v = try JSONDecoder().decode(CloudVector.self, from: try Data(contentsOf: fixtures.appendingPathComponent("crypto/cloud.json")))
        let cam = try SoftwareKeys(sigRaw: Data(base64URL: v.camera.sig_priv)!, kemRaw: Data(base64URL: v.camera.kem_priv)!)
        let dev = try SoftwareKeys(sigRaw: Data(base64URL: v.device.sig_priv)!, kemRaw: Data(base64URL: v.device.kem_priv)!)
        let epochKey = try #require(Data(base64URL: v.epoch_key))

        let epochs = try CloudCrypto.openKeyring(v.keyring, keys: dev, cameraSigPub: cam.sigPub)
        #expect(epochs[v.epoch] == epochKey)
        let opened = try CloudCrypto.openManifest(v.envelope, cameraSigPub: cam.sigPub, epochKey: epochKey)
        #expect(opened == v.manifest)
    }
}

@Suite struct Links {
    @Test func roundTrip() throws {
        let cam = SoftwareKeys()
        let link = WhiteboxLink(kind: .join, server: URL(string: "https://dash.whitebox.sh")!, hubID: "pan", name: "Front door + porch",
                                sigPub: cam.sigPub, kemPub: cam.kemPub, secret: Data.random(16).base64URL, invitedBy: "Conner's iPhone")
        let again = try #require(WhiteboxLink(url: link.url))
        #expect(again == link)
        #expect(again.camera.id == cam.id)
    }

    @Test func plainHTTPRelaysAreRefused() {
        let cam = SoftwareKeys()
        let link = WhiteboxLink(kind: .join, server: URL(string: "http://dash.whitebox.sh")!, hubID: "pan", name: "Cam",
                                sigPub: cam.sigPub, kemPub: cam.kemPub, secret: Data.random(16).base64URL, invitedBy: nil)
        #expect(WhiteboxLink(url: link.url) == nil)
    }

    @Test func setupCodeIsSmall() {
        let code = SetupCode(wifi: .init(ssid: "a-typical-network", password: "correcthorsebattery"))
        #expect(code.text.hasPrefix("WB2:"))
        #expect(code.text.count <= 70)
        #expect(SetupCode(wifi: nil).text.count == 26)
    }

    @Test func wifiRuleMatchesTheCamera() {
        #expect(SetupCode.Wifi(ssid: "home", password: "correcthorse").isValid)
        #expect(SetupCode.Wifi(ssid: "Café ☕ 5G", password: "p@ss w\"rd").isValid)
        for (ssid, pass) in [("x\"\nctrl_interface=/tmp", "correcthorse"), ("back\\slash", "correcthorse"), ("-oops", "correcthorse"),
                             ("home", "-correcthorse"), ("home", "pass\nword1"), ("home", "pässwörd1"), ("home", "")] {
            #expect(!SetupCode.Wifi(ssid: ssid, password: pass).isValid, "\(ssid) \(pass)")
        }
    }
}
