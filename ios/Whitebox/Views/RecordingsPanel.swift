import SwiftUI
import WhiteboxKit

/// The last 24 hours: a timeline of pictures under a playhead, playback
/// controls, and the motion events.
struct RecordingsPanel: View {
    let session: CameraSession

    var body: some View {
        VStack(spacing: 14) {
            if let rec = session.recordings {
                TimelineBar(session: session, recordings: rec)
                    .padding(.top, 10)
                PlaybackControls(session: session)
                MotionList(session: session, motion: rec.motion)
            } else if session.status == .live {
                ProgressView().padding(.top, 40)
            } else {
                ContentUnavailableView("Recordings", systemImage: "film.stack", description: Text("Available once the camera is connected."))
            }
        }
    }
}

/// The recordings timeline: pictures side by side along time, and a
/// playhead at what the video shows. The range stays where it is while the
/// playhead moves: drag the playhead to look through the recordings (the
/// video shows the picture under it) and lift to play from there; tap a
/// moment to play it; swipe anywhere else to move the range; pinch to zoom.
/// Until it is swiped, the range ends at now and moves with it. Motion shows
/// as thin marks, or as shading where there is a lot of it.
///
/// Pictures come from a grid per zoom level (10 s × 2ⁿ per tile), so panning
/// reuses them and zooming in asks only for the times between: until those
/// arrive, a tile shows the nearest coarser picture.
struct TimelineBar: View {
    let session: CameraSession
    let recordings: CameraSession.Recordings

    static let presets: [(String, Double)] = [("24h", 86_400_000), ("6h", 21_600_000), ("1h", 3_600_000), ("10m", 600_000)]
    static let day: Double = 86_400_000
    static let minSpan: Double = 60_000
    /// Narrowest tile, in points (a tile is between this and twice it).
    static let tileWidth: CGFloat = 52
    static let stripHeight: CGFloat = 54
    static let laneHeight: CGFloat = 5
    /// Room above the strip for the playhead's handle.
    static let top: CGFloat = 8
    /// A drag starting this close to the playhead moves it; elsewhere it moves the range.
    static let grab: CGFloat = 26
    /// While the range follows now, this much of it lies ahead of now.
    static let lead: Double = 0.04
    /// The camera takes a picture every 10 s: no grid finer than that.
    static let finestSlot: Double = 10_000

    typealias Window = (from: Double, to: Double)

    @State private var span: Double = 3_600_000
    /// Where the range ends once swiped; nil: it ends just after now.
    @State private var end: Double?
    /// The playhead while a finger holds it.
    @State private var scrubbing: Double?
    /// The playhead after lifting, until playback starts there.
    @State private var held: Double?
    @State private var dragging: DragKind?
    @State private var pinchStart: (span: Double, end: Double?)?
    @State private var tick = 0
    @State private var fetched = Date()

    enum DragKind {
        case scrub
        case pan(startEnd: Double)
    }

    private struct FetchKey: Equatable {
        let slot: Int
        let bucket: Int
        let ready: Bool
    }

    private func nowMs(_ date: Date) -> Double { Double(recordings.nowMs) + date.timeIntervalSince(fetched) * 1000 }

    var body: some View {
        VStack(spacing: 8) {
            let playing = session.mode == .playback && session.playback?.paused != true && scrubbing == nil && held == nil
            TimelineView(.animation(minimumInterval: playing ? 1 / 30 : 1)) { ctx in
                GeometryReader { geo in
                    let w = geo.size.width
                    let now = nowMs(ctx.date)
                    let win = window(now: now)
                    let head = playhead(at: ctx.date, now: now)
                    let slot = Self.slot(span: span, width: w)
                    let _ = session.thumbsVersion
                    VStack(spacing: 4) {
                        Text(Fmt.clock(head))
                            .font(.caption.weight(.semibold).monospacedDigit())
                            .foregroundStyle(scrubbing == nil && session.mode == .live ? .red : .primary)
                            .frame(maxWidth: .infinity)
                        Canvas { g, size in
                            draw(&g, size: size, window: win, now: now, head: head, slot: slot)
                        }
                        .frame(height: Self.top + Self.stripHeight + 3 + Self.laneHeight)
                        .contentShape(.rect)
                        .gesture(drag(width: w, window: win, head: head, slot: slot))
                        .simultaneousGesture(pinch(width: w, window: win, head: head))
                        .onTapGesture { p in tap(x: p.x, width: w, window: win, now: now) }
                        .task(id: FetchKey(slot: Int(slot), bucket: Int((win.from / slot).rounded(.down)), ready: session.thumbnailsReady)) {
                            try? await Task.sleep(for: .milliseconds(150))
                            guard !Task.isCancelled else { return }
                            fetch(window: win, head: head, slot: slot, now: now)
                        }
                        ticks(window: win)
                    }
                }
            }
            .frame(height: 16 + 4 + Self.top + Self.stripHeight + 3 + Self.laneHeight + 4 + 14)
            .padding(.horizontal, 16)
            .accessibilityElement()
            .accessibilityLabel("Recordings timeline")
            .accessibilityValue(Fmt.clock(playhead(at: Date(), now: nowMs(Date()))))
            .accessibilityHint("Drag the playhead to look through the recordings and lift to play. Swipe elsewhere to move the range. Pinch to zoom. Swipe up or down to step.")
            .accessibilityAdjustableAction { dir in
                let now = nowMs(Date())
                let t = playhead(at: Date(), now: now) + (dir == .increment ? span / 10 : -span / 10)
                play(t, now: now)
            }

            HStack(spacing: 6) {
                ForEach(Self.presets, id: \.0) { p in
                    Button(p.0) { zoom(to: p.1) }
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(span == p.1 ? AnyShapeStyle(.tint.opacity(0.3)) : AnyShapeStyle(.white.opacity(0.07)), in: .capsule)
                        .foregroundStyle(span == p.1 ? .primary : .secondary)
                }
                Spacer()
                // Swiped away: back to a range ending now (playback carries on).
                if end != nil {
                    Button("Now") { withAnimation(.snappy) { end = nil } }
                        .font(.caption.weight(.semibold))
                }
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 16)
        }
        .onChange(of: recordings) { fetched = Date() }
        .onChange(of: session.mode) { held = nil }
        .onDisappear { session.scrub = nil }
        .sensoryFeedback(.selection, trigger: tick)
    }

    // MARK: time

    /// The range shown: where it was swiped to, else ending just after now.
    private func window(now: Double) -> Window {
        let latest = now + span * Self.lead
        let to = min(max(end ?? latest, now - Self.day + span), latest)
        return (to - span, to)
    }

    /// What the video shows (or will): the held playhead, else the playback
    /// position, else now.
    private func playhead(at date: Date, now: Double) -> Double {
        let t = scrubbing ?? held ?? (session.mode == .playback ? session.playback?.position(at: date) : nil) ?? now
        return min(max(t, now - Self.day), now)
    }

    /// Tile duration for a zoom: the finest 10 s × 2ⁿ grid whose tiles are at
    /// least `tileWidth` wide.
    static func slot(span: Double, width: CGFloat) -> Double {
        let target = span * Double(tileWidth / max(width, 1))
        var slot = finestSlot
        while slot < target { slot *= 2 }
        return slot
    }

    private func x(_ ms: Double, _ window: Window, _ width: CGFloat) -> CGFloat {
        CGFloat((ms - window.from) / (window.to - window.from)) * width
    }

    private func time(_ x: CGFloat, _ window: Window, _ width: CGFloat) -> Double {
        window.from + Double(x / max(width, 1)) * (window.to - window.from)
    }

    /// Binary search over sorted spans (O(log N) instead of O(N) per tile at 30 fps).
    private func recorded(_ t: Double, slack: Double) -> Bool {
        let spans = recordings.spans
        var lo = 0, hi = spans.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if Double(spans[mid].endMs) + slack < t { lo = mid + 1 } else { hi = mid }
        }
        return lo < spans.count && Double(spans[lo].startMs) - slack <= t
    }

    // MARK: pictures

    /// Ask for the tiles on screen and a screen either side, nearest the
    /// playhead (or the middle, if it is off screen) first. Answered times
    /// aren't asked again.
    private func fetch(window: Window, head: Double, slot: Double, now: Double) {
        let c = (window.from...window.to).contains(head) ? head : (window.from + window.to) / 2
        let first = Int(((window.from - span) / slot).rounded(.down)), last = Int(((window.to + span) / slot).rounded(.up))
        let times = (first...max(first, last))
            .map { (Double($0) + 0.5) * slot }
            .filter { $0 <= now && recorded($0, slack: slot / 2) }
            .sorted { abs($0 - c) < abs($1 - c) }
            .map { UInt64($0) }
        session.wantThumbs(Array(times.prefix(ThumbReply.maxTimes)), tolerance: UInt64(slot / 2))
    }

    // MARK: drawing

    private func draw(_ g: inout GraphicsContext, size: CGSize, window: Window, now: Double, head: Double, slot: Double) {
        let strip = CGRect(x: 0, y: Self.top, width: size.width, height: Self.stripHeight)
        g.fill(Path(roundedRect: strip, cornerRadius: 8), with: .color(.white.opacity(0.04)))
        var tiles = g
        tiles.clip(to: Path(roundedRect: strip, cornerRadius: 8))

        // Recorded stretches, under the pictures (shows through gaps still loading).
        for s in recordings.spans {
            let a = max(0, x(Double(s.startMs), window, size.width)), b = min(size.width, x(Double(s.endMs), window, size.width))
            guard b > a else { continue }
            tiles.fill(Path(CGRect(x: a, y: strip.minY, width: b - a, height: strip.height)), with: .color(.white.opacity(0.12)))
        }

        // Pictures, side by side.
        let first = Int((window.from / slot).rounded(.down)), last = Int((window.to / slot).rounded(.up))
        for k in first...max(first, last) {
            let a = Double(k) * slot, mid = a + slot / 2
            guard a <= now, recorded(mid, slack: slot / 2) else { continue }
            // This grid's picture, or a coarser one until it comes.
            guard let th = session.thumbs.nearest(UInt64(mid), within: UInt64(slot / 2))
                ?? session.thumbs.nearest(UInt64(mid), within: UInt64(slot * 4)) else { continue }
            let x0 = x(a, window, size.width), x1 = x(a + slot, window, size.width)
            let rect = CGRect(x: x0, y: strip.minY, width: x1 - x0, height: strip.height)
            var cell = tiles
            cell.clip(to: Path(rect.insetBy(dx: 0.5, dy: 0)))
            let img = th.small.size
            let scale = max(rect.width / img.width, rect.height / img.height)
            let fill = CGSize(width: img.width * scale, height: img.height * scale)
            cell.draw(Image(uiImage: th.small), in: CGRect(x: rect.midX - fill.width / 2, y: rect.midY - fill.height / 2, width: fill.width, height: fill.height))
        }

        // The future: nothing recorded yet.
        let nowX = x(now, window, size.width)
        if nowX < size.width {
            tiles.fill(Path(CGRect(x: max(0, nowX), y: strip.minY, width: size.width - max(0, nowX), height: strip.height)), with: .color(.black.opacity(0.6)))
            tiles.fill(Path(CGRect(x: nowX - 1, y: strip.minY, width: 2, height: strip.height)), with: .color(.red.opacity(0.8)))
        }

        drawMotion(&g, tiles: &tiles, size: size, window: window)
        drawPlayhead(&g, x: x(head, window, size.width), width: size.width, strip: strip)
    }

    /// A bar with a handle on top; off screen, an arrow at that edge.
    private func drawPlayhead(_ g: inout GraphicsContext, x px: CGFloat, width: CGFloat, strip: CGRect) {
        let outline = GraphicsContext.Shading.color(.black.opacity(0.45))
        if px < -1 || px > width + 1 {
            let left = px < 0
            let ex: CGFloat = left ? 0 : width, dir: CGFloat = left ? 1 : -1, my = strip.midY
            var arrow = Path()
            arrow.move(to: CGPoint(x: ex, y: my))
            arrow.addLine(to: CGPoint(x: ex + dir * 11, y: my - 9))
            arrow.addLine(to: CGPoint(x: ex + dir * 11, y: my + 9))
            arrow.closeSubpath()
            g.fill(arrow, with: .color(.white))
            g.stroke(arrow, with: outline, lineWidth: 0.5)
            return
        }
        let bar = Path(roundedRect: CGRect(x: px - 1.5, y: strip.minY - 2, width: 3, height: strip.height + 4), cornerRadius: 1.5)
        g.fill(bar, with: .color(.white))
        g.stroke(bar, with: outline, lineWidth: 0.5)
        let r: CGFloat = scrubbing == nil ? 6 : 8
        let knob = Path(ellipseIn: CGRect(x: px - r, y: Self.top - r + 1, width: r * 2, height: r * 2))
        g.fill(knob, with: .color(.white))
        g.stroke(knob, with: outline, lineWidth: 0.5)
    }

    /// Motion: a lane under the pictures, shaded by how much of each few
    /// points' time had motion; and, where events are sparse enough to tell
    /// apart, a thin mark at each start across the pictures.
    private func drawMotion(_ g: inout GraphicsContext, tiles: inout GraphicsContext, size: CGSize, window: Window) {
        let all = recordings.motion
        guard !all.isEmpty else { return }
        // Binary search to the first motion event that could overlap `window.from`.
        var lo = 0, hi = all.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if Double(all[mid].endMs) < window.from { lo = mid + 1 } else { hi = mid }
        }
        var endIdx = lo
        while endIdx < all.count, Double(all[endIdx].startMs) <= window.to { endIdx += 1 }
        guard endIdx > lo else { return }
        let visible = all[lo..<endIdx]
        let bucket: CGFloat = 3
        let n = Int((size.width / bucket).rounded(.up))
        let msPerBucket = span / Double(n)
        var covered = [Double](repeating: 0, count: n)
        for m in visible {
            let s = max(Double(m.startMs), window.from), e = min(max(Double(m.endMs), Double(m.startMs) + 1), window.to)
            guard e > s else { continue }
            let i0 = max(0, Int((s - window.from) / msPerBucket)), i1 = min(n - 1, Int((e - window.from) / msPerBucket))
            for i in i0...max(i0, i1) {
                let bs = window.from + Double(i) * msPerBucket
                covered[i] += max(0, min(e, bs + msPerBucket) - max(s, bs))
            }
        }
        let laneY = Self.top + Self.stripHeight + 3
        for i in 0..<n where covered[i] > 0 {
            let frac = min(1, covered[i] / msPerBucket)
            // Any motion shows; more of it, darker.
            let opacity = 0.35 + 0.65 * frac
            g.fill(Path(roundedRect: CGRect(x: CGFloat(i) * bucket, y: laneY, width: bucket, height: Self.laneHeight), cornerRadius: 1), with: .color(.orange.opacity(opacity)))
        }
        // Thin marks only while they stay apart (else the lane says it).
        if CGFloat(visible.count) * 10 <= size.width {
            for m in visible {
                let mx = x(Double(m.startMs), window, size.width)
                tiles.fill(Path(CGRect(x: mx - 0.75, y: Self.top, width: 1.5, height: Self.stripHeight)), with: .color(.orange.opacity(0.95)))
            }
        }
    }

    private func ticks(window: Window) -> some View {
        let n = 4
        return HStack {
            ForEach(0...n, id: \.self) { i in
                Text(Fmt.time(UInt64(window.from + (window.to - window.from) * Double(i) / Double(n))))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                if i < n { Spacer(minLength: 0) }
            }
        }
        .frame(height: 14)
    }

    // MARK: interaction

    /// From the playhead: move it (the range stays). From elsewhere: move the range.
    private func drag(width: CGFloat, window: Window, head: Double, slot: Double) -> some Gesture {
        DragGesture(minimumDistance: 6)
            .onChanged { g in
                let now = nowMs(Date())
                if dragging == nil {
                    let hx = x(head, window, width)
                    dragging = abs(g.startLocation.x - hx) <= Self.grab ? .scrub : .pan(startEnd: window.to)
                }
                switch dragging {
                case .scrub:
                    let t = min(max(time(min(max(g.location.x, 0), width), window, width), now - Self.day), now)
                    scrubbing = t
                    session.scrub = (t, slot)
                    // A finer picture under the playhead, ahead of the rest.
                    let fine = max(Self.finestSlot, slot / 4)
                    session.wantThumbs([UInt64((t / fine).rounded(.down) * fine + fine / 2)], tolerance: UInt64(fine / 2), urgent: true)
                case .pan(let startEnd):
                    let to = startEnd - Double(g.translation.width / width) * span
                    // Back at now: follow it again.
                    end = to >= now + span * Self.lead * 0.5 ? nil : to
                case nil:
                    break
                }
            }
            .onEnded { _ in
                defer { dragging = nil }
                guard case .scrub = dragging, let t = scrubbing else { return }
                withAnimation(.easeOut(duration: 0.2)) { session.scrub = nil }
                scrubbing = nil
                play(t, now: nowMs(Date()))
            }
    }

    /// Zoom about the playhead if it is on screen, else the middle.
    private func pinch(width: CGFloat, window: Window, head: Double) -> some Gesture {
        MagnifyGesture()
            .onChanged { g in
                let start = pinchStart ?? (span, end)
                pinchStart = start
                let newSpan = min(Self.day, max(Self.minSpan, start.span / g.magnification))
                rescale(to: newSpan, from: start, window: window, head: head)
            }
            .onEnded { _ in pinchStart = nil }
    }

    private func zoom(to newSpan: Double) {
        let now = nowMs(Date())
        withAnimation(.snappy) { rescale(to: newSpan, from: (span, end), window: window(now: now), head: playhead(at: Date(), now: now)) }
    }

    /// A range following now keeps following it; a swiped one keeps its anchor in place.
    private func rescale(to newSpan: Double, from start: (span: Double, end: Double?), window: Window, head: Double) {
        span = newSpan
        guard let e = start.end else { return }
        let anchor = (window.from...window.to).contains(head) ? head : (window.from + window.to) / 2
        end = anchor + (e - anchor) * newSpan / start.span
    }

    /// Play the tapped moment; a tap near a motion mark starts just before it.
    private func tap(x px: CGFloat, width: CGFloat, window: Window, now: Double) {
        var t = time(px, window, width)
        if let m = recordings.motion.min(by: { abs(x(Double($0.startMs), window, width) - px) < abs(x(Double($1.startMs), window, width) - px) }),
           abs(x(Double(m.startMs), window, width) - px) < 12 {
            t = Double(m.startMs) - 3000
        }
        play(t, now: now)
    }

    /// Play from `t`; past the end of the recordings (now) means live.
    private func play(_ t: Double, now: Double) {
        if t >= now - 2000 {
            held = nil
            if session.mode == .playback { session.goLive() }
            return
        }
        guard recorded(t, slack: 3000) else {
            held = nil
            session.notice = .init(text: "Nothing recorded then.", isError: false)
            return
        }
        tick += 1
        held = t
        Task {
            await session.play(at: t)
            held = nil
        }
    }
}

struct PlaybackControls: View {
    let session: CameraSession
    private let speeds: [Double] = [1, 2, 4, 8]

    var body: some View {
        HStack(spacing: 18) {
            if let p = session.playback, session.mode == .playback {
                Button { Task { await session.play(at: p.position(at: Date()) - 10_000) } } label: {
                    Image(systemName: "gobackward.10")
                }
                .accessibilityLabel("Back 10 seconds")
                Button { session.togglePause() } label: {
                    Image(systemName: p.paused ? "play.fill" : "pause.fill").frame(width: 28)
                }
                .font(.title2)
                .accessibilityLabel(p.paused ? "Play" : "Pause")
                Button { Task { await session.play(at: p.position(at: Date()) + 10_000) } } label: {
                    Image(systemName: "goforward.10")
                }
                .accessibilityLabel("Forward 10 seconds")
                Menu {
                    ForEach(speeds, id: \.self) { s in
                        Button("\(Int(s))×") { session.setSpeed(s) }
                    }
                } label: {
                    Text("\(Int(p.speed))×")
                        .font(.subheadline.weight(.semibold).monospacedDigit())
                        .frame(minWidth: 34)
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(.white.opacity(0.1), in: .capsule)
                }
                .accessibilityLabel("Speed \(Int(p.speed)) times")
                Spacer()
                Button {
                    session.goLive()
                } label: {
                    HStack(spacing: 5) {
                        Circle().fill(.red).frame(width: 7, height: 7)
                        Text("Live").font(.subheadline.weight(.semibold))
                    }
                    .padding(.horizontal, 12).padding(.vertical, 6)
                    .background(.white.opacity(0.1), in: .capsule)
                }
                .accessibilityLabel("Back to live")
            } else {
                Text("Drag the playhead or tap a moment to play it.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Spacer()
            }
        }
        .buttonStyle(.plain)
        .font(.title3)
        .padding(.horizontal, 20)
        .frame(height: 40)
    }
}

struct MotionList: View {
    let session: CameraSession
    let motion: [MotionSpan]

    var body: some View {
        List {
            Section {
                if motion.isEmpty {
                    Text("No motion in the last 24 hours.").foregroundStyle(.secondary)
                }
                ForEach(motion.reversed(), id: \.self) { m in
                    Button {
                        Task { await session.play(at: Double(m.startMs) - 3000) }
                    } label: {
                        HStack(spacing: 12) {
                            if let th = picture(m) {
                                Image(uiImage: th.small)
                                    .resizable()
                                    .aspectRatio(16 / 9, contentMode: .fill)
                                    .frame(width: 64, height: 36)
                                    .clipShape(.rect(cornerRadius: 4))
                            } else {
                                Image(systemName: "figure.walk.motion")
                                    .foregroundStyle(.orange)
                                    .frame(width: 64, height: 36)
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                Text(Fmt.time(m.startMs)).font(.body.monospacedDigit())
                                HStack(spacing: 6) {
                                    Text(relative(m.startMs)).font(.caption).foregroundStyle(.secondary)
                                    ForEach(m.labels.filter { $0 != .unknown }, id: \.self) { cls in
                                        Label(cls.title, systemImage: cls.symbol)
                                            .font(.caption2.weight(.medium))
                                            .padding(.horizontal, 6)
                                            .padding(.vertical, 1)
                                            .background(.secondary.opacity(0.18), in: .capsule)
                                            .foregroundStyle(.primary)
                                    }
                                }
                            }
                            Spacer()
                            Text(Fmt.duration(m.endMs - m.startMs))
                                .font(.callout.monospacedDigit())
                                .foregroundStyle(.secondary)
                            Image(systemName: "play.circle.fill").foregroundStyle(.tint)
                        }
                    }
                    .accessibilityLabel("Motion at \(Fmt.time(m.startMs)), \(Fmt.duration(m.endMs - m.startMs)). Play.")
                }
            } header: {
                Text("Motion")
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .refreshable { await session.refreshRecordings() }
        .task(id: [motion.count, session.thumbnailsReady ? 1 : 0]) {
            session.wantThumbs(motion.suffix(ThumbReply.maxTimes).map(Self.pictureTime), tolerance: Self.pictureTolerance)
        }
    }

    /// The camera takes an event's picture a moment after motion starts
    /// (the event's start time is approximate).
    static func pictureTime(_ m: MotionSpan) -> UInt64 { m.startMs + 1000 }
    static let pictureTolerance: UInt64 = 5000

    private func picture(_ m: MotionSpan) -> ThumbStore.Thumb? {
        let _ = session.thumbsVersion
        return session.thumbs.nearest(Self.pictureTime(m), within: Self.pictureTolerance)
    }

    private func relative(_ ms: UInt64) -> String {
        Date(timeIntervalSince1970: Double(ms) / 1000).formatted(.relative(presentation: .named))
    }
}
