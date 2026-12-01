// The whitebox wire protocol, v2: Swift mirror of crates/wb-proto (the source
// of truth). Same rules: receivers ignore unknown fields and map unknown
// message types to `.unknown`; the golden fixtures in proto/fixtures are
// checked by the tests.
import Foundation

public enum Wire {
    public static let version = 2
    public static let subprotocol = "whitebox.v2"
    public static let controlChannel = "control"
    /// Exact keepalive text the hub answers at the edge.
    public static let pingText = #"{"v":2,"type":"ping"}"#

    static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.outputFormatting = [.withoutEscapingSlashes]
        return e
    }()
}

// MARK: - Coding helpers

struct AnyKey: CodingKey {
    let stringValue: String
    var intValue: Int? { nil }
    init(_ s: String) { stringValue = s }
    init?(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { nil }
}

typealias In = KeyedDecodingContainer<AnyKey>
typealias Out = KeyedEncodingContainer<AnyKey>

extension KeyedDecodingContainer where K == AnyKey {
    func get<T: Decodable>(_ k: String) throws -> T { try decode(T.self, forKey: AnyKey(k)) }
    func opt<T: Decodable>(_ k: String) throws -> T? { try decodeIfPresent(T.self, forKey: AnyKey(k)) }
    func or<T: Decodable>(_ k: String, _ d: T) throws -> T { try decodeIfPresent(T.self, forKey: AnyKey(k)) ?? d }
}

extension KeyedEncodingContainer where K == AnyKey {
    mutating func put<T: Encodable>(_ k: String, _ v: T) throws { try encode(v, forKey: AnyKey(k)) }
    mutating func put<T: Encodable>(_ k: String, _ v: T?) throws { try encodeIfPresent(v, forKey: AnyKey(k)) }
}

// MARK: - Shared types

public enum ErrorCode: String, Codable, Sendable {
    case badRequest = "bad_request", unauthorized, unsupportedVersion = "unsupported_version", cameraOffline = "camera_offline"
    case busy, notFound = "not_found", unavailable, internalError = "internal", unknown

    public init(from decoder: Decoder) throws {
        self = ErrorCode(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

public enum NightMode: String, Codable, Sendable, CaseIterable {
    case day, night, auto
}

public enum DeviceRole: String, Codable, Sendable {
    case owner, member
}

public struct PtzState: Codable, Sendable, Equatable {
    public var pan: Int
    public var tilt: Int
    public var panMax: UInt32
    public var tiltMax: UInt32
    enum CodingKeys: String, CodingKey { case pan, tilt, panMax = "pan_max", tiltMax = "tilt_max" }
}

public struct CameraState: Codable, Sendable, Equatable {
    public var version: String
    public var night: NightMode?
    public var ptz: PtzState?
    public var recording: Bool
    public var talkback: Bool
    public var viewers: UInt8
    public var playbackViewers: UInt8

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        version = try c.get("version")
        night = try c.opt("night")
        ptz = try c.opt("ptz")
        recording = try c.or("recording", false)
        talkback = try c.or("talkback", false)
        viewers = try c.or("viewers", 0)
        playbackViewers = try c.or("playback_viewers", 0)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("version", version)
        try c.put("night", night)
        try c.put("ptz", ptz)
        try c.put("recording", recording)
        try c.put("talkback", talkback)
        try c.put("viewers", viewers)
        try c.put("playback_viewers", playbackViewers)
    }
}

public struct RecordingSpan: Codable, Sendable, Equatable, Hashable {
    public var startMs: UInt64
    public var endMs: UInt64
    enum CodingKeys: String, CodingKey { case startMs = "start_ms", endMs = "end_ms" }
}

public struct MotionSpan: Codable, Sendable, Equatable, Hashable {
    public var startMs: UInt64
    public var endMs: UInt64
    public var peakPermille: UInt32
    enum CodingKeys: String, CodingKey { case startMs = "start_ms", endMs = "end_ms", peakPermille = "peak_permille" }
}

public struct CameraPresence: Codable, Sendable, Equatable {
    public var id: String
    public var online: Bool
    public var client: String?
}

public struct HubDevice: Codable, Sendable, Equatable {
    public var id: String
    public var sigPub: String
    enum CodingKeys: String, CodingKey { case id, sigPub = "sig_pub" }
}

public struct DeviceInfo: Codable, Sendable, Equatable, Hashable {
    public var id: String
    public var name: String
    public var model: String
    public var sigPub: String
    public var kemPub: String
    enum CodingKeys: String, CodingKey { case id, name, model, sigPub = "sig_pub", kemPub = "kem_pub" }

    public init(id: String, name: String, model: String, sigPub: String, kemPub: String) {
        (self.id, self.name, self.model, self.sigPub, self.kemPub) = (id, name, model, sigPub, kemPub)
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        model = try c.decodeIfPresent(String.self, forKey: .model) ?? ""
        sigPub = try c.decode(String.self, forKey: .sigPub)
        kemPub = try c.decode(String.self, forKey: .kemPub)
    }
}

public struct CameraInfo: Codable, Sendable, Equatable, Hashable {
    /// Key id of `sigPub`.
    public var id: String
    public var hubID: String
    public var name: String
    public var sigPub: String
    public var kemPub: String
    enum CodingKeys: String, CodingKey { case id, hubID = "hub_id", name, sigPub = "sig_pub", kemPub = "kem_pub" }

    public init(id: String, hubID: String, name: String, sigPub: String, kemPub: String) {
        (self.id, self.hubID, self.name, self.sigPub, self.kemPub) = (id, hubID, name, sigPub, kemPub)
    }
}

public struct PendingJoin: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var requestID: String
    public var device: DeviceInfo
    public var safety: String
    public var requestedMs: UInt64
    public var id: String { requestID }
    enum CodingKeys: String, CodingKey { case requestID = "request_id", device, safety, requestedMs = "requested_ms" }
}

public struct DeviceSummary: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var model: String
    public var role: DeviceRole
    public var addedMs: UInt64
    public var addedBy: String?
    enum CodingKeys: String, CodingKey { case id, name, model, role, addedMs = "added_ms", addedBy = "added_by" }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        model = try c.decodeIfPresent(String.self, forKey: .model) ?? ""
        role = try c.decode(DeviceRole.self, forKey: .role)
        addedMs = try c.decode(UInt64.self, forKey: .addedMs)
        addedBy = try c.decodeIfPresent(String.self, forKey: .addedBy)
    }
}

public enum CameraEvent: Codable, Sendable, Equatable {
    case motionStarted(atMs: UInt64)
    case motionEnded(startMs: UInt64, endMs: UInt64, peakPermille: UInt32)
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("kind") as String {
        case "motion_started": self = .motionStarted(atMs: try c.get("at_ms"))
        case "motion_ended": self = .motionEnded(startMs: try c.get("start_ms"), endMs: try c.get("end_ms"), peakPermille: try c.get("peak_permille"))
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .motionStarted(let at):
            try c.put("kind", "motion_started"); try c.put("at_ms", at)
        case .motionEnded(let s, let e, let p):
            try c.put("kind", "motion_ended"); try c.put("start_ms", s); try c.put("end_ms", e); try c.put("peak_permille", p)
        case .unknown:
            try c.put("kind", "unknown")
        }
    }
}

// MARK: - Hub

public struct HubFrame: Codable, Sendable, Equatable {
    public var v: Int = Wire.version
    public var id: UInt32?
    public var to: String?
    public var from: String?
    public var msg: HubMsg

    public init(_ msg: HubMsg, to: String? = nil, id: UInt32? = nil) {
        self.msg = msg
        self.to = to
        self.id = id
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        v = try c.get("v")
        id = try c.opt("id")
        to = try c.opt("to")
        from = try c.opt("from")
        msg = try HubMsg(from: decoder)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("v", v)
        try c.put("id", id)
        try c.put("to", to)
        try c.put("from", from)
        try msg.encode(to: encoder)
    }

    public func encoded() throws -> String {
        String(decoding: try Wire.encoder.encode(self), as: UTF8.self)
    }

    public static func decode(_ text: String) throws -> HubFrame {
        try JSONDecoder().decode(HubFrame.self, from: Data(text.utf8))
    }
}

public enum HubMsg: Codable, Sendable, Equatable {
    case hello(role: String, client: String, capabilities: [String])
    case welcome(peerID: String, server: String, build: String?)
    case ping, pong
    case cameras([CameraPresence])
    case error(session: String?, code: ErrorCode, message: String)
    case sealed(enc: String, ct: String)
    case devices([HubDevice])
    /// Setup: the camera's hello, sealed with the setup code's key.
    case setupHello(String)
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("type") as String {
        case "setup_hello": self = .setupHello(try c.get("hello"))
        case "hello": self = .hello(role: try c.get("role"), client: try c.get("client"), capabilities: try c.or("capabilities", []))
        case "welcome": self = .welcome(peerID: try c.get("peer_id"), server: try c.get("server"), build: try c.opt("build"))
        case "ping": self = .ping
        case "pong": self = .pong
        case "cameras": self = .cameras(try c.get("cameras"))
        case "error": self = .error(session: try c.opt("session"), code: try c.get("code"), message: try c.get("message"))
        case "sealed": self = .sealed(enc: try c.get("enc"), ct: try c.get("ct"))
        case "devices": self = .devices(try c.get("devices"))
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .hello(let role, let client, let caps):
            try c.put("type", "hello"); try c.put("role", role); try c.put("client", client); try c.put("capabilities", caps)
        case .welcome(let peer, let server, let build):
            try c.put("type", "welcome"); try c.put("peer_id", peer); try c.put("server", server); try c.put("build", build)
        case .ping: try c.put("type", "ping")
        case .pong: try c.put("type", "pong")
        case .cameras(let cams): try c.put("type", "cameras"); try c.put("cameras", cams)
        case .error(let session, let code, let message):
            try c.put("type", "error"); try c.put("session", session); try c.put("code", code); try c.put("message", message)
        case .sealed(let enc, let ct): try c.put("type", "sealed"); try c.put("enc", enc); try c.put("ct", ct)
        case .devices(let d): try c.put("type", "devices"); try c.put("devices", d)
        case .setupHello(let h): try c.put("type", "setup_hello"); try c.put("hello", h)
        case .unknown: try c.put("type", "unknown")
        }
    }
}

// MARK: - Sealed

public struct SealedBody: Codable, Sendable, Equatable {
    public var from: String
    public var to: String
    public var ts: UInt64
    public var n: String
    public var msg: SealedMsg

    public init(from: String, to: String, ts: UInt64, n: String, msg: SealedMsg) {
        (self.from, self.to, self.ts, self.n, self.msg) = (from, to, ts, n, msg)
    }
}

public enum SealedMsg: Codable, Sendable, Equatable {
    case offer(session: String, sdp: String)
    case hangup(session: String)
    /// Setup: claim the camera that read our code.
    case claim(secret: String, device: DeviceInfo)
    case join(secret: String, device: DeviceInfo)
    case answer(session: String, sdp: String)
    case error(session: String?, code: ErrorCode, message: String)
    case paired(camera: CameraInfo, role: DeviceRole)
    case joinPending(requestID: String, safety: String)
    case joinDenied(requestID: String)
    case joinRequest(PendingJoin)
    case event(CameraEvent)
    case revoked
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("type") as String {
        case "offer": self = .offer(session: try c.get("session"), sdp: try c.get("sdp"))
        case "hangup": self = .hangup(session: try c.get("session"))
        case "claim": self = .claim(secret: try c.get("secret"), device: try c.get("device"))
        case "join": self = .join(secret: try c.get("secret"), device: try c.get("device"))
        case "answer": self = .answer(session: try c.get("session"), sdp: try c.get("sdp"))
        case "error": self = .error(session: try c.opt("session"), code: try c.get("code"), message: try c.get("message"))
        case "paired": self = .paired(camera: try c.get("camera"), role: try c.get("role"))
        case "join_pending": self = .joinPending(requestID: try c.get("request_id"), safety: try c.get("safety"))
        case "join_denied": self = .joinDenied(requestID: try c.get("request_id"))
        case "join_request": self = .joinRequest(try c.get("request"))
        case "event": self = .event(try c.get("event"))
        case "revoked": self = .revoked
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .offer(let s, let sdp): try c.put("type", "offer"); try c.put("session", s); try c.put("sdp", sdp)
        case .hangup(let s): try c.put("type", "hangup"); try c.put("session", s)
        case .claim(let secret, let d): try c.put("type", "claim"); try c.put("secret", secret); try c.put("device", d)
        case .join(let secret, let d): try c.put("type", "join"); try c.put("secret", secret); try c.put("device", d)
        case .answer(let s, let sdp): try c.put("type", "answer"); try c.put("session", s); try c.put("sdp", sdp)
        case .error(let s, let code, let m):
            try c.put("type", "error"); try c.put("session", s); try c.put("code", code); try c.put("message", m)
        case .paired(let cam, let role): try c.put("type", "paired"); try c.put("camera", cam); try c.put("role", role)
        case .joinPending(let r, let s): try c.put("type", "join_pending"); try c.put("request_id", r); try c.put("safety", s)
        case .joinDenied(let r): try c.put("type", "join_denied"); try c.put("request_id", r)
        case .joinRequest(let r): try c.put("type", "join_request"); try c.put("request", r)
        case .event(let e): try c.put("type", "event"); try c.put("event", e)
        case .revoked: try c.put("type", "revoked")
        case .unknown: try c.put("type", "unknown")
        }
    }
}

// MARK: - Control channel

public struct ControlFrame: Codable, Sendable, Equatable {
    public var v: Int = Wire.version
    public var id: UInt32?
    public var msg: ControlMsg

    public init(_ msg: ControlMsg, id: UInt32? = nil) {
        self.msg = msg
        self.id = id
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        v = try c.get("v")
        id = try c.opt("id")
        msg = try ControlMsg(from: decoder)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("v", v)
        try c.put("id", id)
        try msg.encode(to: encoder)
    }
}

public enum ControlMsg: Codable, Sendable, Equatable {
    // device → camera
    case ptz(pan: Int, tilt: Int)
    case ptzStop
    case night(NightMode)
    case getState
    case listRecordings(fromMs: UInt64?, toMs: UInt64?)
    case play(startMs: UInt64, speed: Double)
    case pause, resume
    case setSpeed(Double)
    case live
    case listDevices
    case createInvite
    case approveJoin(requestID: String, owner: Bool)
    case denyJoin(requestID: String)
    case revokeDevice(deviceID: String)
    // camera → device
    case ack(ok: Bool, code: ErrorCode?, message: String?)
    case state(CameraState)
    case recordings(spans: [RecordingSpan], motion: [MotionSpan], nowMs: UInt64)
    case playback(positionMs: UInt64, speed: Double, paused: Bool)
    case playbackEnded
    case motion(active: Bool)
    case viewers(live: UInt8, playback: UInt8)
    case devices(devices: [DeviceSummary], pending: [PendingJoin], you: String)
    case invite(secret: String, expiresMs: UInt64)
    case joinRequest(PendingJoin)
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("type") as String {
        case "ptz": self = .ptz(pan: try c.get("pan"), tilt: try c.get("tilt"))
        case "ptz_stop": self = .ptzStop
        case "night": self = .night(try c.get("mode"))
        case "get_state": self = .getState
        case "list_recordings": self = .listRecordings(fromMs: try c.opt("from_ms"), toMs: try c.opt("to_ms"))
        case "play": self = .play(startMs: try c.get("start_ms"), speed: try c.or("speed", 1))
        case "pause": self = .pause
        case "resume": self = .resume
        case "set_speed": self = .setSpeed(try c.get("speed"))
        case "live": self = .live
        case "list_devices": self = .listDevices
        case "create_invite": self = .createInvite
        case "approve_join": self = .approveJoin(requestID: try c.get("request_id"), owner: try c.or("owner", false))
        case "deny_join": self = .denyJoin(requestID: try c.get("request_id"))
        case "revoke_device": self = .revokeDevice(deviceID: try c.get("device_id"))
        case "ack": self = .ack(ok: try c.get("ok"), code: try c.opt("code"), message: try c.opt("message"))
        case "state": self = .state(try c.get("state"))
        case "recordings": self = .recordings(spans: try c.get("spans"), motion: try c.get("motion"), nowMs: try c.get("now_ms"))
        case "playback": self = .playback(positionMs: try c.get("position_ms"), speed: try c.get("speed"), paused: try c.get("paused"))
        case "playback_ended": self = .playbackEnded
        case "motion": self = .motion(active: try c.get("active"))
        case "viewers": self = .viewers(live: try c.get("live"), playback: try c.get("playback"))
        case "devices": self = .devices(devices: try c.get("devices"), pending: try c.get("pending"), you: try c.get("you"))
        case "invite": self = .invite(secret: try c.get("secret"), expiresMs: try c.get("expires_ms"))
        case "join_request": self = .joinRequest(try c.get("request"))
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .ptz(let p, let t): try c.put("type", "ptz"); try c.put("pan", p); try c.put("tilt", t)
        case .ptzStop: try c.put("type", "ptz_stop")
        case .night(let m): try c.put("type", "night"); try c.put("mode", m)
        case .getState: try c.put("type", "get_state")
        case .listRecordings(let f, let t): try c.put("type", "list_recordings"); try c.put("from_ms", f); try c.put("to_ms", t)
        case .play(let s, let speed): try c.put("type", "play"); try c.put("start_ms", s); try c.put("speed", speed)
        case .pause: try c.put("type", "pause")
        case .resume: try c.put("type", "resume")
        case .setSpeed(let s): try c.put("type", "set_speed"); try c.put("speed", s)
        case .live: try c.put("type", "live")
        case .listDevices: try c.put("type", "list_devices")
        case .createInvite: try c.put("type", "create_invite")
        case .approveJoin(let r, let o): try c.put("type", "approve_join"); try c.put("request_id", r); try c.put("owner", o)
        case .denyJoin(let r): try c.put("type", "deny_join"); try c.put("request_id", r)
        case .revokeDevice(let d): try c.put("type", "revoke_device"); try c.put("device_id", d)
        case .ack(let ok, let code, let m): try c.put("type", "ack"); try c.put("ok", ok); try c.put("code", code); try c.put("message", m)
        case .state(let s): try c.put("type", "state"); try c.put("state", s)
        case .recordings(let s, let m, let now): try c.put("type", "recordings"); try c.put("spans", s); try c.put("motion", m); try c.put("now_ms", now)
        case .playback(let p, let s, let paused):
            try c.put("type", "playback"); try c.put("position_ms", p); try c.put("speed", s); try c.put("paused", paused)
        case .playbackEnded: try c.put("type", "playback_ended")
        case .motion(let a): try c.put("type", "motion"); try c.put("active", a)
        case .viewers(let l, let p): try c.put("type", "viewers"); try c.put("live", l); try c.put("playback", p)
        case .devices(let d, let p, let you): try c.put("type", "devices"); try c.put("devices", d); try c.put("pending", p); try c.put("you", you)
        case .invite(let s, let e): try c.put("type", "invite"); try c.put("secret", s); try c.put("expires_ms", e)
        case .joinRequest(let r): try c.put("type", "join_request"); try c.put("request", r)
        case .unknown: try c.put("type", "unknown")
        }
    }
}
