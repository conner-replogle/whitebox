// End-to-end encrypted Cloudflare R2 cloud storage client & decryptor.
// Byte-for-byte compatible with crates/wb-trust/src/cloud.rs and
// crates/wb-media/src/{container,thumbs}.rs.
import CryptoKit
import Foundation

// MARK: - Wire types

public struct CloudKeyringEntry: Codable, Sendable, Equatable {
    public var device: String
    public var enc: String
    public var ct: String
}

public struct CloudKeyring: Codable, Sendable, Equatable {
    public var v: UInt8
    public var camera: String
    public var updatedMs: UInt64
    public var currentEpoch: UInt32
    public var entries: [CloudKeyringEntry]
    public var sig: String

    enum CodingKeys: String, CodingKey {
        case v, camera, entries, sig
        case updatedMs = "updated_ms"
        case currentEpoch = "current_epoch"
    }
}

public struct CloudSegmentMeta: Codable, Sendable, Equatable {
    public var startMs: UInt64
    public var endMs: UInt64
    public var bytes: UInt64
    public var idxBytes: UInt64
    public var thmBytes: UInt64
    public var epoch: UInt32
    public var segmentClass: String
    public var segKey: String
    public var idxKey: String?
    public var thmKey: String?
    /// Inline keyframe seek table `[[pts_us, file_offset], ...]` (avoids separate `.wbidx` GET).
    public var kf: [[UInt64]]?

    enum CodingKeys: String, CodingKey {
        case bytes, epoch, kf
        case startMs = "start_ms"
        case endMs = "end_ms"
        case idxBytes = "idx_bytes"
        case thmBytes = "thm_bytes"
        case segmentClass = "class"
        case segKey = "seg_key"
        case idxKey = "idx_key"
        case thmKey = "thm_key"
    }
}

public struct CloudMotionMeta: Codable, Sendable, Equatable {
    public var startMs: UInt64
    public var endMs: UInt64
    public var peak: UInt32
    public var labels: [String]

    enum CodingKeys: String, CodingKey {
        case peak, labels
        case startMs = "start_ms"
        case endMs = "end_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        startMs = try c.decode(UInt64.self, forKey: .startMs)
        endMs = try c.decode(UInt64.self, forKey: .endMs)
        peak = try c.decode(UInt32.self, forKey: .peak)
        labels = try c.decodeIfPresent([String].self, forKey: .labels) ?? []
    }
}

public struct CloudManifest: Codable, Sendable, Equatable {
    public var bucket: UInt64
    public var updatedMs: UInt64
    public var segments: [CloudSegmentMeta]
    public var motion: [CloudMotionMeta]

    enum CodingKeys: String, CodingKey {
        case bucket, segments, motion
        case updatedMs = "updated_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        bucket = try c.decode(UInt64.self, forKey: .bucket)
        updatedMs = try c.decode(UInt64.self, forKey: .updatedMs)
        segments = try c.decode([CloudSegmentMeta].self, forKey: .segments)
        motion = try c.decodeIfPresent([CloudMotionMeta].self, forKey: .motion) ?? []
    }
}

public struct CloudManifestEnvelope: Codable, Sendable, Equatable {
    public var v: UInt8
    public var camera: String
    public var bucket: UInt64
    public var epoch: UInt32
    public var updatedMs: UInt64
    public var blob: String
    public var sig: String

    enum CodingKeys: String, CodingKey {
        case v, camera, bucket, epoch, blob, sig
        case updatedMs = "updated_ms"
    }
}

public struct CloudObjectInfo: Codable, Sendable, Equatable {
    public var key: String
    public var bytes: UInt64
    public var kind: String
    public var epoch: UInt32
    public var startMs: UInt64
    public var endMs: UInt64
    public var updatedMs: UInt64

    enum CodingKeys: String, CodingKey {
        case key, bytes, kind, epoch
        case startMs = "start_ms"
        case endMs = "end_ms"
        case updatedMs = "updated_ms"
    }
}

public struct CloudListResponse: Codable, Sendable, Equatable {
    public var objects: [CloudObjectInfo]
    public var usedBytes: UInt64
    public var quotaBytes: UInt64

    enum CodingKeys: String, CodingKey {
        case objects
        case usedBytes = "used_bytes"
        case quotaBytes = "quota_bytes"
    }
}

public struct CloudCameraUsage: Codable, Sendable, Equatable, Identifiable {
    public var id: String { camera }
    public var camera: String
    public var usedBytes: UInt64
    public var quotaBytes: UInt64
    public var objectCount: UInt64
    public var segmentCount: UInt64
    public var oldestMs: UInt64?
    public var newestMs: UInt64?

    enum CodingKeys: String, CodingKey {
        case camera
        case usedBytes = "used_bytes"
        case quotaBytes = "quota_bytes"
        case objectCount = "object_count"
        case segmentCount = "segment_count"
        case oldestMs = "oldest_ms"
        case newestMs = "newest_ms"
    }
}

public struct CloudUsageResponse: Codable, Sendable, Equatable {
    public var totalUsedBytes: UInt64
    public var totalQuotaBytes: UInt64
    public var cameras: [CloudCameraUsage]

    enum CodingKeys: String, CodingKey {
        case cameras
        case totalUsedBytes = "total_used_bytes"
        case totalQuotaBytes = "total_quota_bytes"
    }
}

// MARK: - E2E Crypto (Keyring, Manifests, .wbrec, .wbthm)

public enum CloudCrypto {
    private static let keyringSigContext = Data("whitebox.v2 cloud-keyring\u{0}".utf8)
    private static let manifestKeyInfo = Data("whitebox.v2 cloud-manifest".utf8)
    private static let manifestAadPrefix = Data("whitebox.v2 cloud-manifest\u{0}".utf8)
    private static let manifestSigContext = Data("whitebox.v2 cloud-manifest-sig\u{0}".utf8)
    private static let recInfo = Data("whitebox.v1 recording".utf8)
    private static let thumbInfo = Data("whitebox.v1 thumbnail".utf8)

    private struct DeviceKeyringPayload: Codable {
        struct EpochKey: Codable { let epoch: UInt32; let key: String }
        let camera: String
        let device: String
        let epochs: [EpochKey]
    }

    private static func keyringSigningBytes(_ kr: CloudKeyring) -> Data {
        let sorted = kr.entries.sorted { $0.device < $1.device }
        var h = SHA256()
        for e in sorted {
            h.update(data: Data(e.device.utf8))
            h.update(data: Data([0]))
            h.update(data: Data(e.enc.utf8))
            h.update(data: Data([0]))
            h.update(data: Data(e.ct.utf8))
            h.update(data: Data([0x0a]))
        }
        let digest = Data(h.finalize())
        var m = keyringSigContext
        m.append(Data(kr.camera.utf8))
        m.append(0)
        m.append(Data(String(kr.updatedMs).utf8))
        m.append(0)
        m.append(Data(String(kr.currentEpoch).utf8))
        m.append(0)
        m.append(digest)
        return m
    }

    /// Verify a `CloudKeyring`'s camera signature and unwrap this device's HPKE epoch keys.
    public static func openKeyring(_ kr: CloudKeyring, keys: some DeviceKeys, cameraSigPub: Data) throws -> [UInt32: Data] {
        guard kr.v == 1 else { throw TrustError.rejected("unsupported cloud keyring version") }
        let camID = Trust.keyID(cameraSigPub)
        guard kr.camera == camID else { throw TrustError.rejected("keyring is for another camera") }
        guard let sig = Data(base64URL: kr.sig), Trust.verify(sigPub: cameraSigPub, message: keyringSigningBytes(kr), signature: sig) else {
            throw TrustError.badSignature
        }
        let myID = keys.id
        guard let entry = kr.entries.first(where: { $0.device == myID }) else {
            throw TrustError.rejected("this device is not in the cloud keyring")
        }
        guard let enc = Data(base64URL: entry.enc), let ct = Data(base64URL: entry.ct) else {
            throw TrustError.encoding("keyring entry")
        }
        let (innerSig, body) = try Trust.open(enc: enc, ct: ct, keys: keys)
        guard Trust.verify(sigPub: cameraSigPub, message: Trust.signedBytes(enc: enc, body: body), signature: innerSig) else {
            throw TrustError.badSignature
        }
        let payload = try JSONDecoder().decode(DeviceKeyringPayload.self, from: body)
        guard payload.camera == camID, payload.device == myID else {
            throw TrustError.rejected("keyring payload identity mismatch")
        }
        var out: [UInt32: Data] = [:]
        for e in payload.epochs {
            guard let raw = Data(base64URL: e.key), raw.count == 32 else { throw TrustError.encoding("epoch key") }
            out[e.epoch] = raw
        }
        return out
    }

    /// Verify and decrypt an hourly `CloudManifestEnvelope`.
    public static func openManifest(_ env: CloudManifestEnvelope, cameraSigPub: Data, epochKey: Data) throws -> CloudManifest {
        guard env.v == 1 else { throw TrustError.rejected("unsupported manifest version") }
        let camID = Trust.keyID(cameraSigPub)
        guard env.camera == camID else { throw TrustError.rejected("manifest is for another camera") }
        var sigMsg = manifestSigContext
        sigMsg.append(Data(env.camera.utf8)); sigMsg.append(0)
        sigMsg.append(Data(String(env.bucket).utf8)); sigMsg.append(0)
        sigMsg.append(Data(String(env.epoch).utf8)); sigMsg.append(0)
        sigMsg.append(Data(String(env.updatedMs).utf8)); sigMsg.append(0)
        sigMsg.append(Data(env.blob.utf8))
        guard let sig = Data(base64URL: env.sig), Trust.verify(sigPub: cameraSigPub, message: sigMsg, signature: sig) else {
            throw TrustError.badSignature
        }
        guard let raw = Data(base64URL: env.blob), raw.count > 28 else { throw TrustError.open }
        let derived = HKDF<SHA256>.deriveKey(inputKeyMaterial: SymmetricKey(data: epochKey), info: manifestKeyInfo, outputByteCount: 32)
        var aad = manifestAadPrefix
        aad.append(Data(env.camera.utf8)); aad.append(0)
        aad.append(Data(String(env.bucket).utf8)); aad.append(0)
        aad.append(Data(String(env.epoch).utf8))
        let box = try AES.GCM.SealedBox(combined: raw)
        let pt: Data
        do {
            pt = try AES.GCM.open(box, using: derived, authenticating: aad)
        } catch {
            throw TrustError.open
        }
        let manifest = try JSONDecoder().decode(CloudManifest.self, from: pt)
        guard manifest.bucket == env.bucket else { throw TrustError.rejected("manifest bucket mismatch") }
        return manifest
    }

    /// Derive per-file ChaCha20-Poly1305 key: `HKDF-SHA256(epochKey, salt = fileID, info)`.
    public static func fileKey(epochKey: Data, fileID: Data, isThumb: Bool) -> SymmetricKey {
        HKDF<SHA256>.deriveKey(
            inputKeyMaterial: SymmetricKey(data: epochKey),
            salt: fileID,
            info: isThumb ? thumbInfo : recInfo,
            outputByteCount: 32
        )
    }

    public static func recordNonce(offset: UInt64) throws -> ChaChaPoly.Nonce {
        var n = Data(count: 12)
        var le = offset.littleEndian
        withUnsafeBytes(of: &le) { n.replaceSubrange(0..<8, with: $0) }
        return try ChaChaPoly.Nonce(data: n)
    }
}

// MARK: - Sealed .wbrec / .wbthm readers

public struct DecryptedFrame: Sendable {
    public var isAudio: Bool
    public var keyframe: Bool
    public var ptsUs: UInt64
    public var data: Data
}

public struct WbrecHeader: Sendable {
    public var h265: Bool
    public var width: UInt16
    public var height: UInt16
    public var startWallMs: UInt64
    public var sealed: Bool
    public var keyEpoch: UInt32
    public var fileID: Data
    public var headerLen: Int
}

public enum WbrecReader {
    public static func parseHeader(_ data: Data) throws -> WbrecHeader {
        guard data.count >= 32, data.prefix(4) == Data("WBR1".utf8) else {
            throw TrustError.encoding("not a .wbrec file")
        }
        let ver = data[4]
        let (headerLen, epoch): (Int, UInt32)
        switch ver {
        case 1:
            headerLen = 32; epoch = 0
        case 2:
            guard data.count >= 36 else { throw TrustError.encoding("short v2 header") }
            headerLen = 36; epoch = readLE32(data, 32)
        default:
            throw TrustError.encoding("unsupported .wbrec version")
        }
        return WbrecHeader(
            h265: data[6] == 2,
            width: readLE16(data, 8),
            height: readLE16(data, 10),
            startWallMs: readLE64(data, 12),
            sealed: (data[5] & 3) != 0,
            keyEpoch: epoch,
            fileID: Data(data[20..<32]),
            headerLen: headerLen
        )
    }

    /// Decrypt all complete records inside a `.wbrec` buffer (or a slice starting at `baseOffset`).
    public static func decryptRecords(
        header: WbrecHeader,
        slice: Data,
        baseOffset: UInt64,
        epochKeys: [UInt32: Data]
    ) throws -> [DecryptedFrame] {
        let key: SymmetricKey?
        if header.sealed {
            guard let raw = epochKeys[header.keyEpoch] else { throw TrustError.open }
            key = CloudCrypto.fileKey(epochKey: raw, fileID: header.fileID, isThumb: false)
        } else {
            key = nil
        }
        var out: [DecryptedFrame] = []
        var pos = 0
        while pos + 14 <= slice.count {
            let recHdr = Data(slice[pos..<(pos + 14)])
            let isAudio = recHdr[0] != 0
            let keyframe = (recHdr[1] & 1) != 0
            let ptsUs = readLE64(recHdr, 2)
            let len = Int(readLE32(recHdr, 10))
            guard pos + 14 + len <= slice.count else { break }
            let body = Data(slice[(pos + 14)..<(pos + 14 + len)])
            let offset = baseOffset + UInt64(pos)
            let plain: Data
            if let key {
                guard body.count >= 16 else { throw TrustError.open }
                let ct = body.prefix(body.count - 16)
                let tag = body.suffix(16)
                let box = try ChaChaPoly.SealedBox(nonce: try CloudCrypto.recordNonce(offset: offset), ciphertext: ct, tag: tag)
                do {
                    plain = try ChaChaPoly.open(box, using: key, authenticating: recHdr)
                } catch {
                    throw TrustError.open
                }
            } else {
                plain = body
            }
            out.append(DecryptedFrame(isAudio: isAudio, keyframe: keyframe, ptsUs: ptsUs, data: plain))
            pos += 14 + len
        }
        return out
    }

    /// Parse a `.wbidx` keyframe index into `(ptsUs, fileOffset)` pairs.
    public static func parseIndex(_ data: Data) -> [(ptsUs: UInt64, offset: UInt64)] {
        guard data.count >= 8, data.prefix(4) == Data("WBI1".utf8) else { return [] }
        let n = Int(readLE32(data, 4))
        guard data.count == 8 + n * 16 else { return [] }
        var out: [(UInt64, UInt64)] = []
        out.reserveCapacity(n)
        for i in 0..<n {
            let off = 8 + i * 16
            out.append((readLE64(data, off), readLE64(data, off + 8)))
        }
        return out
    }
}

public enum WbthmReader {
    public struct Entry: Sendable {
        public var wallMs: UInt64
        public var motion: Bool
        public var jpeg: Data
    }

    /// Decrypt every thumbnail entry in a `.wbthm` file.
    public static func decryptAll(_ data: Data, epochKeys: [UInt32: Data]) throws -> [Entry] {
        guard data.count >= 32, data.prefix(4) == Data("WBT1".utf8) else {
            throw TrustError.encoding("not a .wbthm file")
        }
        let sealed = (data[5] & 2) != 0
        let epoch = readLE32(data, 6)
        let fileID = Data(data[20..<32])
        let key: SymmetricKey?
        if sealed {
            guard let raw = epochKeys[epoch] else { throw TrustError.open }
            key = CloudCrypto.fileKey(epochKey: raw, fileID: fileID, isThumb: true)
        } else {
            key = nil
        }
        var out: [Entry] = []
        var pos = 32
        while pos + 14 <= data.count {
            let recHdr = Data(data[pos..<(pos + 14)])
            let motion = (recHdr[0] & 1) != 0
            let wallMs = readLE64(recHdr, 2)
            let len = Int(readLE32(recHdr, 10))
            guard pos + 14 + len <= data.count else { break }
            let body = Data(data[(pos + 14)..<(pos + 14 + len)])
            let jpeg: Data
            if let key {
                guard body.count >= 16 else { throw TrustError.open }
                let box = try ChaChaPoly.SealedBox(
                    nonce: try CloudCrypto.recordNonce(offset: UInt64(pos)),
                    ciphertext: body.prefix(body.count - 16),
                    tag: body.suffix(16)
                )
                do {
                    jpeg = try ChaChaPoly.open(box, using: key, authenticating: recHdr)
                } catch {
                    throw TrustError.open
                }
            } else {
                jpeg = body
            }
            out.append(Entry(wallMs: wallMs, motion: motion, jpeg: jpeg))
            pos += 14 + len
        }
        return out
    }
}

private func readLE16(_ d: Data, _ off: Int) -> UInt16 {
    UInt16(d[off]) | (UInt16(d[off + 1]) << 8)
}

private func readLE32(_ d: Data, _ off: Int) -> UInt32 {
    var v: UInt32 = 0
    for i in 0..<4 { v |= UInt32(d[off + i]) << (8 * i) }
    return v
}

private func readLE64(_ d: Data, _ off: Int) -> UInt64 {
    var v: UInt64 = 0
    for i in 0..<8 { v |= UInt64(d[off + i]) << (8 * i) }
    return v
}

// MARK: - HTTP Client for R2 Endpoints

public actor CloudClient {
    private let server: URL
    private let cameraHubID: String
    private let cameraSigPub: Data
    private let keys: any DeviceKeys
    private let session: URLSession
    private var epochKeys: [UInt32: Data] = [:]

    public init(server: URL, cameraHubID: String, cameraSigPub: Data, keys: any DeviceKeys, session: URLSession = .shared) {
        self.server = server
        self.cameraHubID = cameraHubID
        self.cameraSigPub = cameraSigPub
        self.keys = keys
        self.session = session
    }

    private func authorizedRequest(path: String, query: [URLQueryItem] = [], range: String? = nil) throws -> URLRequest {
        var comps = URLComponents(url: server.appendingPathComponent(path), resolvingAgainstBaseURL: false)!
        comps.queryItems = query.isEmpty ? nil : query
        var req = URLRequest(url: comps.url!)
        let token = try HubAuth.token(keys: keys, camera: cameraHubID, purpose: .cloud)
        req.setValue("Whitebox \(token)", forHTTPHeaderField: "Authorization")
        if let range { req.setValue(range, forHTTPHeaderField: "Range") }
        return req
    }

    /// Fetch and unwrap the camera's E2E cloud keyring (cached per epoch).
    @discardableResult
    public func refreshKeyring() async throws -> [UInt32: Data] {
        let req = try authorizedRequest(path: "api/cloud/keyring", query: [URLQueryItem(name: "camera", value: cameraHubID)])
        let (data, resp) = try await session.data(for: req)
        guard let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            throw TrustError.rejected("cloud keyring unavailable")
        }
        let kr = try JSONDecoder().decode(CloudKeyring.self, from: data)
        let unwrapped = try CloudCrypto.openKeyring(kr, keys: keys, cameraSigPub: cameraSigPub)
        epochKeys = unwrapped
        return unwrapped
    }

    public func fetchUsage() async throws -> CloudUsageResponse {
        let req = try authorizedRequest(path: "api/cloud/usage", query: [URLQueryItem(name: "camera", value: cameraHubID)])
        let (data, resp) = try await session.data(for: req)
        guard let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            throw TrustError.rejected("cloud usage unavailable")
        }
        return try JSONDecoder().decode(CloudUsageResponse.self, from: data)
    }

    public func listObjects(prefix: String = "") async throws -> CloudListResponse {
        var q = [URLQueryItem(name: "camera", value: cameraHubID)]
        if !prefix.isEmpty { q.append(URLQueryItem(name: "prefix", value: prefix)) }
        let req = try authorizedRequest(path: "api/cloud/list", query: q)
        let (data, resp) = try await session.data(for: req)
        guard let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            throw TrustError.rejected("cloud list unavailable")
        }
        return try JSONDecoder().decode(CloudListResponse.self, from: data)
    }

    public func fetchObject(key: String, range: String? = nil) async throws -> Data {
        let req = try authorizedRequest(
            path: "api/cloud/object",
            query: [URLQueryItem(name: "camera", value: cameraHubID), URLQueryItem(name: "key", value: key)],
            range: range
        )
        let (data, resp) = try await session.data(for: req)
        guard let http = resp as? HTTPURLResponse, (200...206).contains(http.statusCode) else {
            throw TrustError.rejected("cloud object fetch failed")
        }
        return data
    }

    /// Fetch and decrypt all recent cloud manifests (default last 7 days), returning
    /// segments + motion bookmarks sorted by time. Works even when the camera is offline!
    public func loadTimeline(sinceMs: UInt64) async throws -> (segments: [CloudSegmentMeta], motion: [CloudMotionMeta]) {
        if epochKeys.isEmpty { _ = try await refreshKeyring() }
        let list = try await listObjects(prefix: "manifests/")
        let minBucket = sinceMs / 3_600_000
        var segs: [CloudSegmentMeta] = []
        var motion: [CloudMotionMeta] = []
        for obj in list.objects where obj.kind == "manifest" && obj.endMs >= sinceMs {
            let raw = try await fetchObject(key: obj.key)
            let env = try JSONDecoder().decode(CloudManifestEnvelope.self, from: raw)
            guard env.bucket >= minBucket else { continue }
            if epochKeys[env.epoch] == nil { _ = try await refreshKeyring() }
            guard let ek = epochKeys[env.epoch] else { continue }
            if let manifest = try? CloudCrypto.openManifest(env, cameraSigPub: cameraSigPub, epochKey: ek) {
                segs.append(contentsOf: manifest.segments)
                motion.append(contentsOf: manifest.motion)
            }
        }
        segs.sort { $0.startMs < $1.startMs }
        motion.sort { $0.startMs < $1.startMs }
        return (segs, motion)
    }

    /// Fetch and decrypt all thumbnails in a cloud `.wbthm` object.
    public func fetchThumbnails(thmKey: String) async throws -> [WbthmReader.Entry] {
        if epochKeys.isEmpty { _ = try await refreshKeyring() }
        let raw = try await fetchObject(key: thmKey)
        return try WbthmReader.decryptAll(raw, epochKeys: epochKeys)
    }

    /// Fetch and decrypt frames from a cloud `.wbrec` segment starting at `fromMs`.
    /// Uses inline manifest keyframes (`seg.kf`) or legacy `.wbidx` to Range-seek
    /// when jumping deep into a segment, and falls back to a single GET when playing
    /// from the beginning (saving an extra HTTP round-trip and R2 Class B op).
    public func fetchSegmentFrames(seg: CloudSegmentMeta, fromMs: UInt64) async throws -> (WbrecHeader, [DecryptedFrame]) {
        if epochKeys[seg.epoch] == nil { _ = try await refreshKeyring() }
        var seekOffset: UInt64?
        if fromMs > seg.startMs + 2_000 {
            let kfPairs: [(ptsUs: UInt64, offset: UInt64)]
            if let inlineKf = seg.kf, !inlineKf.isEmpty {
                kfPairs = inlineKf.compactMap { $0.count >= 2 ? ($0[0], $0[1]) : nil }
            } else if let idxKey = seg.idxKey, let idxRaw = try? await fetchObject(key: idxKey) {
                kfPairs = WbrecReader.parseIndex(idxRaw)
            } else {
                kfPairs = []
            }
            if let firstPts = kfPairs.first?.ptsUs {
                let targetPts = firstPts + (fromMs - seg.startMs) * 1000
                if let match = kfPairs.last(where: { $0.ptsUs <= targetPts }), match.offset > 256_000 {
                    seekOffset = match.offset
                }
            }
        }
        if let startOffset = seekOffset {
            let hdrBytes = try await fetchObject(key: seg.segKey, range: "bytes=0-35")
            let hdr = try WbrecReader.parseHeader(hdrBytes)
            let clamped = max(UInt64(hdr.headerLen), startOffset)
            let body = try await fetchObject(key: seg.segKey, range: "bytes=\(clamped)-")
            let frames = try WbrecReader.decryptRecords(header: hdr, slice: body, baseOffset: clamped, epochKeys: epochKeys)
            return (hdr, frames)
        }
        let full = try await fetchObject(key: seg.segKey)
        let hdr = try WbrecReader.parseHeader(full)
        let slice = Data(full[hdr.headerLen...])
        let frames = try WbrecReader.decryptRecords(header: hdr, slice: slice, baseOffset: UInt64(hdr.headerLen), epochKeys: epochKeys)
        return (hdr, frames)
    }
}
