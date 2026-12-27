// One WebRTC connection to a camera, following whitebox-rebirth's layout:
// four m-lines in a fixed order (live video, live audio sendrecv for
// talk-back, recorded video, recorded audio) plus the "control" data channel,
// and a "thumbs" one the camera sends recording thumbnails on.
// The camera plays recordings on the second pair while live pauses for us.
//
// Signaling is the caller's job (sealed through the hub); this type only
// produces an offer whose candidates have settled and accepts the answer.
@preconcurrency import WebRTC
import AVFoundation
import WhiteboxKit

/// Events from WebRTC's threads, delivered on the main actor.
enum PeerEvent: Sendable {
    case connection(RTCPeerConnectionState)
    case controlOpen
    case controlClosed
    case control(Data)
    case thumbsOpen
    /// A binary `ThumbReply` from the thumbs channel.
    case thumb(Data)
    case candidate(srflx: Bool, relay: Bool)
    case gatheringComplete
}

final class PeerConnection {
    static let factory: RTCPeerConnectionFactory = {
        RTCInitializeSSL()
        // Our own audio device: WebRTC's keeps the microphone open whenever
        // audio plays (AudioDevice.swift).
        return RTCPeerConnectionFactory(encoderFactory: RTCDefaultVideoEncoderFactory(), decoderFactory: RTCDefaultVideoDecoderFactory(), audioDevice: AudioDevice.shared)
    }()

    private let pc: RTCPeerConnection
    private let observer: Observer
    private let dc: RTCDataChannel
    private let thumbsDC: RTCDataChannel?
    private let talkTransceiver: RTCRtpTransceiver
    private var micTrack: RTCAudioTrack?
    let liveVideo: RTCVideoTrack?
    let recVideo: RTCVideoTrack?
    private let liveAudio: RTCAudioTrack?
    private let recAudio: RTCAudioTrack?
    private var lastBytes: Double = 0
    private var lastTs: Double = 0
    private var lastJitterDelay: Double = 0
    private var lastJitterEmitted: Double = 0
    private var lastDecodeTime: Double = 0
    private var lastFramesDecoded: Double = 0
    private var lastAssemblyTime: Double = 0
    private var lastFramesAssembled: Double = 0
    private var lastJitterBufferMs: Double?
    private var lastDecodeMs: Double?
    private var lastAssemblyMs: Double?

    private var hasSrflx = false
    private var hasRelay = false
    private var firstUseful: Date?
    private var lastUseful = Date.distantPast
    private var gatheringDone = false

    init(iceServers: [ICE.Server], relayOnly: Bool = false, onEvent: @escaping @MainActor (PeerEvent) -> Void) throws {
        let config = RTCConfiguration()
        config.iceServers = iceServers.map { RTCIceServer(urlStrings: $0.urls, username: $0.username, credential: $0.credential) }
        config.sdpSemantics = .unifiedPlan
        config.bundlePolicy = .maxBundle
        config.rtcpMuxPolicy = .require
        config.continualGatheringPolicy = .gatherOnce
        config.iceTransportPolicy = relayOnly ? .relay : .all
        let observer = Observer(onEvent)
        guard let pc = Self.factory.peerConnection(with: config, constraints: RTCMediaConstraints(mandatoryConstraints: nil, optionalConstraints: nil), delegate: observer) else {
            throw CameraError.webrtc("could not create a peer connection")
        }
        func transceiver(_ kind: RTCRtpMediaType, _ dir: RTCRtpTransceiverDirection) throws -> RTCRtpTransceiver {
            let i = RTCRtpTransceiverInit()
            i.direction = dir
            guard let t = pc.addTransceiver(of: kind, init: i) else { throw CameraError.webrtc("could not add a transceiver") }
            return t
        }
        // Order matters: live pair first, recorded pair second.
        let liveV = try transceiver(.video, .recvOnly)
        let liveA = try transceiver(.audio, .sendRecv)
        let recV = try transceiver(.video, .recvOnly)
        let recA = try transceiver(.audio, .recvOnly)
        let dcConfig = RTCDataChannelConfiguration()
        dcConfig.isOrdered = true
        guard let dc = pc.dataChannel(forLabel: Wire.controlChannel, configuration: dcConfig) else {
            throw CameraError.webrtc("could not open the control channel")
        }
        dc.delegate = observer
        // Its own unordered channel: a burst of pictures never queues ahead of
        // control replies, and one lost packet won't head-of-line block later thumbs.
        let thumbsConfig = RTCDataChannelConfiguration()
        thumbsConfig.isOrdered = false
        let thumbsDC = pc.dataChannel(forLabel: Wire.thumbsChannel, configuration: thumbsConfig)
        thumbsDC?.delegate = observer
        self.thumbsDC = thumbsDC
        self.pc = pc
        self.observer = observer
        self.dc = dc
        talkTransceiver = liveA
        liveVideo = liveV.receiver.track as? RTCVideoTrack
        recVideo = recV.receiver.track as? RTCVideoTrack
        liveAudio = liveA.receiver.track as? RTCAudioTrack
        recAudio = recA.receiver.track as? RTCAudioTrack
    }

    /// Create the offer and wait until it carries the candidates worth having
    /// (non-trickle). Like the web client: once a server-reflexive or relay
    /// candidate is in, send after 150 ms without a new one; never wait more
    /// than 1.5 s. Gathering often never reports "complete" with Cloudflare's
    /// STUN/TURN list.
    func makeOffer() async throws -> String {
        let constraints = RTCMediaConstraints(mandatoryConstraints: nil, optionalConstraints: nil)
        let offer: RTCSessionDescription = try await withCheckedThrowingContinuation { c in
            pc.offer(for: constraints) { sdp, error in
                if let sdp { c.resume(returning: sdp) } else { c.resume(throwing: error ?? CameraError.webrtc("no offer")) }
            }
        }
        try await withCheckedThrowingContinuation { (c: CheckedContinuation<Void, Error>) in
            pc.setLocalDescription(offer) { error in
                if let error { c.resume(throwing: error) } else { c.resume() }
            }
        }
        let started = Date()
        while Date().timeIntervalSince(started) < 1.5 {
            if gatheringDone { break }
            let now = Date()
            if hasSrflx, hasRelay, now.timeIntervalSince(lastUseful) > 0.08 { break }
            if let first = firstUseful {
                if now.timeIntervalSince(lastUseful) > 0.12 { break }
                if now.timeIntervalSince(first) > 0.35 { break }
            }
            try await Task.sleep(for: .milliseconds(15))
        }
        guard let sdp = pc.localDescription?.sdp else { throw CameraError.webrtc("no local description") }
        return sdp
    }

    func noteCandidate(srflx: Bool, relay: Bool) {
        guard srflx || relay else { return }
        let now = Date()
        if firstUseful == nil { firstUseful = now }
        lastUseful = now
        hasSrflx = hasSrflx || srflx
        hasRelay = hasRelay || relay
    }

    func noteGatheringComplete() {
        gatheringDone = true
    }

    func accept(answer sdp: String) async throws {
        let answer = RTCSessionDescription(type: .answer, sdp: sdp)
        try await withCheckedThrowingContinuation { (c: CheckedContinuation<Void, Error>) in
            pc.setRemoteDescription(answer) { error in
                if let error { c.resume(throwing: error) } else { c.resume() }
            }
        }
    }

    var hasAnswer: Bool { pc.remoteDescription != nil }
    var isControlOpen: Bool { dc.readyState == .open }

    func send(_ data: Data) -> Bool {
        dc.readyState == .open && dc.sendData(RTCDataBuffer(data: data, isBinary: false))
    }

    /// Talk-back: the microphone track is attached only while talking, so the
    /// mic (and its indicator) is off the rest of the time.
    func setTalking(_ on: Bool) {
        // The device opens the microphone only on our say-so (AudioDevice.swift).
        AudioDevice.shared.setTalk(on)
        if on {
            if micTrack == nil {
                // WebRTC's echo canceller keeps the camera's own audio (playing
                // on our speaker) out of what we send; iOS voice processing is off.
                let processing = ["googEchoCancellation": "true", "googNoiseSuppression": "true", "googAutoGainControl": "true", "googHighpassFilter": "true"]
                let source = Self.factory.audioSource(with: RTCMediaConstraints(mandatoryConstraints: processing, optionalConstraints: nil))
                micTrack = Self.factory.audioTrack(with: source, trackId: "talk")
            }
            micTrack?.isEnabled = true
            talkTransceiver.sender.track = micTrack
        } else {
            micTrack?.isEnabled = false
            talkTransceiver.sender.track = nil
        }
    }

    func setSoundOn(_ on: Bool) {
        liveAudio?.isEnabled = on
        recAudio?.isEnabled = on
    }

    /// Video stats of the shown track (index 0 live, 2 recorded).
    func videoStats(playback: Bool) async -> StreamStats? {
        let transceivers = pc.transceivers
        let idx = playback ? 2 : 0
        guard idx < transceivers.count else { return nil }
        let mid = transceivers[idx].mid
        let report: RTCStatisticsReport = await withCheckedContinuation { c in
            pc.statistics { c.resume(returning: $0) }
        }
        var rttMs: Double?
        let selectedPairID = report.statistics.values
            .first { $0.type == "transport" }?
            .values["selectedCandidatePairId"] as? String
        if let pairID = selectedPairID, let pair = report.statistics[pairID],
           let rtt = (pair.values["currentRoundTripTime"] as? NSNumber)?.doubleValue, rtt >= 0 {
            rttMs = rtt * 1000
        } else if let pair = report.statistics.values.first(where: {
            $0.type == "candidate-pair"
                && ($0.values["state"] as? String) == "succeeded"
                && ($0.values["nominated"] as? NSNumber)?.boolValue == true
        }), let rtt = (pair.values["currentRoundTripTime"] as? NSNumber)?.doubleValue, rtt >= 0 {
            rttMs = rtt * 1000
        }
        for s in report.statistics.values where s.type == "inbound-rtp" {
            let v = s.values
            guard (v["kind"] as? String) == "video", (v["mid"] as? String) == mid,
                  let bytes = (v["bytesReceived"] as? NSNumber)?.doubleValue, bytes > 0 else { continue }
            let ts = s.timestamp_us / 1000

            let jbDelay = (v["jitterBufferDelay"] as? NSNumber)?.doubleValue
            let jbEmitted = (v["jitterBufferEmittedCount"] as? NSNumber)?.doubleValue
            let decTime = (v["totalDecodeTime"] as? NSNumber)?.doubleValue
            let decoded = (v["framesDecoded"] as? NSNumber)?.doubleValue
            let asmTime = (v["totalAssemblyTime"] as? NSNumber)?.doubleValue
            let assembled = (v["framesAssembledFromMultiplePackets"] as? NSNumber)?.doubleValue

            var jitterBufferMs = lastJitterBufferMs
            if let jbDelay, let jbEmitted {
                let dEmitted = jbEmitted - lastJitterEmitted
                let dDelay = jbDelay - lastJitterDelay
                if lastJitterEmitted > 0, dEmitted > 0, dDelay >= 0 {
                    jitterBufferMs = (dDelay / dEmitted) * 1000
                } else if lastJitterEmitted == 0, jbEmitted > 0, jbDelay >= 0 {
                    jitterBufferMs = (jbDelay / jbEmitted) * 1000
                }
                (lastJitterDelay, lastJitterEmitted) = (jbDelay, jbEmitted)
                lastJitterBufferMs = jitterBufferMs
            }

            var decodeMs = lastDecodeMs
            if let decTime, let decoded {
                let dDecoded = decoded - lastFramesDecoded
                let dTime = decTime - lastDecodeTime
                if lastFramesDecoded > 0, dDecoded > 0, dTime >= 0 {
                    decodeMs = (dTime / dDecoded) * 1000
                } else if lastFramesDecoded == 0, decoded > 0, decTime >= 0 {
                    decodeMs = (decTime / decoded) * 1000
                }
                (lastDecodeTime, lastFramesDecoded) = (decTime, decoded)
                lastDecodeMs = decodeMs
            }

            var assemblyMs = lastAssemblyMs
            if let asmTime, let assembled {
                let dAssembled = assembled - lastFramesAssembled
                let dTime = asmTime - lastAssemblyTime
                if lastFramesAssembled > 0, dAssembled > 0, dTime >= 0 {
                    assemblyMs = (dTime / dAssembled) * 1000
                } else if lastFramesAssembled == 0, assembled > 0, asmTime >= 0 {
                    assemblyMs = (asmTime / assembled) * 1000
                }
                (lastAssemblyTime, lastFramesAssembled) = (asmTime, assembled)
                lastAssemblyMs = assemblyMs
            }

            defer { (lastBytes, lastTs) = (bytes, ts) }
            guard lastTs > 0, ts > lastTs else { return nil }

            let latencyMs: Double? = if rttMs != nil || jitterBufferMs != nil {
                (rttMs ?? 0) / 2 + (assemblyMs ?? 0) + (jitterBufferMs ?? 0) + (decodeMs ?? 0)
            } else {
                nil
            }

            return StreamStats(
                width: (v["frameWidth"] as? NSNumber)?.intValue,
                height: (v["frameHeight"] as? NSNumber)?.intValue,
                fps: (v["framesPerSecond"] as? NSNumber)?.doubleValue ?? 0,
                kbps: (bytes - lastBytes) * 8 / (ts - lastTs),
                latencyMs: latencyMs,
                rttMs: rttMs,
                jitterBufferMs: jitterBufferMs
            )
        }
        return nil
    }

    func resetStats() {
        (lastBytes, lastTs) = (0, 0)
        (lastJitterDelay, lastJitterEmitted) = (0, 0)
        (lastDecodeTime, lastFramesDecoded) = (0, 0)
        (lastAssemblyTime, lastFramesAssembled) = (0, 0)
        (lastJitterBufferMs, lastDecodeMs, lastAssemblyMs) = (nil, nil, nil)
    }

    func close() {
        setTalking(false)
        dc.close()
        thumbsDC?.close()
        pc.close()
    }

    /// WebRTC calls these on its own threads; everything is forwarded to the
    /// main actor as plain values.
    private final class Observer: NSObject, RTCPeerConnectionDelegate, RTCDataChannelDelegate, @unchecked Sendable {
        let onEvent: @MainActor (PeerEvent) -> Void

        init(_ onEvent: @escaping @MainActor (PeerEvent) -> Void) {
            self.onEvent = onEvent
        }

        nonisolated private func emit(_ e: PeerEvent) {
            let f = onEvent
            Task { @MainActor in f(e) }
        }

        nonisolated func peerConnection(_ pc: RTCPeerConnection, didChange state: RTCPeerConnectionState) {
            DebugLog.info("webrtc", "RTCPeerConnectionState -> \(state.rawValue)")
            emit(.connection(state))
        }

        nonisolated func peerConnection(_ pc: RTCPeerConnection, didGenerate candidate: RTCIceCandidate) {
            let srflx = candidate.sdp.contains(" typ srflx")
            let relay = candidate.sdp.contains(" typ relay")
            if srflx || relay {
                DebugLog.debug("webrtc", "ICE candidate (\(relay ? "relay/TURN" : "srflx"))")
                emit(.candidate(srflx: srflx, relay: relay))
            }
        }

        nonisolated func peerConnection(_ pc: RTCPeerConnection, didChange newState: RTCIceGatheringState) {
            DebugLog.debug("webrtc", "ICE gathering -> \(newState.rawValue)")
            if newState == .complete { emit(.gatheringComplete) }
        }

        nonisolated func dataChannelDidChangeState(_ dc: RTCDataChannel) {
            if dc.label == Wire.thumbsChannel {
                if dc.readyState == .open { emit(.thumbsOpen) }
                return
            }
            switch dc.readyState {
            case .open: emit(.controlOpen)
            case .closed: emit(.controlClosed)
            default: break
            }
        }

        nonisolated func dataChannel(_ dc: RTCDataChannel, didReceiveMessageWith buffer: RTCDataBuffer) {
            emit(dc.label == Wire.thumbsChannel ? .thumb(buffer.data) : .control(buffer.data))
        }

        nonisolated func peerConnection(_ pc: RTCPeerConnection, didChange stateChanged: RTCSignalingState) {}
        nonisolated func peerConnection(_ pc: RTCPeerConnection, didAdd stream: RTCMediaStream) {}
        nonisolated func peerConnection(_ pc: RTCPeerConnection, didRemove stream: RTCMediaStream) {}
        nonisolated func peerConnectionShouldNegotiate(_ pc: RTCPeerConnection) {}
        nonisolated func peerConnection(_ pc: RTCPeerConnection, didChange newState: RTCIceConnectionState) {
            DebugLog.info("webrtc", "ICE connection -> \(newState.rawValue)")
        }
        nonisolated func peerConnection(_ pc: RTCPeerConnection, didRemove candidates: [RTCIceCandidate]) {}
        nonisolated func peerConnection(_ pc: RTCPeerConnection, didOpen dataChannel: RTCDataChannel) {}
    }
}

struct StreamStats: Equatable {
    var width: Int?
    var height: Int?
    var fps: Double
    var kbps: Double
    /// Estimated live stream latency in milliseconds (one-way network + assembly + jitter buffer + decode).
    var latencyMs: Double?
    /// Selected ICE candidate pair round-trip time in milliseconds.
    var rttMs: Double?
    /// Current video jitter buffer delay in milliseconds.
    var jitterBufferMs: Double?
}

enum CameraError: LocalizedError {
    case webrtc(String)
    case notConnected
    case camera(String)
    case timeout(String)

    var errorDescription: String? {
        switch self {
        case .webrtc(let m): "Video connection failed: \(m)."
        case .notConnected: "Not connected to the camera."
        case .camera(let m): m
        case .timeout(let what): "The camera didn't answer (\(what))."
        }
    }
}


