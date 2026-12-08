import Foundation
import Network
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
    private(set) var networkType: String = "unknown"
    @ObservationIgnored private let pathMonitor = NWPathMonitor()
    @ObservationIgnored private var lastInterfaces: Set<NWInterface.InterfaceType>?
    @ObservationIgnored private var networkSatisfied = true
    @ObservationIgnored private var isForeground = false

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
        alerts.onOpenCamera = { [weak self] id, alertAtMs in
            guard let self, cameras.contains(where: { $0.id == id }) else { return }
            if let atMs = alertAtMs {
                sessions[id]?.requestAlertPlayback(at: atMs)
            }
            path = [id]
        }
        // One camera: open straight into its live view.
        if cameras.count == 1 { path = [cameras[0].id] }
        startNetworkMonitor()
    }

    /// Detect Wi-Fi ↔ Cellular transitions and offline → online recoveries so
    /// wedged hub sockets reconnect immediately instead of waiting for backoff
    /// or the 45 s keepalive timeout.
    private func startNetworkMonitor() {
        pathMonitor.pathUpdateHandler = { [weak self] path in
            let satisfied = path.status == .satisfied
            let types = Set(path.availableInterfaces.map(\.type))
            let netName: String = if !satisfied {
                "offline"
            } else if path.usesInterfaceType(.wifi) {
                "wifi"
            } else if path.usesInterfaceType(.cellular) {
                "cellular"
            } else if path.usesInterfaceType(.wiredEthernet) {
                "ethernet"
            } else {
                "other"
            }
            Task { @MainActor [weak self] in
                guard let self else { return }
                if self.networkType != netName {
                    DebugLog.info("app", "Network changed: \(self.networkType) -> \(netName)")
                    self.networkType = netName
                }
                if !satisfied {
                    self.networkSatisfied = false
                    return
                }
                let wasSatisfied = self.networkSatisfied
                self.networkSatisfied = true
                let prev = self.lastInterfaces
                self.lastInterfaces = types
                let recovered = !wasSatisfied
                let switched = prev != nil && prev != types
                guard self.isForeground, recovered || switched else { return }
                for s in self.sessions.values { s.networkChanged() }
            }
        }
        pathMonitor.start(queue: DispatchQueue(label: "sh.whitebox.netmon", qos: .utility))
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
                s.onRenamed = { [weak self] p in self?.renamed(p) }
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

    /// The camera's name changed: keep it. The session already has it, so it
    /// stays connected (`rebuildSessions` compares the whole camera).
    private func renamed(_ p: PairedCamera) {
        guard let i = cameras.firstIndex(where: { $0.id == p.id }), cameras[i] != p else { return }
        cameras[i] = p
        try? CameraStore.save(cameras)
    }

    /// Remove a camera: take this iPhone off it (the camera stops trusting
    /// it), then forget it here. Throws if the camera couldn't be told (it is
    /// offline, or refused); `forget` then removes it from this iPhone only.
    func remove(_ id: String) async throws {
        leaving.insert(id)
        defer { leaving.remove(id) }
        if let s = sessions[id] {
            try await s.leave()
        }
        forget(id)
    }

    /// Cameras being removed from here: their "you were removed" is expected.
    private var leaving: Set<String> = []

    /// Forget a camera on this phone (after it removed us, or by choice).
    func forget(_ id: String, removed: Bool = false) {
        // Already gone (e.g. its "you were removed" after we removed it).
        guard let name = cameras.first(where: { $0.id == id })?.camera.name else { return }
        cameras.removeAll { $0.id == id }
        try? CameraStore.save(cameras)
        path.removeAll { $0 == id }
        rebuildSessions()
        Alerts.shared.updateTargets(cameras, deviceID: keys?.id)
        if removed, !leaving.contains(id) { removedNotice = "This iPhone was removed from \(name)." }
    }

    func open(url: URL) {
        if let link = WhiteboxLink(url: url) { pendingLink = link }
    }

    // App in the foreground: keep hubs connected for presence and requests.
    func setActive(_ active: Bool) {
        isForeground = active
        for s in sessions.values {
            if active { s.activate() } else { s.deactivate() }
        }
    }
}
