// WebRTC's own iOS audio device plays and records through one
// voice-processing unit whose input is always on, so iOS shows the
// microphone in use (and holds it) for as long as any camera audio plays,
// even with no microphone track attached. This device replaces it:
//
// * Playing only: an output-only AVAudioEngine under the `.playback`
//   category. The microphone is never opened.
// * Recording, only while the app says Talk is held (`setTalk`): WebRTC asks
//   to record whenever the talk-back channel exists, track or not, so its
//   request alone never opens the microphone. `.playAndRecord` with voice processing on, so the
//   camera's audio is cancelled from what we send. Playback goes through the
//   same engine meanwhile.
// * When recording stops the engine is rebuilt output-only, which closes the
//   microphone again.
//
// WebRTC calls this on its worker thread, which the app's main thread often
// waits on (peer connection calls are synchronous underneath). Audio session
// and engine changes take up to hundreds of milliseconds, so they never run
// there: WebRTC's calls only record the wanted state, and a private queue
// builds the engine for it (skipping rebuilds that change nothing).
//
// WebRTC pulls 16-bit PCM to play and is handed 16-bit PCM we record; both
// at 48 kHz mono here (AVAudioEngine converts to and from the hardware).
@preconcurrency import AVFoundation
@preconcurrency import WebRTC

nonisolated final class AudioDevice: NSObject, RTCAudioDevice, @unchecked Sendable {
    static let shared = AudioDevice()

    private static let rate = 48_000.0
    private static let ioBuffer = 0.01
    private let format = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: AudioDevice.rate, channels: 1, interleaved: true)!

    /// Guards the wanted state and cached parameters: held only for a few
    /// instructions, never during audio session or engine work.
    private let lock = NSLock()
    private var delegate: RTCAudioDeviceDelegate?
    private var playing = false
    private var recording = false
    private var playoutReady = false
    private var recordingReady = false
    private var latencyIn: TimeInterval = 0
    private var latencyOut: TimeInterval = 0
    private var rebuildQueued = false
    /// Talk is held (from the app). Recording needs both this and WebRTC's request.
    private var talk = false
    /// Camera IDs currently being watched on screen. Playout only runs while
    /// at least one camera is open, so standby WebRTC peers on the camera list
    /// never activate AVAudioSession or interrupt other audio.
    private var watchers: Set<String> = []

    /// Watchdog timer (on `queue` only): restarts the engine if iOS stopped it
    /// without firing a notification.
    private var watchdogTimer: DispatchSourceTimer?

    /// Everything below is touched only on `queue` (and the render/tap
    /// blocks, which read what was set before their engine started).
    private let queue = DispatchQueue(label: "sh.whitebox.audio", qos: .userInitiated)
    private var engine: AVAudioEngine?
    /// The state `engine` was built for.
    private var built: (playing: Bool, recording: Bool) = (false, false)
    private var playoutBlock: RTCAudioDeviceGetPlayoutDataBlock?
    private var recordBlock: RTCAudioDeviceDeliverRecordedDataBlock?
    private var converter: AVAudioConverter?
    private var loggedMicFailure = false
    private var observers: [NSObjectProtocol] = []
    private var builds = 0
    /// Forced restarts in the current 10 s window: stops a rebuild loop.
    private var restarts: [Date] = []

    // MARK: parameters (fixed rate and size: AVAudioEngine converts)

    var deviceInputSampleRate: Double { Self.rate }
    var inputIOBufferDuration: TimeInterval { Self.ioBuffer }
    var inputNumberOfChannels: Int { 1 }
    var inputLatency: TimeInterval { lock.withLock { latencyIn } }
    var deviceOutputSampleRate: Double { Self.rate }
    var outputIOBufferDuration: TimeInterval { Self.ioBuffer }
    var outputNumberOfChannels: Int { 1 }
    /// The real output delay (measured when the engine is built), for
    /// WebRTC's A/V sync and echo cancellation.
    var outputLatency: TimeInterval { lock.withLock { latencyOut } }

    var isInitialized: Bool { lock.withLock { delegate != nil } }
    var isPlayoutInitialized: Bool { lock.withLock { playoutReady } }
    var isPlaying: Bool { lock.withLock { playing } }
    var isRecordingInitialized: Bool { lock.withLock { recordingReady } }
    var isRecording: Bool { lock.withLock { recording } }

    // MARK: WebRTC's calls: record what is wanted, return at once

    func initialize(with delegate: RTCAudioDeviceDelegate) -> Bool {
        lock.withLock { self.delegate = delegate }
        queue.async { [self] in
            let center = NotificationCenter.default
            observers.forEach(center.removeObserver)
            // A phone call or a route change can stop the engine: rebuild it.
            observers = [
                center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { [weak self] n in
                    let type = (n.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt).flatMap(AVAudioSession.InterruptionType.init)
                    if type == .ended, let self { self.queue.async { self.rebuild(force: true) } }
                },
                center.addObserver(forName: .AVAudioEngineConfigurationChange, object: nil, queue: nil) { [weak self] n in
                    guard let self, let changed = n.object as? AVAudioEngine else { return }
                    queue.async {
                        // Only a change that stopped our engine matters.
                        // Turning on voice processing causes one right after
                        // the build (the hardware format changes), which stops
                        // the engine: build again for the new configuration.
                        guard changed === self.engine, !changed.isRunning else { return }
                        print("whitebox: audio configuration changed, engine stopped: rebuilding")
                        self.restart()
                    }
                },
            ]
        }
        return true
    }

    func terminateDevice() -> Bool {
        lock.withLock {
            playing = false
            recording = false
            delegate = nil
        }
        queue.async { [self] in
            observers.forEach(NotificationCenter.default.removeObserver)
            observers = []
            rebuild()
        }
        return true
    }

    func initializePlayout() -> Bool {
        lock.withLock { playoutReady = true }
        return true
    }

    func startPlayout() -> Bool { want { $0.playing = true } }
    func stopPlayout() -> Bool { want { $0.playing = false } }

    func initializeRecording() -> Bool {
        lock.withLock { recordingReady = true }
        return true
    }

    func startRecording() -> Bool { want { $0.recording = true } }
    func stopRecording() -> Bool { want { $0.recording = false } }

    /// The app: Talk is held (true) or released.
    func setTalk(_ on: Bool) {
        _ = want { $0.talk = on }
    }

    /// The app: a camera screen opened (`on == true`) or closed (`on == false`).
    func setWatching(_ id: String, _ on: Bool) {
        _ = want {
            if on { $0.watchers.insert(id) } else { $0.watchers.remove(id) }
        }
    }

    /// Change the wanted state and queue one rebuild (bursts fold into one).
    private func want(_ change: (AudioDevice) -> Void) -> Bool {
        let schedule = lock.withLock {
            change(self)
            defer { rebuildQueued = true }
            return !rebuildQueued
        }
        if schedule { queue.async { self.rebuild() } }
        return true
    }

    // MARK: engine (on `queue` only)

    /// The engine stopped on its own: build it again, at most 4 times in 10 s.
    private func restart() {
        let now = Date()
        restarts = restarts.filter { now.timeIntervalSince($0) < 10 } + [now]
        guard restarts.count <= 4 else {
            print("whitebox: audio engine keeps stopping; giving up until the next change")
            return
        }
        rebuild(force: true)
    }

    /// Build the engine the wanted state needs, if it isn't the one running.
    /// A fresh engine each time: one that has touched its input node keeps
    /// the microphone open.
    private func rebuild(force: Bool = false) {
        let (wantPlay, wantRecord, delegate) = lock.withLock {
            rebuildQueued = false
            return (playing && !watchers.isEmpty, recording && talk, self.delegate)
        }
        if !force, built == (wantPlay, wantRecord), engine?.isRunning ?? !(wantPlay || wantRecord) { return }

        if let e = engine {
            if recordBlock != nil { e.inputNode.removeTap(onBus: 0) }
            e.stop()
        }
        engine = nil
        playoutBlock = nil
        recordBlock = nil
        converter = nil
        loggedMicFailure = false
        built = (false, false)
        let session = AVAudioSession.sharedInstance()
        guard wantPlay || wantRecord, let delegate else {
            watchdogTimer?.cancel()
            watchdogTimer = nil
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
            return
        }
        do {
            if wantRecord {
                try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetoothHFP, .mixWithOthers])
            } else {
                try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            }
            // Small buffers: `.playback` otherwise picks up to ~100 ms.
            try? session.setPreferredSampleRate(Self.rate)
            try? session.setPreferredIOBufferDuration(Self.ioBuffer)
            try session.setActive(true)
        } catch {
            print("whitebox: audio session: \(error)")
        }

        let e = AVAudioEngine()
        if wantRecord {
            let input = e.inputNode
            // Voice processing (AEC) only applies when playout is also running;
            // enabling it without an output node on iOS can fail to start or stall.
            if wantPlay {
                do {
                    try input.setVoiceProcessingEnabled(true)
                } catch {
                    print("whitebox: voice processing: \(error)")
                }
            }
            let hw = input.outputFormat(forBus: 0)
            print("whitebox: mic format \(hw)")
            if hw.sampleRate > 0, hw.channelCount > 0, let conv = AVAudioConverter(from: hw, to: format) {
                converter = conv
                recordBlock = delegate.deliverRecordedData
                input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(hw.sampleRate * Self.ioBuffer), format: hw) { [weak self] buffer, time in
                    self?.deliver(buffer, at: time)
                }
            }
        }
        if wantPlay {
            let get = delegate.getPlayoutData
            playoutBlock = get
            // Real-time audio render callback: zero locks, zero heap allocations,
            // zero per-sample scanning overhead.
            let source = AVAudioSourceNode(format: format) { _, timestamp, frames, data in
                var flags = AudioUnitRenderActionFlags()
                return get(&flags, timestamp, 0, frames, data)
            }
            e.attach(source)
            e.connect(source, to: e.mainMixerNode, format: format)
        }
        e.prepare()
        do {
            try e.start()
            engine = e
            built = (wantPlay, wantRecord)
            builds += 1
            let (io, inLat, outLat, rate) = (session.ioBufferDuration, session.inputLatency, session.outputLatency, session.sampleRate)
            lock.withLock {
                latencyIn = inLat + io
                latencyOut = outLat + io
            }
            let mode = wantRecord ? (wantPlay ? "play+record" : "record") : "play"
            print("whitebox: audio engine #\(builds): \(mode), io \(Int(io * 1000)) ms, out latency \(Int(outLat * 1000)) ms, \(Int(rate)) Hz")
            startWatchdog()
        } catch {
            print("whitebox: audio engine: \(error)")
        }
    }

    /// Periodic check that the engine hasn't silently stopped without a notification.
    private func startWatchdog() {
        guard watchdogTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 5, repeating: 5)
        t.setEventHandler { [weak self] in
            guard let self else { return }
            guard let engine else {
                watchdogTimer?.cancel()
                watchdogTimer = nil
                return
            }
            if !engine.isRunning {
                print("whitebox: audio engine found stopped: rebuilding")
                restart()
            }
        }
        watchdogTimer = t
        t.resume()
    }

    /// A buffer from the microphone: convert to 48 kHz mono Int16 and hand it to WebRTC.
    private func deliver(_ buffer: AVAudioPCMBuffer, at time: AVAudioTime) {
        guard let converter, let block = recordBlock else { return }
        let ratio = Self.rate / buffer.format.sampleRate
        let capacity = AVAudioFrameCount(Double(buffer.frameLength) * ratio) + 32
        // Fresh buffer per tap: resetting `frameLength = 0` on a reused AVAudioPCMBuffer
        // zeroes `mDataByteSize` in its AudioBufferList, making AVAudioConverter emit 0 frames.
        guard let out = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: capacity) else { return }
        var given = false
        var error: NSError?
        converter.convert(to: out, error: &error) { _, status in
            if given {
                status.pointee = .noDataNow
                return nil
            }
            given = true
            status.pointee = .haveData
            return buffer
        }
        guard error == nil, out.frameLength > 0 else {
            if !loggedMicFailure {
                loggedMicFailure = true
                print("whitebox: mic conversion failed: \(error.map { "\($0)" } ?? "0 frames") from \(buffer.format) (\(buffer.frameLength) frames)")
            }
            return
        }
        var flags = AudioUnitRenderActionFlags()
        var ts = time.audioTimeStamp
        let status = block(&flags, &ts, 1, out.frameLength, out.audioBufferList, nil, nil)
        if status != noErr, !loggedMicFailure {
            loggedMicFailure = true
            print("whitebox: deliverRecordedData status \(status) (\(out.frameLength) frames)")
        }
    }
}
