import Foundation
import Observation
import UIKit
import WhiteboxKit

/// App-wide state: this iPhone's keys, its paired cameras, their sessions.
@Observable
final class AppModel {
    private(set) var keys: (any DeviceKeys)?
    private(set) var keyError: String?
    private(set) var cameras: [PairedCamera] = []
    private(set) var sessions: [String: CameraSession] = [:]
    /// A pairing or join link to act on (scanned, pasted or opened).
    var pendingLink: WhiteboxLink?
    /// The camera whose screen is showing (navigation).
    var path: [String] = []
    var removedNotice: String?

    var deviceName: String {
        didSet { UserDefaults.standard.set(deviceName, forKey: "deviceName") }
    }

    init() {
        deviceName = UserDefaults.standard.string(forKey: "deviceName") ?? "iPhone"
        do {
            keys = try IdentityStore.loadOrCreate()
        } catch {
            keyError = error.localizedDescription
        }
        cameras = CameraStore.load()
        rebuildSessions()
        let alerts = Alerts.shared
        alerts.updateTargets(cameras, deviceID: keys?.id)
        alerts.onSettingsChanged = { [weak self] in
            guard let self else { return }
            for s in sessions.values { s.sendNotify() }
        }
        alerts.onOpenCamera = { [weak self] id in
            guard let self, cameras.contains(where: { $0.id == id }) else { return }
            path = [id]
        }
        // One camera: open straight into its live view.
        if cameras.count == 1 { path = [cameras[0].id] }
    }

    var hardwareBacked: Bool { IdentityStore.isHardwareBacked }

    /// The device as cameras see it.
    var deviceInfo: DeviceInfo? {
        guard let keys else { return nil }
        return DeviceInfo(id: keys.id, name: deviceName, model: Self.model, sigPub: keys.sigPub.base64URL, kemPub: keys.kemPub.base64URL)
    }

    static let model: String = {
        var u = utsname()
        uname(&u)
        return withUnsafeBytes(of: &u.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }()

    func session(_ id: String) -> CameraSession? { sessions[id] }

    private func rebuildSessions() {
        guard let keys else { return }
        var next: [String: CameraSession] = [:]
        for c in cameras {
            if let s = sessions[c.id], s.paired == c {
                next[c.id] = s
            } else if let s = try? CameraSession(paired: c, keys: keys) {
                let id = c.id
                s.onRevoked = { [weak self] in self?.forget(id, removed: true) }
                s.notifySettings = { Alerts.shared.settings(for: id) }
                s.onNotifySent = { Alerts.shared.settingsDelivered(camera: id) }
                next[c.id] = s
            }
        }
        for (id, s) in sessions where next[id] == nil { s.deactivate() }
        sessions = next
    }

    func add(_ camera: PairedCamera) {
        cameras.removeAll { $0.id == camera.id }
        cameras.append(camera)
        try? CameraStore.save(cameras)
        rebuildSessions()
        Alerts.shared.updateTargets(cameras, deviceID: keys?.id)
        sessions[camera.id]?.activate()
        path = [camera.id]
    }

    /// Forget a camera on this phone (after it removed us, or by choice).
    func forget(_ id: String, removed: Bool = false) {
        let name = cameras.first { $0.id == id }?.camera.name ?? "the camera"
        cameras.removeAll { $0.id == id }
        try? CameraStore.save(cameras)
        path.removeAll { $0 == id }
        rebuildSessions()
        Alerts.shared.updateTargets(cameras, deviceID: keys?.id)
        if removed { removedNotice = "This iPhone was removed from \(name)." }
    }

    func open(url: URL) {
        if let link = WhiteboxLink(url: url) { pendingLink = link }
    }

    // App in the foreground: keep hubs connected for presence and requests.
    func setActive(_ active: Bool) {
        for s in sessions.values {
            if active { s.activate() } else { s.deactivate() }
        }
    }
}
