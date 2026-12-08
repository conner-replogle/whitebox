// One paired camera: a hub connection kept while the app is open (presence,
// motion, join requests), and, while its screen is showing, the WebRTC
// stream with its control channel. Everything to and from the camera is
// sealed or travels over DTLS: the hub only relays (docs/security.md).
@preconcurrency import WebRTC
import AVFoundation
import Foundation
import Observation
import UIKit
import WhiteboxKit

@Observable
final class CameraSession: Identifiable {
    enum Status: Equatable {
        case idle, connecting, live, offline, reconnecting, failed
    }

    enum Mode: Equatable {
        case live, playback
    }

    /// A view showing this camera's live video. The stream runs while any
    /// does; only the camera screen plays sound, talks and plays recordings.
    enum StreamOwner: Hashable {
        case screen, grid
    }

    struct Recordings: Equatable {
        var spans: [RecordingSpan]
        var motion: [MotionSpan]
        /// Camera clock when listed.
        var nowMs: UInt64
    }

    /// Where playback was at `at`, as last reported; the playhead moves on
    /// from there at `speed` so it is smooth between the camera's reports.
    struct Playback: Equatable {
        var positionMs: Double
        var speed: Double
        var paused: Bool
        var buffering: Bool = false
        var at: Date

        func position(at now: Date) -> Double {
            (paused || buffering) ? positionMs : positionMs + now.timeIntervalSince(at) * 1000 * speed
        }
    }

    struct Viewers: Equatable {
        var live: Int
        var playback: Int
    }

    /// Only the name changes in place (`applyName`); anything else is a new session.
    private(set) var paired: PairedCamera
    var id: String { paired.id }
    var name: String { paired.camera.name }

    private(set) var status: Status = .idle
    private(set) var message: String?
    /// From the hub's presence list; nil until known.
    private(set) var online: Bool?
    private(set) var mode: Mode = .live
    private(set) var state: CameraState?
    /// Remembered per camera so movement controls show immediately on reopen instead
    /// of waiting for the first `GetState` round-trip over SCTP.
    private var cachedHasPTZ: Bool
    private(set) var motion = false
    /// Where things are moving in the live picture (camera-computed), for
    /// motion tagging. Empty when nothing is.
    private(set) var motionBoxes: [MotionBox] = []
    private var boxesExpiry: Task<Void, Never>?
    private(set) var recordings: Recordings?
    private(set) var playback: Playback?
    /// Playback speed used for active and upcoming playback sessions (1×, 2×, 4×, 8×).
    private(set) var playbackSpeed: Double = 1
    /// Live local SD + cloud R2 usage snapshot from the camera.
    private(set) var storageStats: StorageStats?
    /// Authoritative Cloudflare R2 usage across this camera and all paired cameras.
    private(set) var cloudUsage: CloudUsageResponse?
    /// Decrypted cloud segment metadata from R2 manifests (available even when camera is offline).
    private(set) var cloudSegments: [CloudSegmentMeta] = []
    /// Native E2E-decrypted Cloudflare R2 video/audio player (used for cloud-archived & RAM-spool clips).
    let cloudPlayer = CloudPlayer()
    /// True while playing back directly from Cloudflare R2 instead of the camera's SD card.
    var isCloudPlayback: Bool { mode == .playback && cloudPlayer.isActive }
    /// Non-nil when the user tapped a push alert and wants immediate playback at this timestamp.
    private(set) var pendingAlertPlayMs: UInt64?
    /// Incremented whenever an alert tap requests jumping straight to Recordings.
    private(set) var alertPlaybackTrigger = 0
    private var localSpans: [RecordingSpan] = []
    private(set) var talking = false
    var soundOn = false {
        didSet {
            AudioDevice.shared.setWatching(id, audible)
            if isCloudPlayback {
                cloudPlayer.setMuted(!audible)
            } else if !peerStandby {
                peer?.setSoundOn(audible)
            }
        }
    }
    private(set) var stats: StreamStats?
    private(set) var viewers: Viewers?
    private(set) var pendingJoins: [PendingJoin] = []
    /// Live progress of an OTA firmware update on the camera, if active or failed.
    private(set) var otaStatus: OtaStatus?
    /// This device was removed from the camera.
    private(set) var revoked = false
    /// Bumped when the shown video track changes (so views re-bind).
    private(set) var peer: PeerConnection?
    let grabber = FrameGrabber()
    /// A notice for the user (failed command, playback ended…).
    var notice: Notice?
    /// Recording thumbnails (in memory only).
    @ObservationIgnored let thumbs = ThumbStore()
    /// While a finger scrubs the recordings filmstrip: the time under it
    /// (the video stage shows that moment's picture), and how close a picture
    /// must be to count.
    var scrub: (timeMs: Double, within: Double)?
    /// Bumped when thumbnails arrive, so views showing them redraw.
    private(set) var thumbsVersion = 0
    private var thumbsOpen = false
    private var thumbReq: UInt32 = 0
    /// Times views want pictures for, not answered yet (oldest dropped after 10 s).
    private var thumbWants: [(t: UInt64, tolerance: UInt64, at: Date)] = []
    private var thumbFlush: Task<Void, Never>?
    private var thumbBumpTask: Task<Void, Never>?

    struct Notice: Identifiable, Equatable {
        let id = UUID()
        var text: String
        var isError: Bool
    }

    private let keys: any DeviceKeys
    private let channel: CameraChannel
    private let cloudClient: CloudClient
    private var fetchedCloudThumbs: Set<String> = []
    private let jsonDecoder = JSONDecoder()
    private let jsonEncoder = JSONEncoder()
    private var hub: HubClient?
    private var hubTask: Task<Void, Never>?
    private var hubConnected = false
    private var streamOwners: Set<StreamOwner> = []
    private var wantsStream: Bool { !streamOwners.isEmpty }
    /// Sound plays only on the camera screen; grid tiles stay muted.
    private var audible: Bool { soundOn && streamOwners.contains(.screen) }
    /// The last live picture seen on the camera screen (downscaled, in memory only).
    private(set) var lastFrame: (image: UIImage, at: Date)?
    /// True when the active WebRTC peer is in standby (ICE/DTLS/SCTP open, media paused).
    private var peerStandby = false
    /// Learned from `CameraState.standby`: false on older cameras so we don't keep a
    /// streaming peer open while browsing the camera list.
    private var supportsStandby: Bool?
    private var streamGeneration = 0
    private var session: String?
    private var replay = ReplayCache()
    private var nextID: UInt32 = 1
    private var waiting: [UInt32: (continuation: CheckedContinuation<ControlMsg, Error>, timeout: Task<Void, Never>)] = [:]
    private var offerTask: Task<Void, Never>?
    private var disconnectGraceTask: Task<Void, Never>?
    private var stateSyncTask: Task<Void, Never>?
    private var liveTransitionTask: Task<Void, Never>?
    private var retryTask: Task<Void, Never>?
    private var statsTask: Task<Void, Never>?
    var onRevoked: (() -> Void)?
    /// The camera's name changed (renamed here, or by another device).
    var onRenamed: ((PairedCamera) -> Void)?
    /// A name to send once the control channel opens (named right after setup).
    var pendingName: String?
    /// Push alert settings to give the camera on every hub connect.
    var notifySettings: (() -> NotifySettings?)?
    var onNotifySent: (() -> Void)?

    init(paired: PairedCamera, keys: any DeviceKeys) throws {
        self.paired = paired
        self.keys = keys
        self.cachedHasPTZ = UserDefaults.standard.bool(forKey: Self.ptzCacheKey(paired.id))
        channel = try CameraChannel(keys: keys, camera: paired.camera)
        guard let sigPub = Data(base64URL: paired.camera.sigPub) else {
            throw TrustError.encoding("camera sigPub")
        }
        cloudClient = CloudClient(
            server: paired.server,
            cameraHubID: paired.camera.hubID,
            cameraSigPub: sigPub,
            keys: keys
        )
        cloudPlayer.onPosition = { [weak self] posMs, speed, paused in
            guard let self, self.isCloudPlayback else { return }
            self.playback = Playback(positionMs: posMs, speed: speed, paused: paused, buffering: self.cloudPlayer.isLoading, at: Date())
        }
        cloudPlayer.onEnded = { [weak self] in
            guard let self, self.isCloudPlayback else { return }
            self.cloudPlayer.stop()
            self.setMode(.live)
            if !self.peerStandby { self.peer?.setSoundOn(self.audible) }
            self.notice = Notice(text: "Reached the end of recordings.", isError: false)
        }
        cloudPlayer.onError = { [weak self] err in
            guard let self else { return }
            self.cloudPlayer.stop()
            if self.mode == .playback { self.setMode(.live) }
            if !self.peerStandby { self.peer?.setSoundOn(self.audible) }
            self.notice = Notice(text: err, isError: true)
        }
    }

    private static func ptzCacheKey(_ id: String) -> String { "cameraHasPTZ.\(id)" }

    /// Whether this camera has pan/tilt controls (live state once received, or cached from prior sessions).
    var hasPTZ: Bool { state.map { $0.ptz != nil } ?? cachedHasPTZ }

    var liveTrack: RTCVideoTrack? { peer?.liveVideo }
    var recordedTrack: RTCVideoTrack? { peer?.recVideo }
    var isOwner: Bool { paired.role == .owner }
    var controlReady = false
    /// The camera's recordings have thumbnails and their channel is open.
    var thumbnailsReady: Bool { controlReady && thumbsOpen && state?.thumbnails == true }

    // MARK: lifecycle

    /// Connect to the hub (app in the foreground).
    func activate() {
        guard !revoked else { return }
        if hub == nil {
            let hub = HubClient(server: paired.server, camera: paired.camera.hubID, credentials: .device(keys))
            self.hub = hub
            hubTask = Task { [weak self] in
                for await e in hub.events {
                    self?.onHub(e)
                }
            }
            Task { await hub.start() }
            // Warm the TURN credentials so the first offer goes out at once.
            Task { _ = try? await ICECache.shared.servers(server: paired.server, camera: paired.camera.hubID, keys: keys) }
        } else if peer == nil {
            startStreamIfPossible()
        }
    }

    /// Network interface changed or connectivity returned: kick any wedged hub
    /// socket and reset any stalled offer so it restarts cleanly once the new
    /// hub socket connects (instead of racing `hub.send` against a closing socket).
    func networkChanged() {
        guard !revoked else { return }
        if let hub {
            hubConnected = false
            Task { await hub.reconnectNow() }
        }
        if status != .live {
            stopStream()
            if wantsStream { set(.reconnecting, "Reconnecting…") }
        }
    }

    /// Drop everything (app in the background).
    func deactivate() {
        AudioDevice.shared.setWatching(id, false)
        cloudPlayer.stop()
        stopStream()
        hubTask?.cancel()
        hubTask = nil
        if let hub { Task { await hub.stop() } }
        hub = nil
        hubConnected = false
        online = nil
        status = .idle
    }

    /// A view showing the live video appeared / disappeared.
    func setWantsStream(_ on: Bool, by owner: StreamOwner = .screen) {
        if on { streamOwners.insert(owner) } else { streamOwners.remove(owner) }
        AudioDevice.shared.setWatching(id, audible)
        if owner == .screen {
            // Its alerts aren't shown as banners while its live view is.
            if on { Alerts.shared.watching = id } else if Alerts.shared.watching == id { Alerts.shared.watching = nil }
        }
        if on {
            activate()
            if online == false {
                set(.offline, "The camera is offline.")
                return
            }
            if let peer {
                if peerStandby {
                    if controlReady {
                        enterLiveFromStandby(generation: streamGeneration)
                    } else if status != .reconnecting {
                        set(.connecting, "Connecting…")
                    }
                } else if status != .live {
                    // Already connecting in live mode.
                    if status != .reconnecting { set(.connecting, "Connecting…") }
                } else {
                    peer.setSoundOn(audible)
                }
            } else {
                startStreamIfPossible()
            }
        } else if wantsStream {
            guard owner == .screen else { return }
            // The camera screen closed but the grid still shows this camera
            // live: stop only what belongs to the screen.
            peer?.setTalking(false)
            talking = false
            scrub = nil
            if !peerStandby { peer?.setSoundOn(audible) }
            if mode == .playback { goLive() }
        } else {
            // Save the current live frame before clearing the grabber so the
            // camera list/grid shows a fresh picture even after brief visits.
            if status == .live, mode == .live, state?.privacy != true, let snap = grabber.snapshot() {
                let capturedAt = Date()
                Task.detached(priority: .utility) {
                    let small = snap.preparingThumbnail(of: CGSize(width: ThumbStore.tileMaxPx * 2, height: ThumbStore.tileMaxPx * 9 / 8))
                    await MainActor.run { [weak self] in
                        guard let self, let small else { return }
                        if self.lastFrame.map({ capturedAt > $0.at }) ?? true {
                            self.lastFrame = (small, capturedAt)
                        }
                    }
                }
            }
            liveTransitionTask?.cancel()
            liveTransitionTask = nil
            retryTask?.cancel()
            retryTask = nil
            statsTask?.cancel()
            statsTask = nil
            peer?.setTalking(false)
            talking = false
            cloudPlayer.stop()
            mode = .live
            playSeq &+= 1
            playback = nil
            stats = nil
            scrub = nil
            grabber.clear()
            setBoxes([])
            if let peer, controlReady, supportsStandby == true {
                // Keep ICE/DTLS/SCTP warm in standby so re-opening is instant.
                peerStandby = true
                peer.setSoundOn(false)
                status = .idle
                message = nil
                Task { _ = try? await request(.standby, timeout: 4) }
            } else {
                stopStream()
                status = .idle
                message = nil
            }
        }
    }

    func retryNow() {
        startStreamIfPossible(force: true)
    }

    // MARK: hub

    private func onHub(_ e: HubClient.Event) {
        switch e {
        case .connecting:
            if status != .live, wantsStream { set(.connecting, "Connecting…") }
        case .connected:
            hubConnected = true
            DebugLog.info("hub", "[\(name)] Hub connected")
            sendNotify()
        case .frame(let f):
            onHubFrame(f)
        case .disconnected:
            hubConnected = false
            DebugLog.warn("hub", "[\(name)] Hub disconnected")
            if wantsStream, status != .live { set(.reconnecting, "Reconnecting…") }
        case .unauthorized:
            // The relay is not trusted: a refusal from it (a wrong clock, a
            // lost registry, a hostile hub) must never delete the pairing.
            // Only the camera's own sealed `revoked` does that. HubClient keeps
            // retrying; the user can still remove the camera by hand.
            hubConnected = false
            stopPeer()
            set(.failed, "The relay refused this iPhone. Check the iPhone's date and time; if \(name) removed it, remove the camera here.")
        }
    }

    private func onHubFrame(_ f: HubFrame) {
        switch f.msg {
        case .cameras(let cams):
            let isOnline = cams.contains { $0.id == paired.camera.hubID && $0.online }
            online = isOnline
            if !isOnline {
                stopStream()
                if wantsStream { set(.offline, "The camera is offline.") }
            } else if peer == nil {
                startStreamIfPossible()
            }
        case .sealed(let enc, let ct):
            do {
                let body = try channel.open(enc: enc, ct: ct)
                guard replay.insert(body.n) else { return }
                onSealed(body.msg)
            } catch {
                print("whitebox: dropped a sealed message: \(error)")
            }
        case .error(_, let code, let message):
            if code == .cameraOffline {
                online = false
                stopStream()
                if wantsStream { set(.offline, "The camera is offline.") }
            } else if wantsStream {
                set(.failed, message)
            }
        default:
            break
        }
    }

    private func onSealed(_ msg: SealedMsg) {
        switch msg {
        case .answer(let s, let sdp) where s == session:
            guard let peer, !peer.hasAnswer else { return }
            Task {
                do {
                    try await peer.accept(answer: sdp)
                } catch {
                    if wantsStream { set(.failed, "The camera's answer was not usable.") }
                    scheduleRetry(after: wantsStream ? 3 : 6)
                }
            }
        case .error(let s, let code, let message) where s == nil || s == session:
            if wantsStream { set(code == .busy ? .reconnecting : .failed, message) }
            stopPeer()
            scheduleRetry(after: code == .busy ? 6 : (wantsStream ? 4 : 8))
        case .event(.motionStarted):
            motion = true
        case .event(.motionEnded):
            motion = false
            setBoxes([])
            if controlReady { Task { await refreshRecordings() } }
        case .joinRequest(let r):
            addPending(r)
        case .revoked:
            markRevoked()
        default:
            break
        }
    }

    /// Give the camera this phone's alert settings (sealed). Also re-sent on
    /// every connect, so a camera that lost them, or missed a change, catches up.
    func sendNotify() {
        guard hubConnected, let hub, let s = notifySettings?(), let f = try? channel.seal(.notify(s)) else { return }
        Task {
            do {
                try await hub.send(f)
                onNotifySent?()
            } catch {
                print("whitebox: alert settings to \(name): \(error)")
            }
        }
    }

    private func markRevoked() {
        guard !revoked else { return }
        revoked = true
        deactivate()
        set(.failed, "This iPhone was removed from \(name).")
        onRevoked?()
    }

    // MARK: stream

    private func set(_ s: Status, _ m: String?) {
        status = s
        message = m
    }

    private func startStreamIfPossible(force: Bool = false) {
        guard hubConnected, online != false, wantsStream || supportsStandby != false, force || peer == nil else { return }
        startStream()
    }

    private func startStream() {
        stopPeer()
        streamGeneration += 1
        let generation = streamGeneration
        let session = "s-\(Data.random(6).base64URL)"
        self.session = session
        peerStandby = !wantsStream
        if wantsStream {
            if status == .reconnecting {
                set(.reconnecting, "Reconnecting…")
            } else {
                set(.connecting, "Connecting…")
            }
        }
        offerTask = Task { [weak self] in
            guard let self else { return }
            do {
                let ice = try await ICECache.shared.servers(server: paired.server, camera: paired.camera.hubID, keys: keys)
                guard generation == streamGeneration else { return }
                let peer = try PeerConnection(iceServers: ice) { [weak self] e in self?.onPeer(e, generation) }
                peer.setSoundOn(wantsStream ? audible : false)
                self.peer = peer
                let sdp = try await peer.makeOffer()
                guard generation == streamGeneration, let hub else { return }
                // Re-check wantsStream after candidate gathering: if the user opened
                // the camera while we were gathering, ask for live media right away.
                let standby = !wantsStream
                peerStandby = standby
                peer.setSoundOn(standby ? false : audible)
                try await hub.send(try channel.seal(.offer(session: session, sdp: sdp, standby: standby)))
                try await Task.sleep(for: .seconds(10))
                if generation == streamGeneration, !(self.peer?.hasAnswer ?? true) {
                    if wantsStream { set(.reconnecting, "No answer from the camera. Retrying…") }
                    startStream()
                }
            } catch is CancellationError {
            } catch {
                guard generation == streamGeneration else { return }
                if wantsStream { set(.reconnecting, Self.streamErrorMessage(error)) }
                stopPeer()
                scheduleRetry(after: wantsStream ? 3 : 8)
            }
        }
    }

    /// Friendly status text while retrying a failed offer/ICE setup; hides raw
    /// Cocoa error codes such as `NSURLErrorDomain error -1009`.
    private static func streamErrorMessage(_ error: Error) -> String {
        if let urlError = error as? URLError {
            switch urlError.code {
            case .notConnectedToInternet, .networkConnectionLost, .dataNotAllowed,
                 .timedOut, .cannotConnectToHost, .cannotFindHost, .dnsLookupFailed,
                 .cancelled, .internationalRoamingOff:
                return "Reconnecting…"
            default:
                return "Connection failed. Retrying…"
            }
        }
        return error.localizedDescription
    }

    /// Promote an already-connected standby peer to live video in one RTT.
    private func enterLiveFromStandby(generation: Int) {
        liveTransitionTask?.cancel()
        if status != .live, status != .reconnecting { set(.connecting, "Connecting…") }
        liveTransitionTask = Task { [weak self] in
            guard let self else { return }
            do {
                _ = try await self.request(.live, timeout: 4)
                guard !Task.isCancelled, generation == self.streamGeneration else { return }
                if !self.wantsStream {
                    // User backed out while `.live` was in flight; return to standby.
                    self.peerStandby = true
                    self.peer?.setSoundOn(false)
                    _ = try? await self.request(.standby, timeout: 4)
                    return
                }
                self.peerStandby = false
                self.peer?.setSoundOn(self.audible)
                self.set(.live, nil)
                self.startStats()
            } catch is CancellationError {
            } catch CameraError.camera(let m) {
                guard !Task.isCancelled, generation == self.streamGeneration, self.wantsStream else { return }
                self.set(.reconnecting, m)
                try? await Task.sleep(for: .seconds(5))
                guard !Task.isCancelled, generation == self.streamGeneration, self.wantsStream else { return }
                if self.controlReady, self.peerStandby {
                    self.enterLiveFromStandby(generation: generation)
                } else {
                    self.startStreamIfPossible(force: true)
                }
            } catch {
                guard !Task.isCancelled, generation == self.streamGeneration, self.wantsStream else { return }
                self.set(.reconnecting, "Reconnecting…")
                self.startStream()
            }
        }
    }

    private func onPeer(_ e: PeerEvent, _ generation: Int) {
        guard generation == streamGeneration, let peer else { return }
        switch e {
        case .candidate(let srflx, let relay):
            peer.noteCandidate(srflx: srflx, relay: relay)
        case .gatheringComplete:
            peer.noteGatheringComplete()
        case .connection(let s):
            DebugLog.info("webrtc", "[\(name)] Peer connection -> \(s)")
            switch s {
            case .connected:
                disconnectGraceTask?.cancel()
                disconnectGraceTask = nil
                if wantsStream, !peerStandby {
                    peer.setSoundOn(audible)
                    set(.live, nil)
                    startStats()
                }
                if !controlReady, peer.isControlOpen {
                    onControlOpen(generation)
                }
            case .disconnected:
                // ICE disconnected is often transient (brief Wi-Fi hiccup or AP
                // roam): allow 3 s to self-recover before tearing down DTLS/video.
                guard disconnectGraceTask == nil else { break }
                disconnectGraceTask = Task { [weak self] in
                    try? await Task.sleep(for: .seconds(3))
                    guard !Task.isCancelled, let self, generation == self.streamGeneration else { return }
                    self.disconnectGraceTask = nil
                    if self.wantsStream { self.set(.reconnecting, "Connection lost. Reconnecting…") }
                    self.stopPeer()
                    self.scheduleRetry(after: self.wantsStream ? 1.0 : 5.0)
                }
            case .failed:
                disconnectGraceTask?.cancel()
                disconnectGraceTask = nil
                if wantsStream { set(.reconnecting, "Connection lost. Reconnecting…") }
                stopPeer()
                scheduleRetry(after: wantsStream ? 1.5 : 5.0)
            default:
                break
            }
        case .controlOpen:
            onControlOpen(generation)
        case .controlClosed:
            controlReady = false
            stateSyncTask?.cancel()
            stateSyncTask = nil
            failWaiting()
        case .control(let data):
            onControl(data)
        case .thumbsOpen:
            thumbsOpen = true
        case .thumb(let data):
            onThumb(data)
        }
    }

    private func onControlOpen(_ generation: Int) {
        guard !controlReady else { return }
        controlReady = true
        DebugLog.info("webrtc", "[\(name)] Control channel open")
        if wantsStream, peerStandby {
            enterLiveFromStandby(generation: generation)
        }
        // If the user tapped a push notification while we were connecting, start
        // playback IMMEDIATELY (the camera now plays live `.wbrec.part` on SD or RAM spool!).
        if let pending = pendingAlertPlayMs {
            pendingAlertPlayMs = nil
            DebugLog.info("alerts", "[\(name)] Executing deferred alert playback at \(pending)")
            Task { await self.play(at: Double(pending)) }
        }
        stateSyncTask?.cancel()
        stateSyncTask = Task { [weak self] in
            guard let self else { return }
            await self.syncInitialState(generation: generation)
            guard !Task.isCancelled, generation == self.streamGeneration, self.controlReady else { return }
            await self.sendPendingName()
            await self.refreshRecordings()
            if self.thumbnailsReady, self.latestPicture == nil {
                self.wantLatestThumb()
            }
            if self.isOwner { _ = try? await self.listDevices() }
        }
    }

    /// Fetch initial camera state with short retries so a transient timeout on the
    /// initial keyframe burst never leaves `state == nil` (which hides PTZ controls).
    private func syncInitialState(generation: Int) async {
        let hadState = state != nil
        for attempt in 0..<5 {
            guard !Task.isCancelled, generation == streamGeneration, controlReady else { return }
            // An unsolicited state push from the camera may already have arrived.
            if !hadState, state != nil { return }
            if let reply = try? await request(.getState, timeout: 4), case .state(let s) = reply {
                applyState(s)
                return
            }
            if hadState { return }
            let delay = min(Double(attempt + 1), 3)
            try? await Task.sleep(for: .seconds(delay))
        }
    }

    private func scheduleRetry(after seconds: Double) {
        retryTask?.cancel()
        retryTask = Task {
            try? await Task.sleep(for: .seconds(seconds))
            guard !Task.isCancelled else { return }
            startStreamIfPossible(force: true)
        }
    }

    private func stopPeer() {
        offerTask?.cancel()
        offerTask = nil
        disconnectGraceTask?.cancel()
        disconnectGraceTask = nil
        stateSyncTask?.cancel()
        stateSyncTask = nil
        liveTransitionTask?.cancel()
        liveTransitionTask = nil
        statsTask?.cancel()
        statsTask = nil
        thumbFlush?.cancel()
        thumbFlush = nil
        thumbBumpTask?.cancel()
        thumbBumpTask = nil
        if let s = session, let hub, peer != nil, let f = try? channel.seal(.hangup(session: s)) {
            Task { try? await hub.send(f) }
        }
        peer?.close()
        peer = nil
        grabber.clear()
        session = nil
        peerStandby = false
        controlReady = false
        thumbsOpen = false
        thumbWants = []
        scrub = nil
        failWaiting()
        talking = false
        mode = .live
        playSeq &+= 1
        playback = nil
        stats = nil
        viewers = nil
        setBoxes([])
    }

    private func stopStream() {
        retryTask?.cancel()
        streamGeneration += 1
        stopPeer()
    }

    private func startStats() {
        statsTask?.cancel()
        peer?.resetStats()
        statsTask = Task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard let peer else { return }
                if let s = await peer.videoStats(playback: mode == .playback) { stats = s }
            }
        }
    }

    // MARK: control channel

    private func onControl(_ data: Data) {
        guard let f = try? jsonDecoder.decode(ControlFrame.self, from: data), f.v == Wire.version else { return }
        if let id = f.id, let entry = waiting.removeValue(forKey: id) {
            entry.timeout.cancel()
            if case .ack(false, _, let message) = f.msg {
                entry.continuation.resume(throwing: CameraError.camera(message.map { $0.prefix(1).uppercased() + $0.dropFirst() } ?? "The camera refused."))
            } else {
                entry.continuation.resume(returning: f.msg)
            }
            return
        }
        switch f.msg {
        case .state(let s):
            applyState(s)
        case .motion(let a):
            motion = a
            if !a { setBoxes([]) }
        case .motionBoxes(let b): setBoxes(b)
        case .playback(let pos, let speed, let paused):
            if mode == .playback { playback = Playback(positionMs: Double(pos), speed: speed, paused: paused, at: Date()) }
        case .playbackEnded:
            notice = Notice(text: "Reached the end of the recording.", isError: false)
            setMode(.live)
        case .viewers(let l, let p): viewers = Viewers(live: Int(l), playback: Int(p))
        case .name(let n): applyName(n)
        case .privacy(let on):
            state?.privacy = on
            if on {
                motion = false
                setBoxes([])
            }
        case .joinRequest(let r): addPending(r)
        case .otaProgress(let s):
            otaStatus = s
            state?.ota = s
        case .storageConfig(let cfg):
            state?.storage = cfg
        case .storageStats(let stats):
            storageStats = stats
            state?.storageStats = stats
        default: break
        }
    }

    private func failWaiting() {
        let w = waiting
        waiting = [:]
        for entry in w.values {
            entry.timeout.cancel()
            entry.continuation.resume(throwing: CameraError.notConnected)
        }
    }

    func request(_ msg: ControlMsg, timeout: Double = 6) async throws -> ControlMsg {
        guard let peer, controlReady else { throw CameraError.notConnected }
        let id = nextID
        nextID &+= 1
        let data = try jsonEncoder.encode(ControlFrame(msg, id: id))
        return try await withCheckedThrowingContinuation { c in
            let timer = Task { [weak self] in
                try? await Task.sleep(for: .seconds(timeout))
                guard !Task.isCancelled, let entry = self?.waiting.removeValue(forKey: id) else { return }
                entry.continuation.resume(throwing: CameraError.timeout("\(msg)".components(separatedBy: "(").first ?? ""))
            }
            waiting[id] = (c, timer)
            guard peer.send(data) else {
                if let entry = waiting.removeValue(forKey: id) {
                    entry.timeout.cancel()
                    entry.continuation.resume(throwing: CameraError.notConnected)
                }
                return
            }
        }
    }

    /// Run a command; failures become a notice. Returns whether it worked.
    @discardableResult
    private func run(_ msg: ControlMsg) async -> ControlMsg? {
        do {
            return try await request(msg)
        } catch {
            notice = Notice(text: error.localizedDescription, isError: true)
            return nil
        }
    }

    private func applyState(_ s: CameraState) {
        state = s
        supportsStandby = s.standby
        let hasPtz = s.ptz != nil
        if cachedHasPTZ != hasPtz {
            cachedHasPTZ = hasPtz
            UserDefaults.standard.set(hasPtz, forKey: Self.ptzCacheKey(paired.id))
        }
        if let o = s.ota {
            otaStatus = o
        } else if case .checking = otaStatus {
            // Keep optimistic `.checking` while `startUpdate` is in flight.
        } else {
            otaStatus = nil
        }
        if let n = s.name, pendingName == nil { applyName(n) }
        viewers = Viewers(live: Int(s.viewers) - Int(s.playbackViewers), playback: Int(s.playbackViewers))
        // Older camera firmware ignores `Offer.standby` and streams live media at once:
        // tear down the standby peer when we're on the camera list so we don't waste bandwidth.
        if !wantsStream, peerStandby, !s.standby {
            stopStream()
        }
    }

    func refreshState() async {
        if case .state(let s)? = await run(.getState) {
            applyState(s)
        }
    }

    func refreshRecordings() async {
        let nowMs = UInt64(Date().timeIntervalSince1970 * 1000)
        let sinceMs = nowMs > 86_400_000 ? nowMs - 86_400_000 : 0

        var mergedSpans: [RecordingSpan] = []
        var mergedMotion: [MotionSpan] = []
        var effectiveNow = nowMs

        if controlReady,
           case .recordings(let spans, let motion, let camNow)? = try? await request(.listRecordings(fromMs: sinceMs, toMs: nowMs)) {
            localSpans = spans
            mergedSpans.append(contentsOf: spans)
            mergedMotion.append(contentsOf: motion)
            effectiveNow = camNow
        } else {
            localSpans = []
        }

        // Also load E2E encrypted R2 cloud manifests (works even when the camera is offline).
        if let cloud = try? await cloudClient.loadTimeline(sinceMs: sinceMs) {
            cloudSegments = cloud.segments
            for seg in cloud.segments {
                mergedSpans.append(RecordingSpan(startMs: seg.startMs, endMs: seg.endMs))
            }
            for m in cloud.motion {
                let classes = m.labels.compactMap { DetectClass(rawValue: $0) }
                let exists = mergedMotion.contains { abs(Int64($0.startMs) - Int64(m.startMs)) < 2_000 }
                if !exists {
                    mergedMotion.append(MotionSpan(startMs: m.startMs, endMs: m.endMs, peakPermille: m.peak, labels: classes))
                }
            }
        }

        if !mergedSpans.isEmpty || !mergedMotion.isEmpty {
            mergedSpans.sort { $0.startMs < $1.startMs }
            var coalesced: [RecordingSpan] = []
            for s in mergedSpans {
                if let last = coalesced.last, s.startMs <= last.endMs + 3_000 {
                    coalesced[coalesced.count - 1].endMs = max(last.endMs, s.endMs)
                } else {
                    coalesced.append(s)
                }
            }
            mergedMotion.sort { $0.startMs < $1.startMs }
            // Group continuous / nearby motion of the same kind (<= 2 min gap) so
            // sitting in front of the camera appears as one clean span on both the
            // timeline and the Motion list instead of flooding with dozens of short clips.
            var groupedMotion: [MotionSpan] = []
            for m in mergedMotion {
                if let last = groupedMotion.last {
                    let prevLabels = Set(last.labels.filter { $0 != .unknown })
                    let nextLabels = Set(m.labels.filter { $0 != .unknown })
                    let compatible = prevLabels.isEmpty || nextLabels.isEmpty || !prevLabels.isDisjoint(with: nextLabels)
                    if m.startMs <= last.endMs + 120_000 && compatible {
                        var combined = last
                        combined.endMs = max(last.endMs, m.endMs)
                        combined.peakPermille = max(last.peakPermille, m.peakPermille)
                        let mergedSet = prevLabels.union(nextLabels)
                        combined.labels = DetectClass.choices.filter { mergedSet.contains($0) }
                        groupedMotion[groupedMotion.count - 1] = combined
                        continue
                    }
                }
                groupedMotion.append(m)
            }
            recordings = Recordings(spans: coalesced, motion: groupedMotion, nowMs: effectiveNow)
        }
    }

    /// Update configurable smart local retention & E2E cloud backup settings (owner only).
    func setStorageConfig(_ config: StorageConfig) async -> Bool {
        let before = state?.storage
        state?.storage = config
        if await run(.setStorageConfig(config)) != nil {
            await refreshStorageStats()
            await refreshCloudUsage()
            return true
        }
        state?.storage = before
        return false
    }

    func refreshStorageStats() async {
        if controlReady, case .storageStats(let stats)? = try? await request(.getStorageStats) {
            storageStats = stats
            state?.storageStats = stats
        }
    }

    /// Fetch authoritative Cloudflare R2 storage usage (this camera + user's total across all cameras).
    func refreshCloudUsage() async {
        if let u = try? await cloudClient.fetchUsage() {
            cloudUsage = u
        }
    }

    func pinSegment(startMs: UInt64, pinned: Bool) {
        Task { _ = await run(.pinSegment(startMs: startMs, pinned: pinned)) }
    }

    // MARK: thumbnails

    /// Ask for pictures near these times (`urgent`: ahead of earlier wants,
    /// e.g. under a finger). Wants are batched into one request; a newer
    /// request replaces the camera's queue for us, so it repeats what is
    /// still unanswered.
    func wantThumbs(_ times: [UInt64], tolerance: UInt64, urgent: Bool = false) {
        // Load encrypted .wbthm files from R2 for any timestamp not backed by local SD
        // (e.g. RAM-spool cameras without an SD card, cloud-archived spans, or offline cameras).
        var localTimes: [UInt64] = []
        var cloudKeys: Set<String> = []
        for t in times {
            let onLocal = thumbnailsReady && hasLocalCoverage(at: t, marginMs: tolerance)
            if onLocal {
                localTimes.append(t)
            } else if let key = cloudSegments.first(where: { $0.startMs <= t + tolerance && $0.endMs + tolerance >= t })?.thmKey {
                if !fetchedCloudThumbs.contains(key) {
                    cloudKeys.insert(key)
                }
            } else if thumbnailsReady {
                localTimes.append(t)
            }
        }
        for key in cloudKeys.prefix(4) {
            fetchedCloudThumbs.insert(key)
            Task { [weak self] in
                guard let self, let entries = try? await cloudClient.fetchThumbnails(thmKey: key) else { return }
                for e in entries {
                    if let small = await ThumbStore.decode(e.jpeg) {
                        thumbs.addCloud(wallMs: e.wallMs, motion: e.motion, jpeg: e.jpeg, small: small)
                    }
                }
                scheduleThumbsRedraw()
            }
        }
        guard thumbnailsReady, !localTimes.isEmpty else { return }
        let now = Date()
        thumbWants.removeAll { now.timeIntervalSince($0.at) > 10 }
        let new = localTimes.filter { t in !thumbs.isAnswered(t) && !thumbWants.contains { $0.t == t } }
        guard !new.isEmpty else { return }
        let items = new.map { (t: $0, tolerance: tolerance, at: now) }
        thumbWants = urgent ? items + thumbWants : thumbWants + items
        guard thumbFlush == nil else { return }
        thumbFlush = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(60))
            self?.flushThumbs()
        }
    }

    private func flushThumbs() {
        thumbFlush = nil
        guard thumbnailsReady, let peer, !thumbWants.isEmpty else { return }
        let batch = thumbWants.prefix(ThumbReply.maxTimes)
        thumbReq &+= 1
        let msg = ControlMsg.thumbs(req: thumbReq, timesMs: batch.map(\.t), toleranceMs: batch.map(\.tolerance).max() ?? 0)
        // No id: the camera's ack isn't waited for; the pictures are the answer.
        if let data = try? jsonEncoder.encode(ControlFrame(msg)) { _ = peer.send(data) }
    }

    private func onThumb(_ data: Data) {
        guard let r = ThumbReply(data) else { return }
        thumbWants.removeAll { $0.t == r.askedMs }
        Task { [weak self] in
            let small = if let j = r.jpeg { await ThumbStore.decode(j) } else { UIImage?.none }
            guard let self else { return }
            thumbs.add(r, small: small, nowMs: UInt64(Date().timeIntervalSince1970 * 1000))
            scheduleThumbsRedraw()
        }
    }

    /// Coalesce thumbnail bursts (up to 64 arriving in ~1 s) so SwiftUI redraws
    /// at most every 50 ms (immediately while actively scrubbing).
    private func scheduleThumbsRedraw() {
        if scrub != nil {
            thumbBumpTask?.cancel()
            thumbBumpTask = nil
            thumbsVersion &+= 1
            return
        }
        guard thumbBumpTask == nil else { return }
        thumbBumpTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(50))
            guard let self, !Task.isCancelled else { return }
            self.thumbBumpTask = nil
            self.thumbsVersion &+= 1
        }
    }

    // MARK: commands

    func ptz(pan: Int, tilt: Int) {
        Task { await run(.ptz(pan: pan, tilt: tilt)) }
    }

    /// Privacy mode: the camera stops watching, listening, recording and
    /// alerting, and turns its lens away. Every viewer hears of it (`.privacy`).
    func setPrivacy(_ on: Bool) {
        let before = state?.privacy
        state?.privacy = on // feels instant; put back if the camera refuses
        if on {
            motion = false
            setBoxes([])
        }
        Task {
            if await run(.setPrivacy(on: on)) == nil, let before { state?.privacy = before }
        }
    }

    /// Developer mode: SSH into the camera as root with `password` (owner
    /// only; the caller asks for Face ID first). Off clears the password and
    /// stops SSH. Throws the camera's refusal.
    func setDevMode(_ on: Bool, password: String?) async throws {
        _ = try await request(.setDevMode(on: on, password: on ? password : nil))
        await refreshState()
    }

    struct UpdateCheck: Equatable {
        var current: String
        var available: OtaRelease?
        var upToDate: Bool
    }

    /// Ask the camera to check GitHub Releases for a signed firmware update (owner only).
    func checkUpdate() async throws -> UpdateCheck {
        let reply = try await request(.checkUpdate, timeout: 35)
        guard case .updateInfo(let current, let available, let upToDate) = reply else {
            throw CameraError.camera("Unexpected response from camera.")
        }
        return UpdateCheck(current: current, available: available, upToDate: upToDate)
    }

    /// Tell the camera to download, verify, flash and reboot into a signed GitHub Release (owner only;
    /// the caller asks for Face ID first). Progress arrives via `otaStatus`.
    func startUpdate(tag: String? = nil) async throws {
        otaStatus = .checking
        do {
            _ = try await request(.startUpdate(tag: tag), timeout: 15)
        } catch {
            if case .checking = otaStatus { otaStatus = nil }
            throw error
        }
    }

    /// Motion tracking: the camera turns to follow what moves.
    func setTracking(_ on: Bool) {
        let before = state?.tracking
        state?.tracking = on // feels instant; put back if the camera refuses
        Task {
            if await run(.setTracking(on: on)) == nil { state?.tracking = before }
        }
    }

    /// The camera sends an empty list when motion stops; if that is ever
    /// missed, boxes still fade after a few seconds without an update.
    private func setBoxes(_ b: [MotionBox]) {
        boxesExpiry?.cancel()
        boxesExpiry = nil
        if b != motionBoxes { motionBoxes = b }
        guard !b.isEmpty else { return }
        // The camera repeats unchanged boxes every second.
        boxesExpiry = Task { [weak self] in
            try? await Task.sleep(for: .seconds(3))
            guard !Task.isCancelled else { return }
            self?.motionBoxes = []
        }
    }

    func setNight(_ mode: NightMode) {
        Task {
            if await run(.night(mode)) != nil { state?.night = mode }
        }
    }

    private var playSeq = 0

    private func hasLocalCoverage(at ms: UInt64, marginMs: UInt64 = 5_000) -> Bool {
        localSpans.contains { s in
            let lo = s.startMs > marginMs ? s.startMs - marginMs : 0
            return ms >= lo && ms <= s.endMs + marginMs
        }
    }

    private func hasCloudCoverage(at ms: UInt64, marginMs: UInt64 = 10_000) -> Bool {
        cloudSegments.contains { s in
            let lo = s.startMs > marginMs ? s.startMs - marginMs : 0
            return ms >= lo && ms <= s.endMs + marginMs
        }
    }

    /// Play a recording at `ms`.
    ///
    /// Routing rule for cameras with both SD card and Cloudflare R2 cloud backup:
    /// - Segments already uploaded to R2 play directly from Cloud (`CloudPlayer`):
    ///   $0 TURN relay, $0 R2 egress, zero camera CPU/Wi-Fi load, and works offline.
    /// - Recent segments not yet in R2 (last 0–60 s) or non-cloud clips play from
    ///   the camera's local SD card over WebRTC.
    /// - If a camera returns `NotFound` (e.g. RAM-spool camera or evicted from SD),
    ///   we transparently fall back to Cloud playback.
    /// Called when the user taps a push alert: immediately jumps to Recordings and
    /// plays from 3 s before the alert timestamp (using the camera's live `.wbrec.part`
    /// on SD/RAM spool for brand-new alerts, or R2 `CloudPlayer` for already-archived ones).
    func requestAlertPlayback(at alertAtMs: UInt64) {
        let target = alertAtMs > 3_000 ? alertAtMs - 3_000 : alertAtMs
        alertPlaybackTrigger &+= 1
        DebugLog.info("alerts", "[\(name)] Requesting instant alert playback at \(target) (controlReady=\(controlReady))")
        if controlReady || hasCloudCoverage(at: target) {
            pendingAlertPlayMs = nil
            Task {
                await play(at: Double(target))
                await refreshRecordings()
            }
            return
        }
        pendingAlertPlayMs = target
        // In parallel with WebRTC connecting, check R2 cloud manifests right away so
        // older alerts (or offline cameras) start playing immediately via CloudPlayer!
        Task { [weak self] in
            guard let self else { return }
            await self.refreshRecordings()
            if self.pendingAlertPlayMs == target, self.hasCloudCoverage(at: target) {
                self.pendingAlertPlayMs = nil
                await self.play(at: Double(target))
            }
        }
    }

    func play(at ms: Double) async {
        playSeq &+= 1
        let seq = playSeq
        let start = UInt64(max(0, ms))
        let speed = playback?.speed ?? playbackSpeed

        // Prefer Cloudflare R2 whenever the segment is already archived in cloud.
        if hasCloudCoverage(at: start) {
            DebugLog.info("playback", "[\(name)] Playing from Cloud R2 at \(start) (\(speed)x)")
            if controlReady, mode == .playback, !isCloudPlayback {
                _ = try? await request(.live)
            }
            guard seq == playSeq else { return }
            peer?.setSoundOn(false)
            setMode(.playback, Playback(positionMs: Double(start), speed: speed, paused: false, buffering: true, at: Date()))
            cloudPlayer.start(
                client: cloudClient,
                segments: cloudSegments,
                at: start,
                speed: speed,
                muted: !audible
            )
            return
        }

        // Otherwise play from the camera (live `.wbrec.part` on SD/RAM spool or completed SD segments).
        cloudPlayer.stop()
        if controlReady {
            DebugLog.info("playback", "[\(name)] Requesting camera playback at \(start) (\(speed)x)")
            do {
                _ = try await request(.play(startMs: start, speed: speed))
                guard seq == playSeq else { return }
                if !peerStandby { peer?.setSoundOn(audible) }
                setMode(.playback, Playback(positionMs: Double(start), speed: speed, paused: false, at: Date()))
                return
            } catch {
                guard seq == playSeq else { return }
                DebugLog.warn("playback", "[\(name)] Camera play failed (\(error.localizedDescription)); checking Cloud R2")
                // Refresh cloud timeline once in case the clip was just uploaded from RAM spool.
                await refreshRecordings()
                guard seq == playSeq else { return }
                if hasCloudCoverage(at: start) {
                    DebugLog.info("playback", "[\(name)] Falling back to Cloud R2 at \(start)")
                    peer?.setSoundOn(false)
                    setMode(.playback, Playback(positionMs: Double(start), speed: speed, paused: false, at: Date()))
                    cloudPlayer.start(
                        client: cloudClient,
                        segments: cloudSegments,
                        at: start,
                        speed: speed,
                        muted: !audible
                    )
                    return
                }
                notice = Notice(text: error.localizedDescription, isError: true)
                return
            }
        }

        DebugLog.warn("playback", "[\(name)] No local or cloud recording at \(start)")
        notice = Notice(text: "No recording at that time.", isError: true)
    }

    func togglePause() {
        guard let p = playback else { return }
        if isCloudPlayback {
            cloudPlayer.setPaused(!p.paused)
            return
        }
        Task {
            if await run(p.paused ? .resume : .pause) != nil, let now = playback {
                playback = Playback(positionMs: now.position(at: Date()), speed: now.speed, paused: !p.paused, at: Date())
            }
        }
    }

    func setSpeed(_ speed: Double) {
        playbackSpeed = speed
        guard mode == .playback else { return }
        if isCloudPlayback {
            cloudPlayer.setSpeed(speed)
            return
        }
        Task {
            if await run(.setSpeed(speed)) != nil, let now = playback {
                playback = Playback(positionMs: now.position(at: Date()), speed: speed, paused: now.paused, at: Date())
            }
        }
    }

    func goLive() {
        playSeq &+= 1
        let seq = playSeq
        let wasCloud = isCloudPlayback
        cloudPlayer.stop()
        if wasCloud {
            setMode(.live)
            if !peerStandby { peer?.setSoundOn(audible) }
            return
        }
        Task {
            _ = try? await request(.live)
            if seq == playSeq { setMode(.live) }
        }
    }

    private func setMode(_ m: Mode, _ p: Playback? = nil) {
        mode = m
        if m == .playback { setBoxes([]) }
        playback = m == .playback ? p : nil
        peer?.resetStats()
    }

    /// Whether the Talk button is held. Asking for the microphone is async:
    /// a quick tap can let go before it answers, and the mic must then stay off.
    private var wantsTalk = false

    func setTalking(_ on: Bool) {
        wantsTalk = on
        guard let peer else { return }
        if !on {
            peer.setTalking(false)
            talking = false
            return
        }
        guard !talking else { return }
        Task {
            guard await AVAudioApplication.requestRecordPermission() else {
                wantsTalk = false
                notice = Notice(text: "Allow the microphone in Settings to talk through the camera.", isError: true)
                return
            }
            guard self.peer === peer, wantsTalk, !talking else { return }
            peer.setTalking(true)
            talking = true
        }
    }

    /// A still from the shown stream, rendered off the main thread so taking a
    /// photo never stutters the live video UI.
    /// Keep what the camera screen shows now, for the camera list.
    func keepLastFrame() async {
        let g = grabber
        let image = await Task.detached(priority: .utility) {
            g.snapshot()?.preparingThumbnail(of: CGSize(width: ThumbStore.tileMaxPx * 2, height: ThumbStore.tileMaxPx * 9 / 8))
        }.value
        if let image { lastFrame = (image, Date()) }
    }

    /// The newest picture of this camera this iPhone has: the last live
    /// frame seen here or the newest recording thumbnail.
    var latestPicture: (image: UIImage, at: Date)? {
        _ = thumbsVersion
        let thumb = thumbs.newest.map { ($0.small, Date(timeIntervalSince1970: Double($0.wallMs) / 1000)) }
        switch (lastFrame, thumb) {
        case let (f?, t?): return f.at >= t.1 ? f : (image: t.0, at: t.1)
        case let (f?, nil): return f
        case let (nil, t?): return (image: t.0, at: t.1)
        case (nil, nil): return nil
        }
    }

    /// Ask the camera for its newest recording thumbnail (camera list).
    func wantLatestThumb() {
        let now = UInt64(Date().timeIntervalSince1970 * 1000)
        var times = [now]
        // Not recording now: the end of the newest recording instead.
        if let last = recordings?.spans.max(by: { $0.endMs < $1.endMs })?.endMs, last + Self.latestTolerance < now {
            times.append(last)
        }
        wantThumbs(times, tolerance: Self.latestTolerance, urgent: true)
    }

    /// The camera's limit (MAX_THUMB_TOLERANCE_MS).
    private static let latestTolerance: UInt64 = 10 * 60 * 1000

    func snapshotAsync() async -> UIImage? {
        let g = grabber
        return await Task.detached(priority: .userInitiated) { g.snapshot() }.value
    }

    // MARK: devices

    private func addPending(_ r: PendingJoin) {
        guard isOwner, !pendingJoins.contains(where: { $0.requestID == r.requestID }) else { return }
        pendingJoins.append(r)
    }

    func listDevices() async throws -> (devices: [DeviceSummary], you: String) {
        guard case .devices(let d, let pending, let you) = try await request(.listDevices) else { throw CameraError.camera("Unexpected reply.") }
        if isOwner { pendingJoins = pending }
        return (d, you)
    }

    func createInvite() async throws -> (secret: String, expiresMs: UInt64) {
        guard case .invite(let s, let e) = try await request(.createInvite) else { throw CameraError.camera("Unexpected reply.") }
        return (s, e)
    }

    func approve(_ r: PendingJoin, asOwner: Bool) async throws {
        _ = try await request(.approveJoin(requestID: r.requestID, owner: asOwner))
        pendingJoins.removeAll { $0.requestID == r.requestID }
    }

    func deny(_ r: PendingJoin) async throws {
        _ = try await request(.denyJoin(requestID: r.requestID))
        pendingJoins.removeAll { $0.requestID == r.requestID }
    }

    func revoke(_ deviceID: String) async throws {
        _ = try await request(.revokeDevice(deviceID: deviceID))
    }

    // MARK: name and leaving

    /// Owner only: rename the camera for every device.
    func rename(_ name: String) async throws {
        guard let n = CameraName.clean(name) else { throw CameraError.camera("Use 1 to \(CameraName.maxLength) characters.") }
        _ = try await request(.setName(n))
        applyName(n)
    }

    /// Rename once connected (right after setup the stream isn't up yet).
    func renameWhenConnected(_ name: String) {
        guard let n = CameraName.clean(name), n != paired.camera.name else { return }
        pendingName = n
        applyName(n)
        if controlReady { Task { await sendPendingName() } }
    }

    private func sendPendingName() async {
        guard let n = pendingName, isOwner else { pendingName = nil; return }
        if (try? await request(.setName(n))) != nil { pendingName = nil }
    }

    /// Take this iPhone off the camera (the camera stops trusting it).
    func leave() async throws {
        _ = try await request(.revokeDevice(deviceID: keys.id))
    }

    private func applyName(_ n: String) {
        guard n != paired.camera.name else { return }
        paired.camera.name = n
        onRenamed?(paired)
    }
}

/// TURN credentials last 24 h; reuse them for 12 and coalesce concurrent
/// fetches (e.g. launch pre-warm + immediate stream offer).
actor ICECache {
    static let shared = ICECache()
    private var cache: [String: (servers: [ICE.Server], until: Date)] = [:]
    private var inflight: [String: Task<[ICE.Server], Error>] = [:]

    func servers(server: URL, camera: String, keys: any DeviceKeys) async throws -> [ICE.Server] {
        let key = "\(server.absoluteString)|\(camera)"
        if let c = cache[key], c.until > Date() { return c.servers }
        if let existing = inflight[key] { return try await existing.value }
        let task = Task { try await ICE.servers(server: server, camera: camera, keys: keys) }
        inflight[key] = task
        defer { inflight.removeValue(forKey: key) }
        let s = try await task.value
        cache[key] = (s, Date().addingTimeInterval(12 * 3600))
        return s
    }
}
