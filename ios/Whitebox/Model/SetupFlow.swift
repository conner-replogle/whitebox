import Foundation
import Observation
import WhiteboxKit

/// Setting up a camera: this phone shows a setup code (Wi-Fi + its keys + a
/// secret) to the camera's lens. The camera joins Wi-Fi, makes this phone its
/// owner and publishes it to the hub; meanwhile the phone keeps knocking as a
/// device until the hub lets it in, then waits for the camera's `paired`
/// (sealed to us, echoing the secret) and pins the camera from it.
@Observable
final class SetupFlow {
    enum Phase: Equatable {
        case showing
        case paired(PairedCamera)
        case failed(String)
    }

    static let defaultServer = URL(string: "https://dash.whitebox.sh")!

    let server: URL
    let code: SetupCode
    let text: String
    private(set) var phase: Phase = .showing
    /// The hub accepted this phone: the camera has read the code.
    private(set) var cameraReadIt = false
    private let keys: any DeviceKeys
    private var hub: HubClient?
    private var task: Task<Void, Never>?

    init(keys: any DeviceKeys, name: String, model: String, wifi: (ssid: String, password: String)?, server: URL) throws {
        self.keys = keys
        self.server = server
        code = SetupCode(name: name, model: model, wifi: wifi)
        text = try code.text(keys: keys)
    }

    func start() {
        guard task == nil else { return }
        // No camera id yet: the hub looks for us in every camera's registry.
        let hub = HubClient(server: server, camera: "", credentials: .device(keys), unauthorizedRetry: 2)
        self.hub = hub
        let deadline = Date().addingTimeInterval(20 * 60)
        task = Task { [weak self] in
            await hub.start()
            for await e in hub.events {
                guard let self else { return }
                if Date() > deadline {
                    self.phase = .failed("The camera didn't answer. Check it beeped, then try again.")
                    self.stop()
                    return
                }
                switch e {
                case .connected:
                    self.cameraReadIt = true
                case .frame(let f):
                    guard case .sealed(let enc, let ct) = f.msg,
                          let (camera, role) = try? CameraChannel.openSetupAnswer(enc: enc, ct: ct, keys: self.keys, secret: self.code.secret)
                    else { continue }
                    // Tell the camera we heard, so it stops repeating.
                    if let ack = try? CameraChannel(keys: self.keys, camera: camera).seal(.setupDone) {
                        try? await hub.send(ack)
                    }
                    self.phase = .paired(PairedCamera(server: self.server, camera: camera, role: role))
                    self.stop()
                    return
                default:
                    break
                }
            }
        }
    }

    func stop() {
        task?.cancel()
        task = nil
        if let hub { Task { await hub.stop() } }
        hub = nil
    }
}
