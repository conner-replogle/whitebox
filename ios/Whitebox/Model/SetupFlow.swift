import Foundation
import Observation
import WhiteboxKit

/// Setting up a camera. This phone shows a small code (a secret, plus Wi-Fi)
/// to the camera's lens and waits on the hub at the rendezvous the secret
/// names. The camera, having read it, says hello there: its keys, sealed with
/// a key from the secret, so only this phone can read or trust them. The phone
/// then claims the camera with a sealed box (the secret and this phone's keys)
/// and the camera answers `paired`.
@Observable
final class SetupFlow {
    enum Phase: Equatable {
        case showing
        /// The camera read the code; claiming it.
        case claiming(String)
        case paired(PairedCamera)
        case failed(String)
    }

    static let defaultServer = URL(string: "https://dash.whitebox.sh")!

    let server: URL
    let code: SetupCode
    private(set) var phase: Phase = .showing
    /// Extra guidance while still showing the code after a while (nil: none yet).
    private(set) var hint: String?
    private let keys: any DeviceKeys
    private let device: DeviceInfo
    private var hub: HubClient?
    private var task: Task<Void, Never>?
    /// Hints, then the give-up, on a clock: the hub may send nothing at all.
    private var timer: Task<Void, Never>?
    private var replay = ReplayCache()

    init(keys: any DeviceKeys, device: DeviceInfo, wifi: SetupCode.Wifi?, server: URL) {
        (self.keys, self.device, self.server) = (keys, device, server)
        code = SetupCode(wifi: wifi)
    }

    var text: String { code.text }

    func start() {
        guard task == nil else { return }
        let hub = HubClient(server: server, camera: "", credentials: .setupGuest(rendezvous: code.rendezvous))
        self.hub = hub
        timer = Task { [weak self] in
            // (seconds since start, hint while still showing the code; nil: give up)
            let steps: [(Double, String?)] = [
                (45, "If the camera chimed when it read the code, keep this screen open. If something goes wrong, it will tell you out loud."),
                (3 * 60, "Still waiting. If the camera said it can't join the Wi-Fi, tap Cancel and check the Wi-Fi name and password."),
                (20 * 60, nil),
            ]
            var elapsed = 0.0
            for (at, hint) in steps {
                try? await Task.sleep(for: .seconds(at - elapsed))
                elapsed = at
                guard !Task.isCancelled, let self else { return }
                if case .paired = self.phase { return }
                guard let hint else {
                    self.fail("The camera didn't finish setting up. It says what went wrong out loud; fix that and try again.")
                    return
                }
                if case .showing = self.phase { self.hint = hint }
            }
        }
        task = Task { [weak self] in
            await hub.start()
            var channel: CameraChannel?
            for await e in hub.events {
                guard let self else { return }
                guard case .frame(let f) = e else { continue }
                switch f.msg {
                case .setupHello(let hello):
                    // Repeats every 2 s until we claim; claim again each time
                    // (the guest socket may have been replaced).
                    guard let camera = try? self.code.openHello(hello), let ch = try? CameraChannel(keys: self.keys, camera: camera) else { continue }
                    channel = ch
                    if case .showing = self.phase { self.phase = .claiming(camera.name) }
                    if let claim = try? ch.seal(.claim(secret: self.code.secret, device: self.device)) {
                        try? await hub.send(claim)
                    }
                case .sealed(let enc, let ct):
                    guard let ch = channel, let body = try? ch.open(enc: enc, ct: ct), self.replay.insert(body.n) else { continue }
                    switch body.msg {
                    case .paired(let camera, let role) where camera.id == ch.camera.id:
                        self.phase = .paired(PairedCamera(server: self.server, camera: camera, role: role))
                        self.stop()
                        return
                    case .error(_, _, let message):
                        self.fail(message)
                        return
                    default:
                        break
                    }
                default:
                    break
                }
            }
        }
    }

    private func fail(_ m: String) {
        phase = .failed(m)
        stop()
    }

    func stop() {
        task?.cancel()
        task = nil
        timer?.cancel()
        timer = nil
        if let hub { Task { await hub.stop() } }
        hub = nil
    }
}
