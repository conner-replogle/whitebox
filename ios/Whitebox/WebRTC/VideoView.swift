// SwiftUI host for a WebRTC video track (Metal renderer), and a renderer that
// keeps the latest decoded frame so a photo can be taken from the stream.
@preconcurrency import WebRTC
import Accelerate
import CoreImage
import SwiftUI
import UIKit

struct VideoView: UIViewRepresentable {
    let track: RTCVideoTrack?
    var fill: Bool = false
    var grabber: FrameGrabber? = nil

    final class Coordinator {
        var track: RTCVideoTrack?
        var grabber: FrameGrabber?
        var fill: Bool?
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> RTCMTLVideoView {
        let v = RTCMTLVideoView(frame: .zero)
        v.backgroundColor = .black
        v.isUserInteractionEnabled = false
        return v
    }

    func updateUIView(_ v: RTCMTLVideoView, context: Context) {
        let c = context.coordinator
        if c.fill != fill {
            v.videoContentMode = fill ? .scaleAspectFill : .scaleAspectFit
            c.fill = fill
        }
        if c.track !== track {
            c.track?.remove(v)
            if let g = c.grabber { c.track?.remove(g) }
            track?.add(v)
            c.track = track
            c.grabber = nil
        }
        if c.grabber !== grabber {
            if let g = c.grabber { c.track?.remove(g) }
            if let g = grabber { track?.add(g) }
            c.grabber = grabber
        }
    }

    static func dismantleUIView(_ v: RTCMTLVideoView, coordinator c: Coordinator) {
        c.track?.remove(v)
        if let g = c.grabber {
            c.track?.remove(g)
            g.clear()
        }
    }
}

/// Keeps the most recent frame of a track (decoded, on the phone).
nonisolated final class FrameGrabber: NSObject, RTCVideoRenderer, @unchecked Sendable {
    /// Reused GPU/CoreImage context (constructing one per photo stalls ~100 ms).
    private static let ciContext = CIContext(options: [.cacheIntermediates: false])
    private let lock = NSLock()
    private var frame: RTCVideoFrame?

    nonisolated func setSize(_ size: CGSize) {}

    nonisolated func renderFrame(_ frame: RTCVideoFrame?) {
        lock.withLock { self.frame = frame }
    }

    /// Release the retained CVPixelBuffer back to VideoToolbox's hardware pool.
    nonisolated func clear() {
        lock.withLock { self.frame = nil }
    }

    /// The latest frame as an image, upright. Safe to call off the main thread.
    nonisolated func snapshot() -> UIImage? {
        guard let frame = lock.withLock({ self.frame }) else { return nil }
        let ci: CIImage
        if let pb = frame.buffer as? RTCCVPixelBuffer {
            ci = CIImage(cvPixelBuffer: pb.pixelBuffer)
        } else if let rgb = Self.rgb(frame.buffer.toI420()) {
            ci = CIImage(cgImage: rgb)
        } else {
            return nil
        }
        let oriented: CIImage = switch frame.rotation {
        case ._90: ci.oriented(.right)
        case ._180: ci.oriented(.down)
        case ._270: ci.oriented(.left)
        default: ci
        }
        guard let cg = Self.ciContext.createCGImage(oriented, from: oriented.extent) else { return nil }
        return UIImage(cgImage: cg)
    }

    /// I420 → RGB with Accelerate (when the decoder hands us planar buffers).
    nonisolated private static func rgb(_ b: RTCI420BufferProtocol) -> CGImage? {
        let (w, h) = (Int(b.width), Int(b.height))
        var info = vImage_YpCbCrToARGB()
        var range = vImage_YpCbCrPixelRange(Yp_bias: 16, CbCr_bias: 128, YpRangeMax: 235, CbCrRangeMax: 240, YpMax: 255, YpMin: 0, CbCrMax: 255, CbCrMin: 1)
        var bt709 = vImage_YpCbCrToARGBMatrix(Yp: 1, Cr_R: 1.5748, Cr_G: -0.468124, Cb_G: -0.187324, Cb_B: 1.8556)
        guard vImageConvert_YpCbCrToARGB_GenerateConversion(&bt709, &range, &info, kvImage420Yp8_Cb8_Cr8, kvImageARGB8888, vImage_Flags(kvImageNoFlags)) == kvImageNoError else { return nil }
        var y = vImage_Buffer(data: UnsafeMutableRawPointer(mutating: b.dataY), height: vImagePixelCount(h), width: vImagePixelCount(w), rowBytes: Int(b.strideY))
        var u = vImage_Buffer(data: UnsafeMutableRawPointer(mutating: b.dataU), height: vImagePixelCount(h / 2), width: vImagePixelCount(w / 2), rowBytes: Int(b.strideU))
        var v = vImage_Buffer(data: UnsafeMutableRawPointer(mutating: b.dataV), height: vImagePixelCount(h / 2), width: vImagePixelCount(w / 2), rowBytes: Int(b.strideV))
        guard var out = try? vImage_Buffer(width: w, height: h, bitsPerPixel: 32) else { return nil }
        defer { out.free() }
        guard vImageConvert_420Yp8_Cb8_Cr8ToARGB8888(&y, &u, &v, &out, &info, nil, 255, vImage_Flags(kvImageNoFlags)) == kvImageNoError else { return nil }
        let format = vImage_CGImageFormat(bitsPerComponent: 8, bitsPerPixel: 32, colorSpace: CGColorSpace(name: CGColorSpace.sRGB)!,
                                          bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue))!
        return try? out.createCGImage(format: format)
    }
}
