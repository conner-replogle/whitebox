// In-memory ring buffer of app, WebRTC, hub, playback, cloud and alert debug
// events, plus structured diagnostics builder for submitting feedback reports
// to the Whitebox Worker (Cloudflare D1). Never includes encryption keys,
// passwords, or media frames.
import Foundation
import Network
import UIKit
import WhiteboxKit
import os

nonisolated struct DebugLogEntry: Codable, Sendable {
    /// Epoch milliseconds.
    let t: UInt64
    /// Level: "D", "I", "W", "E".
    let l: String
    /// Subsystem: "webrtc", "hub", "playback", "cloud", "alerts", "app".
    let c: String
    /// Message text.
    let m: String
}

nonisolated final class DebugLog: @unchecked Sendable {
    static let shared = DebugLog()

    private static let maxEntries = 600
    private let lock = OSAllocatedUnfairLock<[DebugLogEntry]>(initialState: [])

    private init() {}

    static func log(_ level: String, _ category: String, _ message: String) {
        let entry = DebugLogEntry(
            t: UInt64(Date().timeIntervalSince1970 * 1000),
            l: level,
            c: category,
            m: message
        )
        shared.lock.withLock { buf in
            buf.append(entry)
            if buf.count > Self.maxEntries {
                buf.removeFirst(buf.count - Self.maxEntries)
            }
        }
    }

    static func info(_ category: String, _ message: String) { log("I", category, message) }
    static func warn(_ category: String, _ message: String) { log("W", category, message) }
    static func error(_ category: String, _ message: String) { log("E", category, message) }
    static func debug(_ category: String, _ message: String) { log("D", category, message) }

    func snapshot() -> [DebugLogEntry] {
        lock.withLock { $0 }
    }

    var count: Int {
        lock.withLock { $0.count }
    }
}

// MARK: - Diagnostics Payload & Submission

struct FeedbackCameraSnapshot: Codable, Sendable {
    var id: String
    var hubID: String
    var name: String
    var status: String
    var message: String?
    var online: Bool?
    var mode: String
    var isCloudPlayback: Bool
    var controlReady: Bool
    var hasLocalSpans: Int
    var cloudSegmentsCount: Int
    var playbackPosMs: Double?
    var playbackSpeed: Double?
    var playbackPaused: Bool?
    var bitrateKbps: Double?
    var fps: Double?
    var resolution: String?
    var latencyMs: Double?
    var rttMs: Double?
    var jitterBufferMs: Double?
    var localUsedBytes: UInt64?
    var localCapBytes: UInt64?
    var localFreeBytes: UInt64?
    var localUsingSpool: Bool?
    var cloudEnabled: Bool?
    var cloudMode: String?
    var cloudUsedBytes: UInt64?
    var cloudQuotaBytes: UInt64?
    var lastNotice: String?
}

struct FeedbackPresenceSnapshot: Codable, Sendable {
    var homeConfigured: Bool
    var isHome: Bool?
    var locationAuth: Int32
    var preciseLocation: Bool
    var lastPresenceError: String?
}

struct FeedbackDiagnosticsPayload: Codable, Sendable {
    var collectedMs: UInt64
    var presence: FeedbackPresenceSnapshot?
    var cameras: [FeedbackCameraSnapshot]
    var logs: [DebugLogEntry]
}

struct FeedbackRequestBody: Codable, Sendable {
    var category: String
    var message: String
    var camera_id: String?
    var camera_name: String?
    var app_version: String?
    var ios_version: String?
    var device_model: String?
    var network_type: String?
    var diagnostics: FeedbackDiagnosticsPayload?
}

struct FeedbackResponseBody: Codable, Sendable {
    var id: String
    var created_ms: UInt64
}

enum FeedbackCategory: String, CaseIterable, Identifiable {
    case bug, playback, connectivity, feature, other

    var id: String { rawValue }
    var label: String {
        switch self {
        case .bug: "Bug"
        case .playback: "Playback"
        case .connectivity: "Connectivity"
        case .feature: "Feature Request"
        case .other: "Other"
        }
    }
}

enum FeedbackClient {
    @MainActor
    static func currentDeviceModel() -> String {
        var sysinfo = utsname()
        uname(&sysinfo)
        let machine = withUnsafePointer(to: &sysinfo.machine) {
            $0.withMemoryRebound(to: CChar.self, capacity: 1) { String(validatingCString: $0) }
        }
        return machine ?? UIDevice.current.model
    }

    @MainActor
    static func appVersionString() -> String {
        let v = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        let b = Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?"
        return "\(v) (\(b))"
    }

    @MainActor
    static func collectDiagnostics(model: AppModel, includeLogs: Bool) -> FeedbackDiagnosticsPayload {
        let cams: [FeedbackCameraSnapshot] = model.cameras.compactMap { paired -> FeedbackCameraSnapshot? in
            guard let s = model.session(paired.id) else { return nil }
            let st = s.stats
            let stor = s.storageStats
            let cfg = s.state?.storage
            return FeedbackCameraSnapshot(
                id: paired.id,
                hubID: paired.camera.hubID,
                name: s.name,
                status: String(describing: s.status),
                message: s.message,
                online: s.online,
                mode: String(describing: s.mode),
                isCloudPlayback: s.isCloudPlayback,
                controlReady: s.controlReady,
                hasLocalSpans: s.recordings?.spans.count ?? 0,
                cloudSegmentsCount: s.cloudSegments.count,
                playbackPosMs: s.playback?.position(at: Date()),
                playbackSpeed: s.playback?.speed,
                playbackPaused: s.playback?.paused,
                bitrateKbps: st?.kbps,
                fps: st?.fps,
                resolution: st.flatMap { s in s.width.flatMap { w in s.height.map { "\(w)x\($0)" } } },
                latencyMs: st?.latencyMs,
                rttMs: st?.rttMs,
                jitterBufferMs: st?.jitterBufferMs,
                localUsedBytes: stor?.localUsedBytes,
                localCapBytes: stor?.localBudgetBytes,
                localFreeBytes: stor?.localFreeBytes,
                localUsingSpool: stor?.localUsingSpool,
                cloudEnabled: cfg?.cloudEnabled,
                cloudMode: cfg?.cloudMode.rawValue,
                cloudUsedBytes: stor?.cloudUsedBytes ?? s.cloudUsage?.cameras.first(where: { $0.camera == paired.camera.hubID })?.usedBytes,
                cloudQuotaBytes: stor?.cloudQuotaBytes ?? s.cloudUsage?.cameras.first(where: { $0.camera == paired.camera.hubID })?.quotaBytes,
                lastNotice: s.notice?.text
            )
        }
        let alerts = Alerts.shared
        let presence = FeedbackPresenceSnapshot(
            homeConfigured: alerts.home != nil,
            isHome: alerts.isHome,
            locationAuth: alerts.locationAuth.rawValue,
            preciseLocation: alerts.hasPreciseLocation,
            lastPresenceError: alerts.lastPresenceError
        )
        return FeedbackDiagnosticsPayload(
            collectedMs: UInt64(Date().timeIntervalSince1970 * 1000),
            presence: presence,
            cameras: cams,
            logs: includeLogs ? DebugLog.shared.snapshot() : []
        )
    }

    @MainActor
    static func submit(
        model: AppModel,
        camera: PairedCamera?,
        category: FeedbackCategory,
        message: String,
        includeDiagnostics: Bool
    ) async throws -> FeedbackResponseBody {
        guard let keys = model.keys else {
            throw CameraError.camera("Device identity keys are not ready.")
        }
        guard let authCam = camera ?? model.cameras.first else {
            throw CameraError.camera("Pair at least one camera before sending feedback.")
        }
        let server = authCam.server
        var comps = URLComponents(url: server.appendingPathComponent("api/feedback"), resolvingAgainstBaseURL: false)!
        comps.queryItems = [URLQueryItem(name: "camera", value: authCam.camera.hubID)]
        var req = URLRequest(url: comps.url!)
        req.httpMethod = "POST"
        req.timeoutInterval = 20
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let token = try HubAuth.token(keys: keys, camera: authCam.camera.hubID, purpose: .cloud)
        req.setValue("Whitebox \(token)", forHTTPHeaderField: "Authorization")

        let diag = includeDiagnostics ? collectDiagnostics(model: model, includeLogs: true) : nil
        let body = FeedbackRequestBody(
            category: category.rawValue,
            message: message.trimmingCharacters(in: .whitespacesAndNewlines),
            camera_id: camera?.id,
            camera_name: camera?.camera.name,
            app_version: appVersionString(),
            ios_version: UIDevice.current.systemVersion,
            device_model: currentDeviceModel(),
            network_type: model.networkType,
            diagnostics: diag
        )
        req.httpBody = try JSONEncoder().encode(body)
        let (data, resp) = try await URLSession.shared.data(for: req)
        guard let http = resp as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
            let msg = String(data: data, encoding: .utf8) ?? "Server error"
            throw CameraError.camera("Could not send feedback (\( (resp as? HTTPURLResponse)?.statusCode ?? 0 )): \(msg)")
        }
        return try JSONDecoder().decode(FeedbackResponseBody.self, from: data)
    }
}
