import Foundation
import Observation
import WhiteboxKit

/// Joining with an owner's invite, over a guest socket. The camera's keys
/// come from the invite, so the hub can't stand in for it.
@Observable
final class PairingFlow {
    enum Phase: Equatable {
        case connecting
        case waiting
        case approval(safety: String)
        case paired(PairedCamera)
        case failed(String)
    }

    let link: WhiteboxLink
    private(set) var phase: Phase = .connecting
    private let keys: any DeviceKeys
    private let device: DeviceInfo
    private var hub: HubClient?
    private var task: Task<Void, Never>?
    /// The give-up, on a clock: the hub may send nothing at all.
    private var timer: Task<Void, Never>?
    private var replay = ReplayCache()

    init(link: WhiteboxLink, keys: any DeviceKeys, device: DeviceInfo) {
        (self.link, self.keys, self.device) = (link, keys, device)
    }

    func start() {
        guard task == nil else { return }
        let channel: CameraChannel
        do {
            channel = try CameraChannel(keys: keys, camera: link.camera)
        } catch {
            phase = .failed("This code isn't valid.")
            return
        }
        let hub = HubClient(server: link.server, camera: link.hubID, credentials: .guest)
        self.hub = hub
        let msg: SealedMsg = .join(secret: link.secret, device: device)
        timer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(11 * 60))
            guard !Task.isCancelled, let self else { return }
            if case .paired = self.phase { return }
            self.fail("Timed out. Ask for a new code.")
        }
        task = Task { [weak self] in
            await hub.start()
            for await e in hub.events {
                guard let self else { return }
                switch e {
                case .connected:
                    // Every (re)connect: send again. Guest sockets last 3 minutes, and
                    // the camera answers a repeat with the request's current state.
                    if case .connecting = self.phase { self.phase = .waiting }
                    do {
                        try await hub.send(try channel.seal(msg))
                    } catch is URLError {
                        // Socket dropped right after connecting; HubClient will reconnect and resend.
                    } catch {
                        self.fail(error.localizedDescription)
                        return
                    }
                case .frame(let f):
                    if case .sealed(let enc, let ct) = f.msg {
                        guard let body = try? channel.open(enc: enc, ct: ct), self.replay.insert(body.n) else { continue }
                        if self.handle(body.msg) { return }
                    } else if case .error(_, let code, let message) = f.msg, code == .cameraOffline {
                        self.phase = .failed("\(self.link.name) is offline. \(message)")
                    }
                case .disconnected, .connecting, .unauthorized:
                    break
                }
            }
        }
    }

    /// True when finished.
    private func handle(_ msg: SealedMsg) -> Bool {
        switch msg {
        case .paired(let camera, let role):
            // The camera must be the one the code named.
            guard camera.sigPub == link.sigPub.base64URL, camera.kemPub == link.kemPub.base64URL else {
                fail("The camera's keys don't match the code.")
                return true
            }
            phase = .paired(PairedCamera(server: link.server, camera: camera, role: role))
            stop()
            return true
        case .joinPending(_, let safety):
            phase = .approval(safety: safety)
        case .joinDenied:
            fail("The owner declined this iPhone.")
            return true
        case .error(_, _, let message):
            fail(message)
            return true
        default:
            break
        }
        return false
    }

    /// The code both phones show (computed locally too, as a check).
    var localSafety: String {
        Trust.safetyCode(cameraSigPub: link.sigPub, deviceSigPub: keys.sigPub)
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
