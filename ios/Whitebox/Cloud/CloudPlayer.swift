// Native E2E-decrypted Cloudflare R2 video + audio player.
// Feeds decrypted H.264 / H.265 Annex-B frames and Opus audio packets from
// `.wbrec` segments directly into VideoToolbox (`AVSampleBufferDisplayLayer`)
// and CoreAudio (`AVSampleBufferAudioRenderer`) synchronized by an
// `AVSampleBufferRenderSynchronizer`.
import AVFoundation
import CoreMedia
import Foundation
import Observation
import SwiftUI
import UIKit
import WhiteboxKit

@MainActor
@Observable
final class CloudPlayer {
    /// True while downloading/decrypting the first segment before frames start rendering.
    private(set) var isLoading = false
    /// True while cloud playback is active (even if paused).
    private(set) var isActive = false
    /// Current playback speed.
    private(set) var speed: Double = 1.0
    /// Current pause state.
    private(set) var isPaused = false

    @ObservationIgnored let displayLayer = AVSampleBufferDisplayLayer()
    @ObservationIgnored private let audioRenderer = AVSampleBufferAudioRenderer()
    @ObservationIgnored private let synchronizer = AVSampleBufferRenderSynchronizer()

    @ObservationIgnored private var playTask: Task<Void, Never>?
    @ObservationIgnored private var clockTask: Task<Void, Never>?
    @ObservationIgnored private var playSeq = 0
    @ObservationIgnored private var originMs: UInt64 = 0
    @ObservationIgnored private var lastReportedMs: Double = 0
    @ObservationIgnored private var muted = true

    @ObservationIgnored var onPosition: ((Double, Double, Bool) -> Void)?
    @ObservationIgnored var onEnded: (() -> Void)?
    @ObservationIgnored var onError: ((String) -> Void)?

    init() {
        displayLayer.videoGravity = .resizeAspect
        displayLayer.backgroundColor = UIColor.black.cgColor
        synchronizer.addRenderer(displayLayer)
        synchronizer.addRenderer(audioRenderer)
        audioRenderer.isMuted = true
    }

    func setMuted(_ muted: Bool) {
        self.muted = muted
        audioRenderer.isMuted = muted
    }

    func start(
        client: CloudClient,
        segments: [CloudSegmentMeta],
        at startMs: UInt64,
        speed: Double,
        muted: Bool
    ) {
        stop()
        let ordered = segments.sorted { $0.startMs < $1.startMs }
        // Find the segment containing `startMs`, or the first segment starting within 10 s after it.
        guard let firstIdx = ordered.firstIndex(where: { $0.endMs >= startMs }) else {
            onError?("No cloud recording at that time.")
            return
        }
        if ordered[firstIdx].startMs > startMs + 10_000 {
            onError?("No cloud recording at that time.")
            return
        }

        playSeq &+= 1
        let seq = playSeq
        self.speed = speed
        self.isPaused = false
        self.isActive = true
        self.isLoading = true
        self.muted = muted
        self.audioRenderer.isMuted = muted
        let clampedStart = max(startMs, ordered[firstIdx].startMs)
        self.originMs = clampedStart
        self.lastReportedMs = Double(clampedStart)

        displayLayer.flushAndRemoveImage()
        audioRenderer.flush()
        synchronizer.setRate(0, time: .zero)

        playTask = Task { [weak self] in
            guard let self else { return }
            await self.runLoop(client: client, segments: ordered, startIdx: firstIdx, startMs: clampedStart, seq: seq)
        }
        clockTask = Task { [weak self] in
            while let self, !Task.isCancelled, self.playSeq == seq {
                try? await Task.sleep(for: .milliseconds(500))
                guard !Task.isCancelled, self.playSeq == seq, self.isActive else { break }
                if !self.isLoading {
                    let pos = self.currentPositionMs()
                    self.lastReportedMs = pos
                    self.onPosition?(pos, self.speed, self.isPaused)
                }
            }
        }
    }

    func setPaused(_ paused: Bool) {
        guard isActive else { return }
        isPaused = paused
        synchronizer.rate = paused ? 0 : Float(speed)
        onPosition?(currentPositionMs(), speed, paused)
    }

    func setSpeed(_ newSpeed: Double) {
        guard isActive else { return }
        speed = newSpeed
        if !isPaused {
            synchronizer.rate = Float(newSpeed)
        }
        onPosition?(currentPositionMs(), newSpeed, isPaused)
    }

    func stop() {
        playSeq &+= 1
        playTask?.cancel()
        playTask = nil
        clockTask?.cancel()
        clockTask = nil
        synchronizer.rate = 0
        displayLayer.flushAndRemoveImage()
        audioRenderer.flush()
        isLoading = false
        isActive = false
        isPaused = false
    }

    func currentPositionMs() -> Double {
        let t = synchronizer.currentTime()
        guard t.isValid, t.isNumeric else { return lastReportedMs }
        let sec = CMTimeGetSeconds(t)
        if !sec.isFinite || sec < 0 { return Double(originMs) }
        return Double(originMs) + sec * 1000.0
    }

    // MARK: - Streaming & Decode Pump

    private func runLoop(
        client: CloudClient,
        segments: [CloudSegmentMeta],
        startIdx: Int,
        startMs: UInt64,
        seq: Int
    ) async {
        var videoFormat: CMVideoFormatDescription?
        let audioFormat = Self.makeOpusFormatDescription()
        var spsData: Data?
        var ppsData: Data?
        var vpsData: Data?
        var startedClock = false
        var prefetchTask: Task<(WbrecHeader, [DecryptedFrame]), Error>?

        var idx = startIdx
        var seekMs = startMs
        var endTimelineSec: Double = 0

        while idx < segments.count, !Task.isCancelled, playSeq == seq {
            let seg = segments[idx]
            let fetched: (WbrecHeader, [DecryptedFrame])
            do {
                if let pre = prefetchTask {
                    prefetchTask = nil
                    fetched = try await pre.value
                } else {
                    fetched = try await client.fetchSegmentFrames(seg: seg, fromMs: seekMs)
                }
            } catch {
                guard !Task.isCancelled, playSeq == seq else { return }
                DebugLog.error("cloud", "Fetch segment \(seg.segKey) failed: \(error.localizedDescription)")
                if !startedClock {
                    isLoading = false
                    isActive = false
                    onError?("Could not load cloud recording: \(error.localizedDescription)")
                } else {
                    onEnded?()
                }
                return
            }

            guard !Task.isCancelled, playSeq == seq else { return }
            let (hdr, frames) = fetched
            guard let firstPtsUs = frames.first?.ptsUs else {
                idx += 1
                seekMs = idx < segments.count ? segments[idx].startMs : 0
                continue
            }

            // Start prefetching the next contiguous segment in the background.
            let nextIdx = idx + 1
            let hasContiguousNext = nextIdx < segments.count && segments[nextIdx].startMs <= seg.endMs + 5_000
            if hasContiguousNext {
                let nextSeg = segments[nextIdx]
                prefetchTask = Task {
                    try await client.fetchSegmentFrames(seg: nextSeg, fromMs: nextSeg.startMs)
                }
            }

            // Compute wall-clock timestamp of the first frame in `frames`.
            let segStartWallUs: UInt64
            if let lastPts = frames.last?.ptsUs, lastPts >= firstPtsUs, seekMs > seg.startMs + 2_000 {
                // If we Range-seeked mid-segment, frames[0] is near the seek target, not seg.startMs.
                let tailDurUs = lastPts - firstPtsUs
                let segDurUs = seg.endMs > seg.startMs ? (seg.endMs - seg.startMs) * 1000 : tailDurUs
                if tailDurUs + 1_500_000 < segDurUs {
                    let segEndUs = seg.endMs * 1000
                    segStartWallUs = segEndUs > tailDurUs ? (segEndUs - tailDurUs) : (seg.startMs * 1000)
                } else {
                    segStartWallUs = hdr.startWallMs * 1000
                }
            } else {
                segStartWallUs = hdr.startWallMs * 1000
            }

            // If we downloaded from the start of the segment but the user tapped mid-segment,
            // fast-skip to the last video keyframe at or before `seekMs` so we never enqueue
            // earlier frames clamped to pts=0.
            var startFrameIdx = 0
            if !startedClock && seekMs > seg.startMs {
                let targetWallUs = seekMs * 1000
                var bestKfIdx: Int?
                for (i, f) in frames.enumerated() where !f.isAudio && f.keyframe {
                    let rel = f.ptsUs >= firstPtsUs ? (f.ptsUs - firstPtsUs) : 0
                    if segStartWallUs + rel <= targetWallUs + 500_000 {
                        bestKfIdx = i
                    } else {
                        break
                    }
                }
                if let kfIdx = bestKfIdx {
                    startFrameIdx = kfIdx
                    let kfRel = frames[kfIdx].ptsUs >= firstPtsUs ? (frames[kfIdx].ptsUs - firstPtsUs) : 0
                    self.originMs = (segStartWallUs + kfRel) / 1000
                }
            }

            // If we were waiting for the next segment to finish downloading, resume playback rate once ready.
            if startedClock && isLoading {
                isLoading = false
                if !isPaused {
                    synchronizer.rate = Float(speed)
                }
            }

            var sawKeyframeInSeg = false
            for frame in frames[startFrameIdx...] {
                guard !Task.isCancelled, playSeq == seq else {
                    prefetchTask?.cancel()
                    return
                }

                let relPtsUs = frame.ptsUs >= firstPtsUs ? (frame.ptsUs - firstPtsUs) : 0
                let wallUs = segStartWallUs + relPtsUs
                let timelineUs = Int64(wallUs) - Int64(originMs) * 1000
                let cmTime = CMTime(value: max(0, timelineUs), timescale: 1_000_000)
                let frameSec = CMTimeGetSeconds(cmTime)

                if frame.isAudio {
                    guard startedClock, speed <= 2.0, let audioFormat else { continue }
                    // Wait while paused or too far ahead of playback head.
                    await waitForWindow(targetSec: frameSec, seq: seq)
                    guard !Task.isCancelled, playSeq == seq else {
                        prefetchTask?.cancel()
                        return
                    }
                    if audioRenderer.status == .failed {
                        audioRenderer.flush()
                    }
                    if audioRenderer.isReadyForMoreMediaData,
                       let sample = Self.makeOpusSampleBuffer(frame.data, pts: cmTime, format: audioFormat) {
                        audioRenderer.enqueue(sample)
                    }
                    continue
                }

                // Video frame: skip non-keyframes when fast-forwarding > 2x or before first keyframe.
                if !sawKeyframeInSeg {
                    if !frame.keyframe { continue }
                    sawKeyframeInSeg = true
                } else if speed > 2.0, !frame.keyframe {
                    continue
                }

                let nals = Self.splitAnnexBNALs(frame.data)
                if nals.isEmpty { continue }

                var vclNals: [Data] = []
                if hdr.h265 {
                    var paramsChanged = false
                    for nal in nals {
                        guard nal.count >= 2 else { continue }
                        let naluType = (nal[0] >> 1) & 0x3F
                        switch naluType {
                        case 32: if vpsData != nal { vpsData = nal; paramsChanged = true }
                        case 33: if spsData != nal { spsData = nal; paramsChanged = true }
                        case 34: if ppsData != nal { ppsData = nal; paramsChanged = true }
                        case 35: break // AUD
                        default: vclNals.append(nal)
                        }
                    }
                    if (paramsChanged || videoFormat == nil), let vps = vpsData, let sps = spsData, let pps = ppsData {
                        videoFormat = Self.makeHEVCFormatDescription(vps: vps, sps: sps, pps: pps)
                    }
                } else {
                    var paramsChanged = false
                    for nal in nals {
                        guard !nal.isEmpty else { continue }
                        let naluType = nal[0] & 0x1F
                        switch naluType {
                        case 7: if spsData != nal { spsData = nal; paramsChanged = true }
                        case 8: if ppsData != nal { ppsData = nal; paramsChanged = true }
                        case 9: break // AUD
                        default: vclNals.append(nal)
                        }
                    }
                    if (paramsChanged || videoFormat == nil), let sps = spsData, let pps = ppsData {
                        videoFormat = Self.makeH264FormatDescription(sps: sps, pps: pps)
                    }
                }

                guard let fmt = videoFormat, !vclNals.isEmpty else { continue }

                // Wait until within our 3-second decode buffer window.
                if startedClock {
                    await waitForWindow(targetSec: frameSec, seq: seq)
                    guard !Task.isCancelled, playSeq == seq else {
                        prefetchTask?.cancel()
                        return
                    }
                }

                if displayLayer.status == .failed {
                    displayLayer.flush()
                }
                if let sample = Self.makeVideoSampleBuffer(nals: vclNals, pts: cmTime, keyframe: frame.keyframe, format: fmt) {
                    displayLayer.enqueue(sample)
                    endTimelineSec = max(endTimelineSec, frameSec)
                    if !startedClock {
                        startedClock = true
                        isLoading = false
                        DebugLog.info("cloud", "Started cloud playback seg=\(seg.segKey) frames=\(frames.count) h265=\(hdr.h265)")
                        synchronizer.setRate(isPaused ? 0 : Float(speed), time: cmTime)
                        onPosition?(Double(originMs) + frameSec * 1000.0, speed, isPaused)
                    }
                }
            }

            if !hasContiguousNext { break }
            idx = nextIdx
            seekMs = segments[nextIdx].startMs
            // If the prefetched segment isn't done yet, pause the clock so the playhead
            // doesn't run ahead while waiting on the network.
            if startedClock, prefetchTask != nil {
                let cur = CMTimeGetSeconds(synchronizer.currentTime())
                if cur.isFinite && cur >= endTimelineSec - 0.25 {
                    synchronizer.rate = 0
                    isLoading = true
                }
            }
        }

        prefetchTask?.cancel()

        // Let the already-buffered tail finish playing before reporting playback ended.
        while !Task.isCancelled, playSeq == seq, startedClock {
            let cur = CMTimeGetSeconds(synchronizer.currentTime())
            if cur.isFinite, cur >= endTimelineSec + 0.15 { break }
            try? await Task.sleep(for: .milliseconds(100))
        }

        guard !Task.isCancelled, playSeq == seq else { return }
        if !startedClock {
            isLoading = false
            isActive = false
            onError?("Could not decode cloud recording.")
        } else {
            onEnded?()
        }
    }

    private func waitForWindow(targetSec: Double, seq: Int) async {
        while !Task.isCancelled, playSeq == seq {
            if isPaused {
                try? await Task.sleep(for: .milliseconds(50))
                continue
            }
            let cur = CMTimeGetSeconds(synchronizer.currentTime())
            let ahead = cur.isFinite ? (targetSec - cur) : 0
            let maxAhead = max(2.5, 1.5 * speed)
            if ahead <= maxAhead && displayLayer.isReadyForMoreMediaData {
                return
            }
            try? await Task.sleep(for: .milliseconds(30))
        }
    }

    // MARK: - Annex-B & CoreMedia Helpers

    private static func splitAnnexBNALs(_ data: Data) -> [Data] {
        let bytes = [UInt8](data)
        let n = bytes.count
        var nals: [Data] = []
        var i = 0
        var nalStart: Int?

        while i < n {
            let startCodeLen: Int
            if i + 3 < n && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                startCodeLen = 4
            } else if i + 2 < n && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1 {
                startCodeLen = 3
            } else {
                i += 1
                continue
            }
            if let s = nalStart, i > s {
                nals.append(Data(bytes[s..<i]))
            }
            i += startCodeLen
            nalStart = i
        }
        if let s = nalStart, n > s {
            nals.append(Data(bytes[s..<n]))
        }
        return nals
    }

    private static func makeH264FormatDescription(sps: Data, pps: Data) -> CMVideoFormatDescription? {
        sps.withUnsafeBytes { spsRaw in
            pps.withUnsafeBytes { ppsRaw in
                guard let spsPtr = spsRaw.baseAddress?.assumingMemoryBound(to: UInt8.self),
                      let ppsPtr = ppsRaw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
                var ptrs: [UnsafePointer<UInt8>] = [spsPtr, ppsPtr]
                var sizes: [Int] = [sps.count, pps.count]
                var desc: CMVideoFormatDescription?
                let status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: &ptrs,
                    parameterSetSizes: &sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &desc
                )
                return status == noErr ? desc : nil
            }
        }
    }

    private static func makeHEVCFormatDescription(vps: Data, sps: Data, pps: Data) -> CMVideoFormatDescription? {
        vps.withUnsafeBytes { vpsRaw in
            sps.withUnsafeBytes { spsRaw in
                pps.withUnsafeBytes { ppsRaw in
                    guard let vpsPtr = vpsRaw.baseAddress?.assumingMemoryBound(to: UInt8.self),
                          let spsPtr = spsRaw.baseAddress?.assumingMemoryBound(to: UInt8.self),
                          let ppsPtr = ppsRaw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
                    var ptrs: [UnsafePointer<UInt8>] = [vpsPtr, spsPtr, ppsPtr]
                    var sizes: [Int] = [vps.count, sps.count, pps.count]
                    var desc: CMVideoFormatDescription?
                    let status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 3,
                        parameterSetPointers: &ptrs,
                        parameterSetSizes: &sizes,
                        nalUnitHeaderLength: 4,
                        extensions: nil,
                        formatDescriptionOut: &desc
                    )
                    return status == noErr ? desc : nil
                }
            }
        }
    }

    private static func makeVideoSampleBuffer(
        nals: [Data],
        pts: CMTime,
        keyframe: Bool,
        format: CMVideoFormatDescription
    ) -> CMSampleBuffer? {
        var totalLen = 0
        for nal in nals { totalLen += 4 + nal.count }
        var avcc = Data(capacity: totalLen)
        for nal in nals {
            var beLen = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &beLen) { avcc.append(contentsOf: $0) }
            avcc.append(nal)
        }

        var blockBuffer: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalLen,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalLen,
            flags: 0,
            blockBufferOut: &blockBuffer
        ) == kCMBlockBufferNoErr, let block = blockBuffer else { return nil }

        let copyStatus = avcc.withUnsafeBytes { raw -> OSStatus in
            guard let base = raw.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: block,
                offsetIntoDestination: 0,
                dataLength: totalLen
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return nil }

        var timing = CMSampleTimingInfo(
            duration: CMTime(value: 1, timescale: 30),
            presentationTimeStamp: pts,
            decodeTimeStamp: .invalid
        )
        var sampleSize = totalLen
        var sampleBuffer: CMSampleBuffer?
        let status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: block,
            formatDescription: format,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard status == noErr, let sb = sampleBuffer else { return nil }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                Unmanaged.passUnretained(keyframe ? kCFBooleanFalse : kCFBooleanTrue).toOpaque()
            )
        }
        return sb
    }

    private static func makeOpusFormatDescription() -> CMAudioFormatDescription? {
        var asbd = AudioStreamBasicDescription(
            mSampleRate: 48_000,
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 960,
            mBytesPerFrame: 0,
            mChannelsPerFrame: 1,
            mBitsPerChannel: 0,
            mReserved: 0
        )
        var desc: CMAudioFormatDescription?
        let status = CMAudioFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            asbd: &asbd,
            layoutSize: 0,
            layout: nil,
            magicCookieSize: 0,
            magicCookie: nil,
            extensions: nil,
            formatDescriptionOut: &desc
        )
        return status == noErr ? desc : nil
    }

    private static func makeOpusSampleBuffer(
        _ data: Data,
        pts: CMTime,
        format: CMAudioFormatDescription
    ) -> CMSampleBuffer? {
        guard !data.isEmpty else { return nil }
        var blockBuffer: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: data.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: data.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        ) == kCMBlockBufferNoErr, let block = blockBuffer else { return nil }

        let copyStatus = data.withUnsafeBytes { raw -> OSStatus in
            guard let base = raw.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: block,
                offsetIntoDestination: 0,
                dataLength: data.count
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return nil }

        var packetDesc = AudioStreamPacketDescription(
            mStartOffset: 0,
            mVariableFramesInPacket: 0,
            mDataByteSize: UInt32(data.count)
        )
        var sampleBuffer: CMSampleBuffer?
        let status = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            allocator: kCFAllocatorDefault,
            dataBuffer: block,
            formatDescription: format,
            sampleCount: 1,
            presentationTimeStamp: pts,
            packetDescriptions: &packetDesc,
            sampleBufferOut: &sampleBuffer
        )
        return status == noErr ? sampleBuffer : nil
    }
}

/// Hosts `CloudPlayer.displayLayer` inside SwiftUI with aspect fit/fill support.
struct CloudVideoView: UIViewRepresentable {
    let player: CloudPlayer
    var fill: Bool = false

    final class HostView: UIView {
        var displayLayer: AVSampleBufferDisplayLayer? {
            didSet {
                if oldValue !== displayLayer {
                    oldValue?.removeFromSuperlayer()
                    if let l = displayLayer {
                        l.frame = bounds
                        layer.addSublayer(l)
                    }
                }
            }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            displayLayer?.frame = bounds
            CATransaction.commit()
        }
    }

    func makeUIView(context: Context) -> HostView {
        let v = HostView()
        v.backgroundColor = .black
        v.clipsToBounds = true
        v.displayLayer = player.displayLayer
        player.displayLayer.videoGravity = fill ? .resizeAspectFill : .resizeAspect
        return v
    }

    func updateUIView(_ view: HostView, context: Context) {
        view.displayLayer = player.displayLayer
        player.displayLayer.videoGravity = fill ? .resizeAspectFill : .resizeAspect
    }
}
