// The whitebox wire protocol, v2: Swift mirror of crates/wb-proto (the source
// of truth). Same rules: receivers ignore unknown fields and map unknown
// message types to `.unknown`; the golden fixtures in proto/fixtures are
// checked by the tests.
import Foundation

public enum Wire {
    public static let version = 2
    public static let subprotocol = "whitebox.v2"
    public static let controlChannel = "control"
    /// Recording thumbnails, binary, camera → phone (see `ThumbReply`).
    public static let thumbsChannel = "thumbs"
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
    /// Motion tracking on or off; nil if the camera can't track.
    public var tracking: Bool?
    /// Recordings have thumbnails (`ControlMsg.thumbs`).
    public var thumbnails: Bool
    /// Privacy mode: no live video, recording, motion or alerts.
    public var privacy: Bool
    /// Developer mode: SSH as root with the owner's password.
    public var devMode: Bool
    /// While developer mode is on: where to `ssh root@`.
    public var sshAddress: String?
    /// The camera's name (`ControlMsg.setName`); nil from older cameras.
    public var name: String?
    /// Installed firmware version/tag (from `/etc/whitebox-version`).
    public var firmware: String?
    /// GitHub `owner/repo` used for signed OTA updates; nil if OTA is unavailable.
    public var otaRepo: String?
    /// Current OTA update status, if running or failed.
    public var ota: OtaStatus?
    /// Camera supports standby WebRTC connections (Offer.standby / ControlMsg.standby).
    public var standby: Bool
    /// On-camera object detection (person / pet / vehicle) is active.
    public var detection: Bool
    /// Configurable smart local retention & E2E cloud backup policy.
    public var storage: StorageConfig?
    /// Live local SD & cloud R2 storage usage snapshot.
    public var storageStats: StorageStats?

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        version = try c.get("version")
        night = try c.opt("night")
        ptz = try c.opt("ptz")
        recording = try c.or("recording", false)
        talkback = try c.or("talkback", false)
        viewers = try c.or("viewers", 0)
        playbackViewers = try c.or("playback_viewers", 0)
        tracking = try c.opt("tracking")
        thumbnails = try c.or("thumbnails", false)
        privacy = try c.or("privacy", false)
        devMode = try c.or("dev_mode", false)
        sshAddress = try c.opt("ssh_address")
        name = try c.opt("name")
        firmware = try c.opt("firmware")
        otaRepo = try c.opt("ota_repo")
        ota = try c.opt("ota")
        standby = try c.or("standby", false)
        detection = try c.or("detection", false)
        storage = try c.opt("storage")
        storageStats = try c.opt("storage_stats")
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
        try c.put("tracking", tracking)
        try c.put("thumbnails", thumbnails)
        try c.put("privacy", privacy)
        try c.put("dev_mode", devMode)
        try c.put("ssh_address", sshAddress)
        try c.put("name", name)
        try c.put("firmware", firmware)
        try c.put("ota_repo", otaRepo)
        try c.put("ota", ota)
        if standby { try c.put("standby", true) }
        if detection { try c.put("detection", true) }
        try c.put("storage", storage)
        try c.put("storage_stats", storageStats)
    }
}

public enum CloudMode: String, Codable, Sendable, Equatable, CaseIterable, Identifiable {
    case off, events, continuous, unknown
    public var id: String { rawValue }
    public static let choices: [CloudMode] = [.continuous, .events, .off]
    public var label: String {
        switch self {
        case .continuous: "24/7 Continuous"
        case .events: "Events Only"
        case .off: "Off"
        case .unknown: "Unknown"
        }
    }
    public init(from decoder: Decoder) throws {
        self = CloudMode(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

public struct StorageConfig: Codable, Sendable, Equatable {
    public var smartRetention: Bool
    public var hotWindowHours: UInt32
    public var hotReservePct: UInt8
    public var contextPadSecs: UInt32
    public var cloudEnabled: Bool
    public var cloudMode: CloudMode
    public var cloudMaxMb: UInt64
    public var cloudRetentionDays: UInt32
    public var cloudSmartRetention: Bool
    public var cloudPauseOnLive: Bool

    public init(
        smartRetention: Bool = true,
        hotWindowHours: UInt32 = 12,
        hotReservePct: UInt8 = 15,
        contextPadSecs: UInt32 = 15,
        cloudEnabled: Bool = false,
        cloudMode: CloudMode = .continuous,
        cloudMaxMb: UInt64 = 10_240,
        cloudRetentionDays: UInt32 = 30,
        cloudSmartRetention: Bool = true,
        cloudPauseOnLive: Bool = true
    ) {
        self.smartRetention = smartRetention
        self.hotWindowHours = hotWindowHours
        self.hotReservePct = hotReservePct
        self.contextPadSecs = contextPadSecs
        self.cloudEnabled = cloudEnabled
        self.cloudMode = cloudMode
        self.cloudMaxMb = cloudMaxMb
        self.cloudRetentionDays = cloudRetentionDays
        self.cloudSmartRetention = cloudSmartRetention
        self.cloudPauseOnLive = cloudPauseOnLive
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        smartRetention = try c.or("smart_retention", true)
        hotWindowHours = try c.or("hot_window_hours", 12)
        hotReservePct = try c.or("hot_reserve_pct", 15)
        contextPadSecs = try c.or("context_pad_secs", 15)
        cloudEnabled = try c.or("cloud_enabled", false)
        cloudMode = try c.or("cloud_mode", .continuous)
        cloudMaxMb = try c.or("cloud_max_mb", 10_240)
        cloudRetentionDays = try c.or("cloud_retention_days", 30)
        cloudSmartRetention = try c.or("cloud_smart_retention", true)
        cloudPauseOnLive = try c.or("cloud_pause_on_live", true)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("smart_retention", smartRetention)
        try c.put("hot_window_hours", hotWindowHours)
        try c.put("hot_reserve_pct", hotReservePct)
        try c.put("context_pad_secs", contextPadSecs)
        try c.put("cloud_enabled", cloudEnabled)
        try c.put("cloud_mode", cloudMode)
        try c.put("cloud_max_mb", cloudMaxMb)
        try c.put("cloud_retention_days", cloudRetentionDays)
        try c.put("cloud_smart_retention", cloudSmartRetention)
        try c.put("cloud_pause_on_live", cloudPauseOnLive)
    }
}

public struct StorageStats: Codable, Sendable, Equatable {
    public var localUsedBytes: UInt64
    public var localBudgetBytes: UInt64
    public var localFreeBytes: UInt64?
    public var localSegments: UInt32
    public var localOldestMs: UInt64?
    public var localNewestMs: UInt64?
    public var localIdleBytes: UInt64
    public var localMotionBytes: UInt64
    public var localObjectBytes: UInt64
    public var localUsingSpool: Bool
    public var cloudUsedBytes: UInt64
    public var cloudQuotaBytes: UInt64
    public var cloudSegments: UInt32
    public var cloudPendingUploads: UInt32
    public var cloudOldestMs: UInt64?
    public var cloudNewestMs: UInt64?
    public var cloudUploading: Bool
    public var cloudLastError: String?

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        localUsedBytes = try c.or("local_used_bytes", 0)
        localBudgetBytes = try c.or("local_budget_bytes", 0)
        localFreeBytes = try c.opt("local_free_bytes")
        localSegments = try c.or("local_segments", 0)
        localOldestMs = try c.opt("local_oldest_ms")
        localNewestMs = try c.opt("local_newest_ms")
        localIdleBytes = try c.or("local_idle_bytes", 0)
        localMotionBytes = try c.or("local_motion_bytes", 0)
        localObjectBytes = try c.or("local_object_bytes", 0)
        localUsingSpool = try c.or("local_using_spool", false)
        cloudUsedBytes = try c.or("cloud_used_bytes", 0)
        cloudQuotaBytes = try c.or("cloud_quota_bytes", 0)
        cloudSegments = try c.or("cloud_segments", 0)
        cloudPendingUploads = try c.or("cloud_pending_uploads", 0)
        cloudOldestMs = try c.opt("cloud_oldest_ms")
        cloudNewestMs = try c.opt("cloud_newest_ms")
        cloudUploading = try c.or("cloud_uploading", false)
        cloudLastError = try c.opt("cloud_last_error")
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("local_used_bytes", localUsedBytes)
        try c.put("local_budget_bytes", localBudgetBytes)
        try c.put("local_free_bytes", localFreeBytes)
        try c.put("local_segments", localSegments)
        try c.put("local_oldest_ms", localOldestMs)
        try c.put("local_newest_ms", localNewestMs)
        try c.put("local_idle_bytes", localIdleBytes)
        try c.put("local_motion_bytes", localMotionBytes)
        try c.put("local_object_bytes", localObjectBytes)
        if localUsingSpool { try c.put("local_using_spool", true) }
        try c.put("cloud_used_bytes", cloudUsedBytes)
        try c.put("cloud_quota_bytes", cloudQuotaBytes)
        try c.put("cloud_segments", cloudSegments)
        try c.put("cloud_pending_uploads", cloudPendingUploads)
        try c.put("cloud_oldest_ms", cloudOldestMs)
        try c.put("cloud_newest_ms", cloudNewestMs)
        if cloudUploading { try c.put("cloud_uploading", true) }
        try c.put("cloud_last_error", cloudLastError)
    }
}

public struct OtaRelease: Codable, Sendable, Equatable {
    public var tag: String
    public var version: String
    public var publishedAt: String?
    public var notes: String?
    public var size: UInt64
    public var layoutMigration: Bool

    public init(tag: String, version: String, publishedAt: String? = nil, notes: String? = nil, size: UInt64, layoutMigration: Bool = false) {
        self.tag = tag
        self.version = version
        self.publishedAt = publishedAt
        self.notes = notes
        self.size = size
        self.layoutMigration = layoutMigration
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        tag = try c.get("tag")
        version = try c.get("version")
        publishedAt = try c.opt("published_at")
        notes = try c.opt("notes")
        size = try c.get("size")
        layoutMigration = try c.or("layout_migration", false)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("tag", tag)
        try c.put("version", version)
        try c.put("published_at", publishedAt)
        try c.put("notes", notes)
        try c.put("size", size)
        try c.put("layout_migration", layoutMigration)
    }
}

public enum OtaStatus: Codable, Sendable, Equatable {
    case idle
    case checking
    case downloading(tag: String, percent: UInt8)
    case verifying(tag: String)
    case flashing(tag: String)
    case rebooting(tag: String)
    case failed(message: String)
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("stage") as String {
        case "idle": self = .idle
        case "checking": self = .checking
        case "downloading": self = .downloading(tag: try c.get("tag"), percent: try c.get("percent"))
        case "verifying": self = .verifying(tag: try c.get("tag"))
        case "flashing": self = .flashing(tag: try c.get("tag"))
        case "rebooting": self = .rebooting(tag: try c.get("tag"))
        case "failed": self = .failed(message: try c.get("message"))
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .idle: try c.put("stage", "idle")
        case .checking: try c.put("stage", "checking")
        case .downloading(let tag, let pct): try c.put("stage", "downloading"); try c.put("tag", tag); try c.put("percent", pct)
        case .verifying(let tag): try c.put("stage", "verifying"); try c.put("tag", tag)
        case .flashing(let tag): try c.put("stage", "flashing"); try c.put("tag", tag)
        case .rebooting(let tag): try c.put("stage", "rebooting"); try c.put("tag", tag)
        case .failed(let msg): try c.put("stage", "failed"); try c.put("message", msg)
        case .unknown: try c.put("stage", "unknown")
        }
    }
}

public struct RecordingSpan: Codable, Sendable, Equatable, Hashable {
    public var startMs: UInt64
    public var endMs: UInt64
    public init(startMs: UInt64, endMs: UInt64) {
        self.startMs = startMs
        self.endMs = endMs
    }
    enum CodingKeys: String, CodingKey { case startMs = "start_ms", endMs = "end_ms" }
}

public enum DetectClass: String, Codable, Sendable, Equatable, Hashable, CaseIterable, Identifiable {
    case person, pet, vehicle, unknown

    public var id: String { rawValue }
    public static let choices: [DetectClass] = [.person, .pet, .vehicle]

    public var title: String {
        switch self {
        case .person: "Person"
        case .pet: "Pet"
        case .vehicle: "Vehicle"
        case .unknown: "Object"
        }
    }

    public var symbol: String {
        switch self {
        case .person: "figure.walk"
        case .pet: "pawprint"
        case .vehicle: "car"
        case .unknown: "viewfinder"
        }
    }

    public init(from decoder: Decoder) throws {
        self = DetectClass(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }

    /// Format a push-alert body from detected classes (e.g. "Person detected",
    /// "Person & Pet detected"), falling back to "Motion detected".
    public static func alertBody(for labels: [DetectClass], kind: String) -> String {
        let known = labels.filter { $0 != .unknown }
        guard !known.isEmpty else {
            return kind == "motion" ? "Motion detected" : "Something happened"
        }
        let names = known.map(\.title)
        let joined: String
        switch names.count {
        case 1: joined = names[0]
        case 2: joined = "\(names[0]) & \(names[1])"
        default: joined = names.dropLast().joined(separator: ", ") + " & " + names.last!
        }
        return "\(joined) detected"
    }
}

public struct MotionSpan: Codable, Sendable, Equatable, Hashable {
    public var startMs: UInt64
    public var endMs: UInt64
    public var peakPermille: UInt32
    public var labels: [DetectClass]

    public init(startMs: UInt64, endMs: UInt64, peakPermille: UInt32, labels: [DetectClass] = []) {
        self.startMs = startMs; self.endMs = endMs; self.peakPermille = peakPermille; self.labels = labels
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        startMs = try c.get("start_ms")
        endMs = try c.get("end_ms")
        peakPermille = try c.get("peak_permille")
        labels = try c.or("labels", [])
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("start_ms", startMs)
        try c.put("end_ms", endMs)
        try c.put("peak_permille", peakPermille)
        if !labels.isEmpty { try c.put("labels", labels) }
    }
}

/// A box around something moving (or a detected object), in fractions of the
/// whole picture (0...1 from the left and top edges).
public struct MotionBox: Codable, Sendable, Equatable, Hashable {
    public var x: Double
    public var y: Double
    public var w: Double
    public var h: Double
    public var label: DetectClass?
    public var score: Double?

    public init(x: Double, y: Double, w: Double, h: Double, label: DetectClass? = nil, score: Double? = nil) {
        self.x = x; self.y = y; self.w = w; self.h = h; self.label = label; self.score = score
    }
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
    case motionEnded(startMs: UInt64, endMs: UInt64, peakPermille: UInt32, labels: [DetectClass])
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("kind") as String {
        case "motion_started": self = .motionStarted(atMs: try c.get("at_ms"))
        case "motion_ended": self = .motionEnded(startMs: try c.get("start_ms"), endMs: try c.get("end_ms"), peakPermille: try c.get("peak_permille"), labels: try c.or("labels", []))
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .motionStarted(let at):
            try c.put("kind", "motion_started"); try c.put("at_ms", at)
        case .motionEnded(let s, let e, let p, let labels):
            try c.put("kind", "motion_ended"); try c.put("start_ms", s); try c.put("end_ms", e); try c.put("peak_permille", p)
            if !labels.isEmpty { try c.put("labels", labels) }
        case .unknown:
            try c.put("kind", "unknown")
        }
    }
}

// MARK: - Push alerts

/// Which APNs gateway a token belongs to.
public enum PushEnv: String, Codable, Sendable {
    case sandbox, production

    /// Debug builds are signed for development, so their tokens are sandbox ones.
    public static var current: PushEnv {
        #if DEBUG
            .sandbox
        #else
            .production
        #endif
    }
}

/// When this phone wants motion alerts from a camera.
public enum NotifyMode: String, Codable, Sendable, CaseIterable, Identifiable {
    case off, always, away
    case everyoneAway = "everyone_away"
    case unknown

    public var id: String { rawValue }

    public init(from decoder: Decoder) throws {
        self = NotifyMode(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

public struct NotifySettings: Codable, Sendable, Equatable {
    /// APNs device token (hex); empty for none.
    public var token: String
    public var env: PushEnv
    /// This phone's push key for the camera (32 bytes, b64u).
    public var key: String
    public var mode: NotifyMode
    /// Include a picture in alerts.
    public var images: Bool
    /// Object classes to alert on (empty: any motion).
    public var classes: [DetectClass]

    public init(token: String, env: PushEnv, key: String, mode: NotifyMode, images: Bool = true, classes: [DetectClass] = []) {
        (self.token, self.env, self.key, self.mode, self.images, self.classes) = (token, env, key, mode, images, classes)
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        token = try c.get("token")
        env = try c.get("env")
        key = try c.get("key")
        mode = try c.get("mode")
        images = try c.or("images", true)
        classes = try c.or("classes", [])
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("token", token)
        try c.put("env", env)
        try c.put("key", key)
        try c.put("mode", mode)
        try c.put("images", images)
        if !classes.isEmpty { try c.put("classes", classes) }
    }
}

/// What an alert says, sealed by the camera with this phone's push key.
public struct PushNote: Codable, Sendable, Equatable {
    public var camera: String
    public var name: String
    public var kind: String
    public var atMs: UInt64
    /// The alert's picture, kept (sealed) by the relay.
    public var img: AlertImageRef?
    /// Detected object classes for this alert (empty: generic motion).
    public var labels: [DetectClass]

    public init(camera: String, name: String, kind: String, atMs: UInt64, img: AlertImageRef? = nil, labels: [DetectClass] = []) {
        self.camera = camera; self.name = name; self.kind = kind; self.atMs = atMs; self.img = img; self.labels = labels
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        camera = try c.get("camera")
        name = try c.get("name")
        kind = try c.get("kind")
        atMs = try c.get("at_ms")
        img = try c.opt("img")
        labels = try c.or("labels", [])
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.put("camera", camera)
        try c.put("name", name)
        try c.put("kind", kind)
        try c.put("at_ms", atMs)
        try c.put("img", img)
        if !labels.isEmpty { try c.put("labels", labels) }
    }
}

/// Where an alert's picture is and the key that opens it (only inside a sealed note).
public struct AlertImageRef: Codable, Sendable, Equatable {
    public var id: String
    public var key: String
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
    /// Camera → hub: an alert for a device (the phone never sees this frame).
    case push(token: String, env: PushEnv, camera: String, payload: String)
    /// Hub → camera.
    case pushFailed(device: String, status: UInt16, reason: String, gone: Bool)
    /// Hub → camera: a device's presence report (`POST /api/presence`).
    case presence(device: String, blob: String)
    /// Camera → hub: a sealed alert picture (the phone fetches it over HTTPS).
    case alertImage(image: String, blob: String)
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
        case "push": self = .push(token: try c.get("token"), env: try c.get("env"), camera: try c.get("camera"), payload: try c.get("payload"))
        case "presence": self = .presence(device: try c.get("device"), blob: try c.get("blob"))
        case "alert_image": self = .alertImage(image: try c.get("image"), blob: try c.get("blob"))
        case "push_failed":
            self = .pushFailed(device: try c.get("device"), status: try c.get("status"), reason: try c.get("reason"), gone: try c.or("gone", false))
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
        case .push(let token, let env, let camera, let payload):
            try c.put("type", "push"); try c.put("token", token); try c.put("env", env); try c.put("camera", camera); try c.put("payload", payload)
        case .presence(let device, let blob): try c.put("type", "presence"); try c.put("device", device); try c.put("blob", blob)
        case .alertImage(let image, let blob): try c.put("type", "alert_image"); try c.put("image", image); try c.put("blob", blob)
        case .pushFailed(let device, let status, let reason, let gone):
            try c.put("type", "push_failed"); try c.put("device", device); try c.put("status", status); try c.put("reason", reason); try c.put("gone", gone)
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
    case offer(session: String, sdp: String, standby: Bool = false)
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
    /// Device → camera: where and when to send this phone push alerts.
    case notify(NotifySettings)
    case unknown

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        switch try c.get("type") as String {
        case "offer": self = .offer(session: try c.get("session"), sdp: try c.get("sdp"), standby: try c.or("standby", false))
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
        case "notify": self = .notify(try c.get("settings"))
        default: self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .offer(let s, let sdp, let standby):
            try c.put("type", "offer"); try c.put("session", s); try c.put("sdp", sdp)
            if standby { try c.put("standby", true) }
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
        case .notify(let s): try c.put("type", "notify"); try c.put("settings", s)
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
    case standby
    case listDevices
    case createInvite
    case approveJoin(requestID: String, owner: Bool)
    case denyJoin(requestID: String)
    case revokeDevice(deviceID: String)
    case setTracking(on: Bool)
    /// Privacy mode on or off; every viewer then gets `.privacy`.
    case setPrivacy(on: Bool)
    /// Owner only: developer mode (SSH as root). On needs a password
    /// (`DevMode.passwordLength` characters, no `:`). Never log it.
    case setDevMode(on: Bool, password: String?)
    /// Owner only: rename the camera (`CameraName.isValid`); every viewer then gets `.name`.
    case setName(String)
    /// Owner only: check GitHub Releases for a signed firmware update.
    case checkUpdate
    /// Owner only: download, verify, flash and reboot into a signed GitHub Release.
    case startUpdate(tag: String?)
    /// Thumbnails near these times; one `ThumbReply` each follows on the thumbs channel.
    case thumbs(req: UInt32, timesMs: [UInt64], toleranceMs: UInt64)
    /// Owner only: update smart local retention and E2E cloud backup settings.
    case setStorageConfig(StorageConfig)
    /// Query current local SD and E2E cloud storage usage.
    case getStorageStats
    /// Pin or unpin a recorded segment so smart retention protects it.
    case pinSegment(startMs: UInt64, pinned: Bool)
    // camera → device
    case ack(ok: Bool, code: ErrorCode?, message: String?)
    case state(CameraState)
    case recordings(spans: [RecordingSpan], motion: [MotionSpan], nowMs: UInt64)
    case playback(positionMs: UInt64, speed: Double, paused: Bool)
    case playbackEnded
    case motion(active: Bool)
    case privacy(on: Bool)
    /// The camera was renamed.
    case name(String)
    case motionBoxes([MotionBox])
    case viewers(live: UInt8, playback: UInt8)
    case devices(devices: [DeviceSummary], pending: [PendingJoin], you: String)
    case invite(secret: String, expiresMs: UInt64)
    case joinRequest(PendingJoin)
    case updateInfo(current: String, available: OtaRelease?, upToDate: Bool)
    case otaProgress(OtaStatus)
    case storageConfig(StorageConfig)
    case storageStats(StorageStats)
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
        case "standby": self = .standby
        case "list_devices": self = .listDevices
        case "create_invite": self = .createInvite
        case "approve_join": self = .approveJoin(requestID: try c.get("request_id"), owner: try c.or("owner", false))
        case "deny_join": self = .denyJoin(requestID: try c.get("request_id"))
        case "revoke_device": self = .revokeDevice(deviceID: try c.get("device_id"))
        case "set_tracking": self = .setTracking(on: try c.get("on"))
        case "set_privacy": self = .setPrivacy(on: try c.get("on"))
        case "set_dev_mode": self = .setDevMode(on: try c.get("on"), password: try c.opt("password"))
        case "privacy": self = .privacy(on: try c.get("on"))
        case "set_name": self = .setName(try c.get("name"))
        case "check_update": self = .checkUpdate
        case "start_update": self = .startUpdate(tag: try c.opt("tag"))
        case "name": self = .name(try c.get("name"))
        case "thumbs": self = .thumbs(req: try c.get("req"), timesMs: try c.get("times_ms"), toleranceMs: try c.get("tolerance_ms"))
        case "set_storage_config": self = .setStorageConfig(try c.get("config"))
        case "get_storage_stats": self = .getStorageStats
        case "pin_segment": self = .pinSegment(startMs: try c.get("start_ms"), pinned: try c.get("pinned"))
        case "ack": self = .ack(ok: try c.get("ok"), code: try c.opt("code"), message: try c.opt("message"))
        case "state": self = .state(try c.get("state"))
        case "recordings": self = .recordings(spans: try c.get("spans"), motion: try c.get("motion"), nowMs: try c.get("now_ms"))
        case "playback": self = .playback(positionMs: try c.get("position_ms"), speed: try c.get("speed"), paused: try c.get("paused"))
        case "playback_ended": self = .playbackEnded
        case "motion": self = .motion(active: try c.get("active"))
        case "motion_boxes": self = .motionBoxes(try c.get("boxes"))
        case "viewers": self = .viewers(live: try c.get("live"), playback: try c.get("playback"))
        case "devices": self = .devices(devices: try c.get("devices"), pending: try c.get("pending"), you: try c.get("you"))
        case "invite": self = .invite(secret: try c.get("secret"), expiresMs: try c.get("expires_ms"))
        case "join_request": self = .joinRequest(try c.get("request"))
        case "update_info": self = .updateInfo(current: try c.get("current"), available: try c.opt("available"), upToDate: try c.get("up_to_date"))
        case "ota_progress": self = .otaProgress(try c.get("status"))
        case "storage_config": self = .storageConfig(try c.get("config"))
        case "storage_stats": self = .storageStats(try c.get("stats"))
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
        case .standby: try c.put("type", "standby")
        case .listDevices: try c.put("type", "list_devices")
        case .createInvite: try c.put("type", "create_invite")
        case .approveJoin(let r, let o): try c.put("type", "approve_join"); try c.put("request_id", r); try c.put("owner", o)
        case .denyJoin(let r): try c.put("type", "deny_join"); try c.put("request_id", r)
        case .revokeDevice(let d): try c.put("type", "revoke_device"); try c.put("device_id", d)
        case .setTracking(let on): try c.put("type", "set_tracking"); try c.put("on", on)
        case .setPrivacy(let on): try c.put("type", "set_privacy"); try c.put("on", on)
        case .setDevMode(let on, let password): try c.put("type", "set_dev_mode"); try c.put("on", on); try c.put("password", password)
        case .privacy(let on): try c.put("type", "privacy"); try c.put("on", on)
        case .setName(let n): try c.put("type", "set_name"); try c.put("name", n)
        case .checkUpdate: try c.put("type", "check_update")
        case .startUpdate(let tag): try c.put("type", "start_update"); try c.put("tag", tag)
        case .name(let n): try c.put("type", "name"); try c.put("name", n)
        case .thumbs(let r, let t, let tol): try c.put("type", "thumbs"); try c.put("req", r); try c.put("times_ms", t); try c.put("tolerance_ms", tol)
        case .setStorageConfig(let cfg): try c.put("type", "set_storage_config"); try c.put("config", cfg)
        case .getStorageStats: try c.put("type", "get_storage_stats")
        case .pinSegment(let s, let p): try c.put("type", "pin_segment"); try c.put("start_ms", s); try c.put("pinned", p)
        case .ack(let ok, let code, let m): try c.put("type", "ack"); try c.put("ok", ok); try c.put("code", code); try c.put("message", m)
        case .state(let s): try c.put("type", "state"); try c.put("state", s)
        case .recordings(let s, let m, let now): try c.put("type", "recordings"); try c.put("spans", s); try c.put("motion", m); try c.put("now_ms", now)
        case .playback(let p, let s, let paused):
            try c.put("type", "playback"); try c.put("position_ms", p); try c.put("speed", s); try c.put("paused", paused)
        case .playbackEnded: try c.put("type", "playback_ended")
        case .motion(let a): try c.put("type", "motion"); try c.put("active", a)
        case .motionBoxes(let b): try c.put("type", "motion_boxes"); try c.put("boxes", b)
        case .viewers(let l, let p): try c.put("type", "viewers"); try c.put("live", l); try c.put("playback", p)
        case .devices(let d, let p, let you): try c.put("type", "devices"); try c.put("devices", d); try c.put("pending", p); try c.put("you", you)
        case .invite(let s, let e): try c.put("type", "invite"); try c.put("secret", s); try c.put("expires_ms", e)
        case .joinRequest(let r): try c.put("type", "join_request"); try c.put("request", r)
        case .updateInfo(let current, let available, let upToDate):
            try c.put("type", "update_info"); try c.put("current", current); try c.put("available", available); try c.put("up_to_date", upToDate)
        case .otaProgress(let s): try c.put("type", "ota_progress"); try c.put("status", s)
        case .storageConfig(let cfg): try c.put("type", "storage_config"); try c.put("config", cfg)
        case .storageStats(let stats): try c.put("type", "storage_stats"); try c.put("stats", stats)
        case .unknown: try c.put("type", "unknown")
        }
    }
}

// MARK: - Thumbnails

/// One binary message on the thumbs data channel (wb-proto `ThumbReply`):
/// `ver u8 (1) | status u8 (0 picture, 1 none) | flags u8 (bit0 motion) | pad |
/// req u32 | asked_ms u64 | wall_ms u64 | JPEG…`, little-endian.
public struct ThumbReply: Sendable, Equatable {
    public static let maxTimes = 64
    public var req: UInt32
    public var askedMs: UInt64
    public var wallMs: UInt64
    public var motion: Bool
    /// nil: nothing near that time.
    public var jpeg: Data?

    public init?(_ data: Data) {
        guard data.count >= 24 else { return nil }
        let header: (ver: UInt8, status: UInt8, flags: UInt8, req: UInt32, askedMs: UInt64, wallMs: UInt64) = data.withUnsafeBytes { raw in
            func le64(_ off: Int) -> UInt64 {
                var v: UInt64 = 0
                for i in 0..<8 { v |= UInt64(raw[off + i]) << (8 * i) }
                return v
            }
            func le32(_ off: Int) -> UInt32 {
                var v: UInt32 = 0
                for i in 0..<4 { v |= UInt32(raw[off + i]) << (8 * i) }
                return v
            }
            return (raw[0], raw[1], raw[2], le32(4), le64(8), le64(16))
        }
        guard header.ver == 1, header.status <= 1 else { return nil }
        req = header.req
        askedMs = header.askedMs
        wallMs = header.wallMs
        motion = header.flags & 1 != 0
        jpeg = header.status == 0 ? data.subdata(in: (data.startIndex + 24)..<data.endIndex) : nil
    }
}

/// Camera names (`ControlMsg.setName`), as the camera checks them
/// (wb-proto `check_camera_name`).
public enum CameraName {
    public static let maxLength = 32

    /// Trimmed, or nil if the camera would refuse it.
    public static func clean(_ name: String) -> String? {
        let n = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !n.isEmpty, n.unicodeScalars.count <= maxLength,
              !n.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else { return nil }
        return n
    }
}

/// Developer mode (`ControlMsg.setDevMode`): limits the camera enforces.
public enum DevMode {
    public static let passwordLength = 12...128
}
