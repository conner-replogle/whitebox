// Motion alerts and "smart" quiet-at-home.
//
// * Push: the app asks for permission, registers with APNs, and gives each
//   camera (sealed, on every hub connect) its token, a push key made for that
//   camera, and when this phone wants alerts. The camera decides, seals the
//   alert, and the relay hands Apple ciphertext the WhiteboxNotify extension
//   opens (docs/security.md, "Push alerts").
// * Home: an optional geofence (CLMonitor). Entering or leaving it tells each
//   camera, sealed with a key derived from its push key, over
//   `POST /api/presence`, because a geofence usually wakes the app while the
//   phone is locked, when the Secure Enclave keys can't sign. So everything
//   this needs (targets, keys, the device id) is readable after first unlock.
import CoreLocation
import Foundation
import Observation
import UIKit
import UserNotifications
import WhiteboxKit

/// A home location: alerts can be quiet while this phone (or anyone) is in it.
struct HomePlace: Codable, Equatable {
    var latitude: Double
    var longitude: Double
    var radius: Double
    var coordinate: CLLocationCoordinate2D { CLLocationCoordinate2D(latitude: latitude, longitude: longitude) }
}

/// Where to send presence: one paired camera (no secrets, so it is kept in
/// UserDefaults, which a locked phone can read).
struct PresenceTarget: Codable, Equatable {
    var server: URL
    var hubID: String
    var cameraID: String
}

@Observable
final class Alerts: NSObject {
    static let shared = Alerts()

    static let defaultMode: NotifyMode = .everyoneAway
    static let homeRadius: Double = 150

    private(set) var permission: UNAuthorizationStatus = .notDetermined
    private(set) var token: String?
    private(set) var modes: [String: NotifyMode]
    private(set) var alertClasses: [String: [DetectClass]]
    private(set) var home: HomePlace?
    /// From the geofence; nil when there's no home or it hasn't said yet.
    private(set) var isHome: Bool?
    private(set) var locationAuth: CLAuthorizationStatus
    private(set) var preciseLocation: Bool
    private(set) var locating = false
    private(set) var lastPresenceError: String?
    var error: String?

    /// Settings changed: AppModel re-sends them to every connected camera.
    @ObservationIgnored var onSettingsChanged: (() -> Void)?
    /// An alert was tapped: `(cameraID, alertTimestampMs)`.
    @ObservationIgnored var onOpenCamera: ((String, UInt64?) -> Void)?
    /// The camera whose live view is on screen (its alerts aren't shown as banners).
    @ObservationIgnored var watching: String?

    private let defaults = UserDefaults.standard
    private let location = CLLocationManager()
    /// Keeps Core Location's always-authorization session alive across launches
    /// (required on iOS 18+ for background `CLMonitor` wakeups).
    @ObservationIgnored private var serviceSession: CLServiceSession?
    /// The one home monitor. CLMonitor allows a single live instance per
    /// name (a second one crashes), so it is made once and reused.
    @ObservationIgnored private var monitorReady: Task<CLMonitor, Never>?
    @ObservationIgnored private var reconcileTask: Task<Void, Never>?

    private enum Key {
        static let token = "alerts.apnsToken"
        static let modes = "alerts.modes"
        static let home = "alerts.home"
        static let isHome = "alerts.isHome"
        static let targets = "alerts.targets"
        static let device = "alerts.deviceID"
        static let presenceSent = "alerts.presenceSent"
        static let images = "alerts.images"
        static let classes = "alerts.classes"
    }

    override private init() {
        token = defaults.string(forKey: Key.token)
        modes = ((defaults.dictionary(forKey: Key.modes) as? [String: String]) ?? [:]).compactMapValues(NotifyMode.init(rawValue:))
        alertClasses = ((defaults.dictionary(forKey: Key.classes) as? [String: [String]]) ?? [:])
            .mapValues { $0.compactMap(DetectClass.init(rawValue:)).filter { $0 != .unknown } }
        let place = defaults.data(forKey: Key.home).flatMap { try? JSONDecoder().decode(HomePlace.self, from: $0) }
        home = place
        isHome = place == nil ? nil : defaults.object(forKey: Key.isHome) as? Bool
        locationAuth = location.authorizationStatus
        preciseLocation = location.accuracyAuthorization == .fullAccuracy
        super.init()
        location.delegate = self
    }

    // MARK: launch

    /// At launch (also a background launch for a geofence event).
    func start() {
        UNUserNotificationCenter.current().delegate = self
        startMonitoring(replace: false)
        Task { await refreshPermission() }
    }

    /// The app came to the foreground.
    func becameActive() {
        Task { await refreshPermission() }
        locationAuth = location.authorizationStatus
        preciseLocation = location.accuracyAuthorization == .fullAccuracy
        if home != nil {
            startMonitoring(replace: false)
            reconcilePresence()
        }
        // A report may have been lost (no network when the geofence fired);
        // send it again now and then, or right away if the last attempt failed.
        if let isHome, lastPresenceError != nil || Date().timeIntervalSince1970 - defaults.double(forKey: Key.presenceSent) > 3600 {
            sendPresence(isHome)
        }
    }

    // MARK: push permission and token

    func refreshPermission() async {
        let status = await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
        let changed = status != permission
        permission = status
        if status == .authorized || status == .provisional || status == .ephemeral {
            UIApplication.shared.registerForRemoteNotifications()
        }
        if changed { onSettingsChanged?() }
    }

    func requestPermission() async {
        do {
            _ = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])
        } catch {
            self.error = error.localizedDescription
        }
        await refreshPermission()
    }

    func didRegister(token data: Data) {
        let hex = data.map { String(format: "%02x", $0) }.joined()
        guard hex != token else { return }
        token = hex
        defaults.set(hex, forKey: Key.token)
        onSettingsChanged?()
    }

    func didFailToRegister(_ error: Error) {
        print("whitebox: APNs registration failed: \(error)")
    }

    var allowed: Bool { permission == .authorized || permission == .provisional || permission == .ephemeral }

    // MARK: per-camera settings

    func mode(_ camera: String) -> NotifyMode { modes[camera] ?? Self.defaultMode }

    /// Alerts carry a picture of what moved (fetched, sealed, from the relay).
    var images: Bool {
        get {
            access(keyPath: \.images)
            return defaults.object(forKey: Key.images) as? Bool ?? true
        }
        set {
            withMutation(keyPath: \.images) { defaults.set(newValue, forKey: Key.images) }
            onSettingsChanged?()
        }
    }

    func setMode(_ mode: NotifyMode, for camera: String) {
        modes[camera] = mode
        defaults.set(modes.mapValues(\.rawValue), forKey: Key.modes)
        onSettingsChanged?()
    }

    /// Object classes to alert on for `camera` (empty: alert on any motion).
    func classes(_ camera: String) -> [DetectClass] { alertClasses[camera] ?? [] }

    func setClass(_ cls: DetectClass, enabled: Bool, for camera: String) {
        var list = alertClasses[camera] ?? []
        if enabled {
            if !list.contains(cls) { list.append(cls) }
        } else {
            list.removeAll { $0 == cls }
        }
        alertClasses[camera] = list.isEmpty ? nil : list
        defaults.set(alertClasses.mapValues { $0.map(\.rawValue) }, forKey: Key.classes)
        onSettingsChanged?()
    }

    /// What to tell `camera` (nil if this phone can't make a push key).
    func settings(for camera: String) -> NotifySettings? {
        guard let key = try? PushKeys.keyOrCreate(camera: camera) else { return nil }
        // Without permission (or a token yet) the camera gets no token: it
        // sends nothing, but still learns the push key for presence.
        let token = allowed ? (self.token ?? "") : ""
        return NotifySettings(
            token: token,
            env: .current,
            key: key.base64URL,
            mode: mode(camera),
            images: images,
            classes: classes(camera)
        )
    }

    /// A camera just got our settings: it can now read our presence.
    func settingsDelivered(camera: String) {
        guard let isHome else { return }
        Task {
            // Let the camera open the settings first (they travel separately).
            try? await Task.sleep(for: .seconds(2))
            sendPresence(isHome, only: camera)
        }
    }

    /// The paired cameras, kept where a locked phone can read them.
    func updateTargets(_ cameras: [PairedCamera], deviceID: String?) {
        let targets = cameras.map { PresenceTarget(server: $0.server, hubID: $0.camera.hubID, cameraID: $0.id) }
        defaults.set(try? JSONEncoder().encode(targets), forKey: Key.targets)
        // The notification extension fetches alert pictures from each camera's relay.
        PushRelays.set(Dictionary(targets.map { ($0.cameraID, PushRelay(server: $0.server, hubID: $0.hubID)) }) { a, _ in a })
        if let deviceID { defaults.set(deviceID, forKey: Key.device) }
        let ids = Set(cameras.map(\.id))
        if modes.keys.contains(where: { !ids.contains($0) }) {
            modes = modes.filter { ids.contains($0.key) }
            defaults.set(modes.mapValues(\.rawValue), forKey: Key.modes)
        }
        if alertClasses.keys.contains(where: { !ids.contains($0) }) {
            alertClasses = alertClasses.filter { ids.contains($0.key) }
            defaults.set(alertClasses.mapValues { $0.map(\.rawValue) }, forKey: Key.classes)
        }
        for camera in PushKeys.all().keys where !ids.contains(camera) {
            PushKeys.remove(camera: camera)
        }
    }

    private var targets: [PresenceTarget] {
        defaults.data(forKey: Key.targets).flatMap { try? JSONDecoder().decode([PresenceTarget].self, from: $0) } ?? []
    }

    // MARK: home

    var hasAlwaysLocation: Bool { locationAuth == .authorizedAlways }
    var hasPreciseLocation: Bool { preciseLocation }

    /// Keep a `CLServiceSession(authorization: .always)` alive whenever Home is
    /// configured so iOS 18+ delivers `CLMonitor` geofence wakeups in the background.
    private func ensureServiceSession() {
        guard home != nil else { return }
        if serviceSession == nil {
            serviceSession = CLServiceSession(authorization: .always)
        }
    }

    private struct LocationFix: Sendable {
        let latitude: Double
        let longitude: Double
        let accuracy: Double
    }

    /// Make where this phone is now its home.
    func setHomeHere() async {
        error = nil
        if location.authorizationStatus == .notDetermined { location.requestWhenInUseAuthorization() }
        locating = true
        defer { locating = false }
        do {
            let found = try await locateOnce(timeoutSeconds: 15)
            guard let found else {
                if error == nil {
                    error = "Couldn't get a precise location fix. Try again near a window or outdoors."
                }
                return
            }
            let place = HomePlace(latitude: found.latitude, longitude: found.longitude, radius: Self.homeRadius)
            home = place
            defaults.set(try? JSONEncoder().encode(place), forKey: Key.home)
            // Geofence events in the background need "Always" + an active CLServiceSession.
            ensureServiceSession()
            location.requestAlwaysAuthorization()
            DebugLog.info("alerts", "Home set (accuracy \(Int(found.accuracy))m)")
            setPresence(true, force: true)
            startMonitoring(replace: true)
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// Wait for one reasonably accurate location fix, up to `timeoutSeconds`.
    private func locateOnce(timeoutSeconds: Double) async throws -> LocationFix? {
        let fetch = Task<LocationFix?, Error> {
            for try await update in CLLocationUpdate.liveUpdates() {
                if Task.isCancelled { return nil }
                if update.authorizationDenied || update.authorizationDeniedGlobally {
                    self.error = "Allow Whitebox to use your location in Settings to set a home."
                    return nil
                }
                if update.accuracyLimited {
                    self.error = "Turn on Precise Location for Whitebox in Settings so Home detection works."
                    return nil
                }
                if let l = update.location, l.horizontalAccuracy >= 0, l.horizontalAccuracy < 100 {
                    return LocationFix(
                        latitude: l.coordinate.latitude,
                        longitude: l.coordinate.longitude,
                        accuracy: l.horizontalAccuracy
                    )
                }
            }
            return nil
        }
        let timeout = Task {
            try? await Task.sleep(for: .seconds(timeoutSeconds))
            fetch.cancel()
        }
        defer {
            timeout.cancel()
            fetch.cancel()
        }
        do {
            return try await fetch.value
        } catch is CancellationError {
            return nil
        }
    }

    func clearHome() {
        reconcileTask?.cancel()
        reconcileTask = nil
        serviceSession?.invalidate()
        serviceSession = nil
        if home != nil {
            let monitor = monitor()
            Task { await monitor.value.remove("home") }
        }
        home = nil
        defaults.removeObject(forKey: Key.home)
        // No home: count as away, so alerts aren't held back.
        setPresence(false, force: true)
        isHome = nil
        lastPresenceError = nil
        defaults.removeObject(forKey: Key.isHome)
    }

    /// Letters and digits only: CLMonitor throws on anything else.
    private static let monitorName = "WhiteboxHome"

    /// The shared monitor, made (and its events followed) on first use.
    private func monitor() -> Task<CLMonitor, Never> {
        if let monitorReady { return monitorReady }
        let ready = Task { await CLMonitor(Self.monitorName) }
        monitorReady = ready
        Task { [weak self] in
            let monitor = await ready.value
            do {
                for try await event in await monitor.events where event.identifier == "home" {
                    let stateName = switch event.state {
                    case .satisfied: "home"
                    case .unsatisfied: "away"
                    default: "unknown(\(event.state.rawValue))"
                    }
                    DebugLog.info("alerts", "Geofence event: \(stateName)")
                    switch event.state {
                    case .satisfied: self?.setPresence(true)
                    case .unsatisfied: self?.setPresence(false)
                    default: break
                    }
                }
            } catch {
                DebugLog.warn("alerts", "Home monitor error: \(error.localizedDescription)")
                print("whitebox: home monitor: \(error)")
            }
        }
        return ready
    }

    /// Watch the home geofence. When `replace` is false (normal/background launch),
    /// keep an existing matching condition intact so pending/last geofence events
    /// are never clobbered by a stale cached assumption.
    private func startMonitoring(replace: Bool) {
        guard let home else { return }
        ensureServiceSession()
        let assumed: CLMonitor.Event.State = isHome == true ? .satisfied : .unsatisfied
        let monitor = monitor()
        Task { [weak self] in
            let m = await monitor.value
            let wanted = CLMonitor.CircularGeographicCondition(center: home.coordinate, radius: home.radius)
            if !replace,
               let record = await m.record(for: "home"),
               let existing = record.condition as? CLMonitor.CircularGeographicCondition,
               abs(existing.center.latitude - home.latitude) < 1e-6,
               abs(existing.center.longitude - home.longitude) < 1e-6,
               abs(existing.radius - home.radius) < 1
            {
                switch record.lastEvent.state {
                case .satisfied: self?.setPresence(true)
                case .unsatisfied: self?.setPresence(false)
                default: break
                }
                return
            }
            await m.add(wanted, identifier: "home", assuming: assumed)
        }
    }

    /// Reconcile `isHome` in the foreground against both `CLMonitor`'s last event
    /// and a live GPS fix, self-healing if a background geofence crossing was missed.
    func reconcilePresence() {
        guard let home else { return }
        guard locationAuth == .authorizedAlways || locationAuth == .authorizedWhenInUse else { return }
        reconcileTask?.cancel()
        let targetHome = home
        let monitor = monitor()
        reconcileTask = Task { [weak self] in
            guard let self else { return }
            let m = await monitor.value
            let recorded = await m.record(for: "home")?.lastEvent.state
            if let recorded {
                switch recorded {
                case .satisfied: self.setPresence(true)
                case .unsatisfied: self.setPresence(false)
                default: break
                }
            }
            guard !Task.isCancelled else { return }
            let homeLoc = CLLocation(latitude: targetHome.latitude, longitude: targetHome.longitude)
            let fix: LocationFix?
            if let cached = self.location.location,
               abs(cached.timestamp.timeIntervalSinceNow) < 30,
               cached.horizontalAccuracy >= 0,
               cached.horizontalAccuracy < 100
            {
                fix = LocationFix(
                    latitude: cached.coordinate.latitude,
                    longitude: cached.coordinate.longitude,
                    accuracy: cached.horizontalAccuracy
                )
            } else {
                fix = try? await self.locateOnceForReconcile(
                    homeLat: targetHome.latitude,
                    homeLon: targetHome.longitude,
                    radius: targetHome.radius,
                    timeoutSeconds: 6
                )
            }
            guard !Task.isCancelled, self.home == targetHome, let fix else { return }
            let dist = CLLocation(latitude: fix.latitude, longitude: fix.longitude).distance(from: homeLoc)
            let decided: Bool?
            if fix.accuracy < 100 {
                decided = dist <= targetHome.radius
            } else if dist + fix.accuracy <= targetHome.radius {
                decided = true
            } else if dist - fix.accuracy > targetHome.radius {
                decided = false
            } else {
                decided = nil
            }
            guard let currentlyHome = decided else { return }
            if self.isHome != currentlyHome {
                DebugLog.info("alerts", "Foreground location corrected presence -> \(currentlyHome ? "home" : "away") (dist=\(Int(dist))m, acc=\(Int(fix.accuracy))m)")
            }
            self.setPresence(currentlyHome)
            // Keep CLMonitor's assumed state aligned if it disagreed with reality.
            let expectedState: CLMonitor.Event.State = currentlyHome ? .satisfied : .unsatisfied
            if recorded != expectedState {
                self.startMonitoring(replace: true)
            }
        }
    }

    private func locateOnceForReconcile(homeLat: Double, homeLon: Double, radius: Double, timeoutSeconds: Double) async throws -> LocationFix? {
        let fetch = Task<LocationFix?, Error> {
            let homeLoc = CLLocation(latitude: homeLat, longitude: homeLon)
            for try await update in CLLocationUpdate.liveUpdates() {
                if Task.isCancelled { return nil }
                if update.authorizationDenied || update.authorizationDeniedGlobally || update.accuracyLimited {
                    return nil
                }
                if let l = update.location, l.horizontalAccuracy >= 0 {
                    let dist = l.distance(from: homeLoc)
                    if l.horizontalAccuracy < 100
                        || dist + l.horizontalAccuracy <= radius
                        || dist - l.horizontalAccuracy > radius
                    {
                        return LocationFix(
                            latitude: l.coordinate.latitude,
                            longitude: l.coordinate.longitude,
                            accuracy: l.horizontalAccuracy
                        )
                    }
                }
            }
            return nil
        }
        let timeout = Task {
            try? await Task.sleep(for: .seconds(timeoutSeconds))
            fetch.cancel()
        }
        defer {
            timeout.cancel()
            fetch.cancel()
        }
        do {
            return try await fetch.value
        } catch is CancellationError {
            return nil
        }
    }

    private func setPresence(_ home: Bool, force: Bool = false) {
        let changed = isHome != home
        isHome = home
        defaults.set(home, forKey: Key.isHome)
        if changed || force { sendPresence(home) }
    }

    /// Tell each camera (or one) whether this phone is home. Works in the
    /// background while locked: no Secure Enclave key is involved.
    private func sendPresence(_ home: Bool, only camera: String? = nil) {
        guard let device = defaults.string(forKey: Key.device) else {
            DebugLog.warn("alerts", "Presence skipped: missing device ID")
            return
        }
        let ts = UInt64(Date().timeIntervalSince1970 * 1000)
        let targets = targets.filter { camera == nil || $0.cameraID == camera }
        guard !targets.isEmpty else { return }
        let app = UIApplication.shared
        final class BgTask: @unchecked Sendable {
            private let lock = NSLock()
            var id: UIBackgroundTaskIdentifier = .invalid
            func end() {
                let current = lock.withLock {
                    let prev = id
                    id = .invalid
                    return prev
                }
                if current != .invalid {
                    Task { @MainActor in UIApplication.shared.endBackgroundTask(current) }
                }
            }
            func set(_ newID: UIBackgroundTaskIdentifier) {
                lock.withLock { id = newID }
            }
        }
        let bg = BgTask()
        bg.set(app.beginBackgroundTask(withName: "presence") { bg.end() })
        Task {
            var allSent = true
            var lastErr: String?
            for t in targets {
                guard let key = PushKeys.key(camera: t.cameraID) else {
                    allSent = false
                    lastErr = "Missing push key for camera"
                    DebugLog.warn("alerts", "Presence to \(t.hubID) skipped: no push key yet")
                    continue
                }
                guard let blob = try? PushBox.sealPresence(key: key, device: device, home: home, ts: ts) else {
                    allSent = false
                    lastErr = "Could not seal presence"
                    continue
                }
                do {
                    try await Self.post(t, device: device, blob: blob)
                    DebugLog.info("alerts", "Presence (\(home ? "home" : "away")) sent to \(t.hubID)")
                } catch {
                    allSent = false
                    lastErr = error.localizedDescription
                    DebugLog.warn("alerts", "Presence to \(t.hubID) failed: \(error.localizedDescription)")
                    print("whitebox: presence to \(t.hubID): \(error)")
                }
            }
            self.lastPresenceError = allSent ? nil : lastErr
            if allSent, camera == nil { defaults.set(Date().timeIntervalSince1970, forKey: Key.presenceSent) }
            bg.end()
        }
    }

    private static func post(_ t: PresenceTarget, device: String, blob: String) async throws {
        var c = URLComponents(url: t.server.appending(path: "api/presence"), resolvingAgainstBaseURL: false)!
        c.queryItems = [URLQueryItem(name: "camera", value: t.hubID)]
        var r = URLRequest(url: c.url!)
        r.httpMethod = "POST"
        r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        r.httpBody = try JSONEncoder().encode(["d": device, "p": blob])
        r.timeoutInterval = 15
        let (_, resp) = try await URLSession.shared.data(for: r)
        guard let code = (resp as? HTTPURLResponse)?.statusCode, (200..<300).contains(code) else {
            let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
            throw NSError(domain: "WhiteboxPresence", code: code, userInfo: [NSLocalizedDescriptionKey: "Relay returned HTTP \(code)"])
        }
    }
}

extension Alerts: CLLocationManagerDelegate {
    nonisolated func locationManagerDidChangeAuthorization(_ manager: CLLocationManager) {
        let status = manager.authorizationStatus
        let precise = manager.accuracyAuthorization == .fullAccuracy
        Task { @MainActor in
            self.locationAuth = status
            self.preciseLocation = precise
            if self.home != nil, status == .authorizedAlways || status == .authorizedWhenInUse {
                self.startMonitoring(replace: false)
                self.reconcilePresence()
            }
        }
    }
}

extension Alerts: UNUserNotificationCenterDelegate {
    /// In the foreground: show it, unless that camera's live view is on screen.
    @MainActor
    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        let camera = notification.request.content.userInfo["c"] as? String
        completionHandler(camera != nil && camera == watching ? [] : [.banner, .list, .sound])
    }

    /// Tapped: open that camera and jump straight to the alert's playback timestamp.
    @MainActor
    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        if let camera = info["c"] as? String {
            var alertAtMs: UInt64?
            if let payload = info["p"] as? String,
               let key = PushKeys.key(camera: camera),
               let note = try? PushBox.open(key: key, camera: camera, payload: payload) {
                alertAtMs = note.atMs
            } else {
                alertAtMs = UInt64(response.notification.date.timeIntervalSince1970 * 1000)
            }
            DebugLog.info("alerts", "Tapped alert for \(camera) atMs=\(alertAtMs.map(String.init) ?? "nil")")
            onOpenCamera?(camera, alertAtMs)
        }
        completionHandler()
    }
}
