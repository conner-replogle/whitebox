// One WebSocket to the hub (subprotocol whitebox.v2): as a paired device
// (signed token) or as a guest (pairing / asking to join). Reconnects with
// backoff, keeps the socket alive the way whiteboxd does (edge-answered
// pings every 20 s, a deep ping every 60 s that wakes the hub object so a
// redeployed hub drops us and we reconnect to the new one), and reports
// events on an AsyncStream.
import Foundation

public actor HubClient {
    public enum Credentials: Sendable {
        case device(any DeviceKeys)
        case guest
        /// Setting a camera up: wait at this rendezvous for its hello.
        case setupGuest(rendezvous: String)
    }

    public enum Event: Sendable {
        case connecting
        case connected(peerID: String)
        case frame(HubFrame)
        case disconnected(reason: String)
        /// The hub refused the device token: not (or no longer) paired.
        case unauthorized
    }

    public nonisolated let events: AsyncStream<Event>
    private let continuation: AsyncStream<Event>.Continuation
    private let server: URL
    private let camera: String
    private let credentials: Credentials
    private let client: String
    private let unauthorizedRetry: Double

    private var task: URLSessionWebSocketTask?
    private var loop: Task<Void, Never>?
    private var backoffSleep: Task<Void, Never>?
    private let decoder = JSONDecoder()
    private var lastRx = Date()
    private var lastPing = Date()
    private var lastDeep = Date()
    private var deepPending: (id: UInt32, sent: Date)?
    private var nextID: UInt32 = 1
    private var forceReconnect = false

    /// `camera`: empty for a phone that just set a camera up and doesn't know
    /// its id yet. `unauthorizedRetry`: how soon to retry a refused token (a
    /// phone mid-setup waits for the camera to publish it).
    public init(server: URL, camera: String, credentials: Credentials, client: String = "whitebox-ios/1.0", unauthorizedRetry: Double = 10) {
        (self.server, self.camera, self.credentials, self.client) = (server, camera, credentials, client)
        self.unauthorizedRetry = unauthorizedRetry
        (events, continuation) = AsyncStream.makeStream(of: Event.self, bufferingPolicy: .unbounded)
    }

    public func start() {
        guard loop == nil else { return }
        loop = Task { await run() }
    }

    public func stop() {
        loop?.cancel()
        loop = nil
        backoffSleep?.cancel()
        backoffSleep = nil
        task?.cancel(with: .goingAway, reason: nil)
        task = nil
        continuation.finish()
    }

    public var isConnected: Bool { task?.state == .running }

    /// Drop any potentially wedged socket (e.g. after a Wi-Fi ↔ Cellular
    /// transition) and reconnect immediately without waiting for the 45 s
    /// dead-socket timeout or exponential backoff.
    public func reconnectNow() {
        forceReconnect = true
        backoffSleep?.cancel()
        backoffSleep = nil
        task?.cancel(with: .goingAway, reason: nil)
    }

    public func send(_ frame: HubFrame) async throws {
        guard let t = task else { throw URLError(.notConnectedToInternet) }
        try await t.send(.string(try frame.encoded()))
    }

    /// The device token header value for one request to `camera`'s `purpose` endpoint.
    public static func authorization(keys: some DeviceKeys, camera: String, purpose: HubAuth.Purpose) throws -> String {
        "Whitebox \(try HubAuth.token(keys: keys, camera: camera, purpose: purpose))"
    }

    private func run() async {
        var backoff: Double = 1
        while !Task.isCancelled {
            continuation.yield(.connecting)
            let started = Date()
            let outcome = await session()
            if Task.isCancelled { break }
            switch outcome {
            case .unauthorized:
                continuation.yield(.unauthorized)
                backoff = unauthorizedRetry
                if Task.isCancelled { break }
                try? await Task.sleep(for: .seconds(backoff))
                continue
            case .closed(let reason):
                continuation.yield(.disconnected(reason: reason))
            }
            if forceReconnect {
                forceReconnect = false
                backoff = 1
                continue
            }
            if Date().timeIntervalSince(started) > 60 { backoff = 1 }
            let delay = backoff
            let sleep = Task<Void, Never> { _ = try? await Task.sleep(for: .seconds(delay)) }
            backoffSleep = sleep
            await sleep.value
            if backoffSleep == sleep { backoffSleep = nil }
            if forceReconnect {
                forceReconnect = false
                backoff = 1
                continue
            }
            backoff = min(backoff * 2, 30)
        }
    }

    private enum Outcome {
        case closed(String)
        case unauthorized
    }

    private func request() throws -> URLRequest {
        var c = URLComponents(url: server.appending(path: "api/ws"), resolvingAgainstBaseURL: false)!
        c.scheme = server.scheme == "http" ? "ws" : "wss"
        var items = camera.isEmpty ? [] : [URLQueryItem(name: "camera", value: camera)]
        var r = URLRequest(url: c.url!)
        switch credentials {
        case .device(let keys): r.setValue(try Self.authorization(keys: keys, camera: camera, purpose: .ws), forHTTPHeaderField: "Authorization")
        case .guest: items.append(URLQueryItem(name: "guest", value: "1"))
        case .setupGuest(let rv):
            items.append(URLQueryItem(name: "guest", value: "1"))
            items.append(URLQueryItem(name: "rendezvous", value: rv))
        }
        c.queryItems = items
        r.url = c.url
        r.setValue(Wire.subprotocol, forHTTPHeaderField: "Sec-WebSocket-Protocol")
        r.timeoutInterval = 15
        return r
    }

    private func session() async -> Outcome {
        let t: URLSessionWebSocketTask
        do {
            t = URLSession.shared.webSocketTask(with: try request())
        } catch {
            return .closed(error.localizedDescription)
        }
        task = t
        t.resume()
        (lastRx, lastPing, lastDeep, deepPending) = (Date(), Date(), Date(), nil)
        let hello = HubFrame(.hello(role: { if case .device = credentials { "device" } else { "guest" } }(), client: client, capabilities: []))
        if let text = try? hello.encoded() {
            try? await t.send(.string(text))
        }
        let keepalive = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(5))
                await self?.tick(t)
            }
        }
        defer {
            keepalive.cancel()
            if task === t { task = nil }
        }
        do {
            while true {
                let message = try await t.receive()
                lastRx = Date()
                guard case .string(let text) = message, let frame = try? decoder.decode(HubFrame.self, from: Data(text.utf8)) else { continue }
                if case .pong = frame.msg, let id = frame.id, id == deepPending?.id {
                    deepPending = nil
                    continue
                }
                if case .welcome(let peer, _, _) = frame.msg {
                    continuation.yield(.connected(peerID: peer))
                    continue
                }
                continuation.yield(.frame(frame))
            }
        } catch {
            if let r = t.response as? HTTPURLResponse, r.statusCode == 401 { return .unauthorized }
            if t.closeCode == .invalid {
                return .closed(error.localizedDescription)
            }
            let reason = t.closeReason.map { String(decoding: $0, as: UTF8.self) } ?? ""
            if t.closeCode.rawValue == 4003 { return .unauthorized } // removed from the camera
            return .closed(reason.isEmpty ? "closed (\(t.closeCode.rawValue))" : reason)
        }
    }

    private func tick(_ t: URLSessionWebSocketTask) async {
        guard task === t else { return }
        let now = Date()
        if now.timeIntervalSince(lastRx) > 45 {
            t.cancel(with: .goingAway, reason: nil)
            return
        }
        if let d = deepPending {
            if now.timeIntervalSince(d.sent) > 15 { t.cancel(with: .goingAway, reason: nil) }
        } else if now.timeIntervalSince(lastDeep) > 60 {
            nextID &+= 1
            deepPending = (nextID, now)
            lastDeep = now
            if let text = try? HubFrame(.ping, id: nextID).encoded() {
                try? await t.send(.string(text))
            }
        }
        if now.timeIntervalSince(lastPing) > 20 {
            lastPing = now
            try? await t.send(.string(Wire.pingText))
        }
    }
}

/// `GET /api/ice` for a paired device.
public enum ICE {
    public struct Server: Codable, Sendable {
        public var urls: [String]
        public var username: String?
        public var credential: String?

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: AnyKey.self)
            if let one = try? c.decode(String.self, forKey: AnyKey("urls")) {
                urls = [one]
            } else {
                urls = try c.get("urls")
            }
            username = try c.opt("username")
            credential = try c.opt("credential")
        }
    }

    struct Response: Decodable {
        var iceServers: [Server]
    }

    public static func servers(server: URL, camera: String, keys: some DeviceKeys) async throws -> [Server] {
        var c = URLComponents(url: server.appending(path: "api/ice"), resolvingAgainstBaseURL: false)!
        c.queryItems = [URLQueryItem(name: "camera", value: camera)]
        var r = URLRequest(url: c.url!)
        r.setValue(try HubClient.authorization(keys: keys, camera: camera, purpose: .ice), forHTTPHeaderField: "Authorization")
        r.timeoutInterval = 10
        let (data, resp) = try await URLSession.shared.data(for: r)
        guard (resp as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.userAuthenticationRequired) }
        return try JSONDecoder().decode(Response.self, from: data).iceServers
    }
}
