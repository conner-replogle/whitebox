// Recording thumbnails from one camera, kept in memory only while its
// session lives (never written to disk). The camera sends them over the
// DTLS "thumbs" channel; they are decoded here, off the main thread.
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
    /// Tile size in pixels.
    nonisolated static let tile = CGSize(width: 240, height: 135)

    /// By time.
    private(set) var sorted: [Thumb] = []
    /// Times the camera has answered (with a picture or none).
    private var answered: Set<UInt64> = []
    private var large: [(UInt64, UIImage)] = []

    func isAnswered(_ t: UInt64) -> Bool { answered.contains(t) }

    /// A reply arrived (its picture, if any, decoded already). A "none" for a
    /// time in the last two minutes isn't remembered: a picture may still come.
    func add(_ reply: ThumbReply, small: UIImage?, nowMs: UInt64) {
        if reply.jpeg != nil || reply.askedMs + 120_000 < nowMs {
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

    /// The full picture (640x360), decoded on demand; a few are kept.
    func full(_ th: Thumb) -> UIImage? {
        if let hit = large.first(where: { $0.0 == th.wallMs }) { return hit.1 }
        guard let img = UIImage(data: th.jpeg) else { return nil }
        large.append((th.wallMs, img))
        if large.count > 4 { large.removeFirst() }
        return img
    }

    /// Decode a picture into a tile (off the main thread).
    nonisolated static func decode(_ jpeg: Data) async -> UIImage? {
        await Task.detached(priority: .userInitiated) {
            UIImage(data: jpeg)?.preparingThumbnail(of: tile)
        }.value
    }
}
