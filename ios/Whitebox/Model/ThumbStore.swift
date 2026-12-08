// Recording thumbnails from one camera, kept in memory only while its
// session lives (never written to disk). The camera sends them over the
// DTLS "thumbs" channel; they are decoded here, off the main thread.
import ImageIO
import UIKit
import WhiteboxKit

final class ThumbStore {
    struct Thumb: Identifiable {
        let wallMs: UInt64
        let motion: Bool
        let jpeg: Data
        /// Small enough for a filmstrip tile.
        let small: UIImage
        var id: UInt64 { wallMs }
    }

    /// At most this many (~25 KB of JPEG plus a ~130 KB tile each).
    static let capacity = 300
    /// Bound the negative/answered lookup set so long sessions never leak memory.
    private static let maxAnswered = 2000
    /// Tile max pixel dimension (240x135 for 16:9).
    nonisolated static let tileMaxPx: CGFloat = 240

    /// By time.
    private(set) var sorted: [Thumb] = []
    /// Times the camera has answered (with a picture or none).
    private var answered: Set<UInt64> = []
    private var large: [(UInt64, UIImage)] = []

    func isAnswered(_ t: UInt64) -> Bool { answered.contains(t) }

    var newest: Thumb? { sorted.last }

    /// A reply arrived (its picture, if any, decoded already). A "none" for a
    /// time in the last two minutes isn't remembered: a picture may still come.
    func add(_ reply: ThumbReply, small: UIImage?, nowMs: UInt64) {
        if reply.jpeg != nil || reply.askedMs + 120_000 < nowMs {
            if answered.count >= Self.maxAnswered { answered.removeAll(keepingCapacity: true) }
            answered.insert(reply.askedMs)
        }
        guard let jpeg = reply.jpeg, let small else { return }
        let i = index(reply.wallMs)
        if i < sorted.count, sorted[i].wallMs == reply.wallMs { return }
        sorted.insert(Thumb(wallMs: reply.wallMs, motion: reply.motion, jpeg: jpeg, small: small), at: i)
        // Over capacity: drop what is farthest in time from what just came.
        while sorted.count > Self.capacity {
            let far = abs(Int64(sorted[0].wallMs) - Int64(reply.wallMs)) > abs(Int64(sorted[sorted.count - 1].wallMs) - Int64(reply.wallMs))
            sorted.remove(at: far ? 0 : sorted.count - 1)
        }
    }

    /// Insert a cloud-decrypted thumbnail directly into the in-memory filmstrip cache.
    func addCloud(wallMs: UInt64, motion: Bool, jpeg: Data, small: UIImage) {
        let i = index(wallMs)
        if i < sorted.count, sorted[i].wallMs == wallMs { return }
        sorted.insert(Thumb(wallMs: wallMs, motion: motion, jpeg: jpeg, small: small), at: i)
        while sorted.count > Self.capacity {
            let far = abs(Int64(sorted[0].wallMs) - Int64(wallMs)) > abs(Int64(sorted[sorted.count - 1].wallMs) - Int64(wallMs))
            sorted.remove(at: far ? 0 : sorted.count - 1)
        }
    }

    /// First index whose time is ≥ `t`.
    private func index(_ t: UInt64) -> Int {
        var lo = 0, hi = sorted.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if sorted[mid].wallMs < t { lo = mid + 1 } else { hi = mid }
        }
        return lo
    }

    func nearest(_ t: UInt64, within: UInt64) -> Thumb? {
        let i = index(t)
        let candidates = [i - 1, i].filter { $0 >= 0 && $0 < sorted.count }.map { sorted[$0] }
        guard let best = candidates.min(by: { $0.wallMs.distance(to: t).magnitude < $1.wallMs.distance(to: t).magnitude }) else { return nil }
        return best.wallMs.distance(to: t).magnitude <= within ? best : nil
    }

    /// The picture for a motion event: the one the camera took as motion
    /// started (flagged `motion`) if it is near `t`, else the nearest.
    func eventShot(_ t: UInt64, within: UInt64) -> Thumb? {
        let lo = index(t > within ? t - within : 0)
        var best: Thumb?
        var i = lo
        while i < sorted.count, sorted[i].wallMs <= t + within {
            let th = sorted[i]
            if th.motion, best.map({ th.wallMs.distance(to: t).magnitude < $0.wallMs.distance(to: t).magnitude }) ?? true { best = th }
            i += 1
        }
        return best ?? nearest(t, within: within)
    }

    /// Cached full picture (640x360) if already decoded, never blocking the main thread.
    func cachedFull(_ wallMs: UInt64) -> UIImage? {
        large.first(where: { $0.0 == wallMs })?.1
    }

    /// Store a full picture decoded off the main thread.
    func cacheFull(_ wallMs: UInt64, image: UIImage) {
        if let idx = large.firstIndex(where: { $0.0 == wallMs }) {
            large.remove(at: idx)
        }
        large.append((wallMs, image))
        if large.count > 6 { large.removeFirst() }
    }

    /// Decode a picture directly to a filmstrip tile using ImageIO DCT
    /// subsampling (avoids allocating a full 640x360 RGBA bitmap first).
    nonisolated static func decode(_ jpeg: Data) async -> UIImage? {
        await Task.detached(priority: .userInitiated) {
            let opts: [CFString: Any] = [kCGImageSourceShouldCache: false]
            guard let src = CGImageSourceCreateWithData(jpeg as CFData, opts as CFDictionary) else { return nil }
            let thumbOpts: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceShouldCacheImmediately: true,
                kCGImageSourceThumbnailMaxPixelSize: tileMaxPx,
            ]
            guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, thumbOpts as CFDictionary) else { return nil }
            return UIImage(cgImage: cg)
        }.value
    }

    /// Decode a full 640x360 scrubbing preview off the main thread.
    nonisolated static func decodeFull(_ jpeg: Data) async -> UIImage? {
        await Task.detached(priority: .userInitiated) {
            let opts: [CFString: Any] = [kCGImageSourceShouldCache: false]
            guard let src = CGImageSourceCreateWithData(jpeg as CFData, opts as CFDictionary) else { return nil }
            let imgOpts: [CFString: Any] = [kCGImageSourceShouldCacheImmediately: true]
            guard let cg = CGImageSourceCreateImageAtIndex(src, 0, imgOpts as CFDictionary) else { return nil }
            return UIImage(cgImage: cg)
        }.value
    }
}
