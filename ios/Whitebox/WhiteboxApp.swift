import LocalAuthentication
import Observation
import SwiftUI
import WhiteboxKit

/// Push registration, and starting the home geofence early: a geofence event
/// can launch the app in the background, with no scene.
final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        Alerts.shared.start()
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        Alerts.shared.didRegister(token: deviceToken)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        Alerts.shared.didFailToRegister(error)
    }
}

@main
struct WhiteboxApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var model = AppModel()
    @State private var alerts = Alerts.shared
    @State private var photos = PhotoStore()
    @State private var lock = AppLock()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(model)
                .environment(photos)
                .environment(lock)
                .environment(alerts)
                .preferredColorScheme(.dark)
                .tint(.accentColor)
                .onOpenURL { model.open(url: $0) }
        }
        .onChange(of: phase, initial: true) { _, p in
            // Only tear down the hub/stream when actually backgrounded: `.inactive`
            // fires during Control Center, Notification Center, and Face ID sheets,
            // where keeping the stream alive avoids disruptive reconnects.
            if p == .active {
                model.setActive(true)
                alerts.becameActive()
            } else if p == .background {
                model.setActive(false)
            }
            lock.scene(p)
        }
    }
}

/// Optional Face ID lock, and a privacy cover in the app switcher.
@Observable
final class AppLock {
    var enabled: Bool = UserDefaults.standard.bool(forKey: "appLock") {
        didSet { UserDefaults.standard.set(enabled, forKey: "appLock") }
    }
    private(set) var locked: Bool
    private(set) var covered = false

    init() {
        locked = UserDefaults.standard.bool(forKey: "appLock")
    }

    func scene(_ p: ScenePhase) {
        covered = p != .active
        if p == .background, enabled { locked = true }
        if p == .active, locked { Task { await unlock() } }
    }

    func unlock() async {
        if await Self.authenticate("Unlock Whitebox") { locked = false }
    }

    /// Face ID / Touch ID, falling back to the passcode.
    static func authenticate(_ reason: String) async -> Bool {
        let ctx = LAContext()
        var error: NSError?
        guard ctx.canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) else { return true }
        return (try? await ctx.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)) ?? false
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock

    var body: some View {
        @Bindable var model = model
        ZStack {
            if let error = model.keyError {
                ContentUnavailableView("Keys unavailable", systemImage: "key.slash", description: Text(error))
            } else if model.cameras.isEmpty {
                OnboardingView()
            } else {
                NavigationStack(path: $model.path) {
                    HomeView()
                        .navigationDestination(for: String.self) { id in
                            if let s = model.session(id) { CameraScreen(session: s) }
                        }
                }
            }
            if lock.locked || lock.covered {
                LockCover(locked: lock.locked)
                    .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.2), value: lock.covered)
        .sheet(item: $model.pendingLink) { link in
            PairingSheet(link: link)
        }
        .alert("Removed", isPresented: Binding(get: { model.removedNotice != nil }, set: { if !$0 { model.removedNotice = nil } })) {
            Button("OK") {}
        } message: {
            Text(model.removedNotice ?? "")
        }
    }
}

extension WhiteboxLink: @retroactive Identifiable {
    public var id: String { secret }
}

struct LockCover: View {
    let locked: Bool
    @Environment(AppLock.self) private var lock

    var body: some View {
        ZStack {
            Rectangle().fill(.black)
            VStack(spacing: 16) {
                Image(systemName: "lock.fill")
                    .font(.system(size: 34, weight: .semibold))
                    .foregroundStyle(.secondary)
                if locked {
                    Button("Unlock") { Task { await lock.unlock() } }
                        .buttonStyle(.borderedProminent)
                        .accessibilityHint("Uses Face ID or your passcode")
                }
            }
        }
        .ignoresSafeArea()
    }
}
