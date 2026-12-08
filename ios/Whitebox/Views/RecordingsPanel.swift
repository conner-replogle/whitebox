import SwiftUI
import WhiteboxKit

struct TimelineFocus: Equatable {
    let id = UUID()
    let startMs: Double
    let endMs: Double
}

/// The last 24 hours: a timeline of pictures under a playhead, playback
/// controls, and the motion events.
struct RecordingsPanel: View {
    let session: CameraSession
    @State private var focus: TimelineFocus?

    var body: some View {
        VStack(spacing: 14) {
            if let rec = session.recordings {
                TimelineBar(session: session, recordings: rec, focus: focus)
                    .padding(.top, 10)
                PlaybackControls(session: session)
                MotionList(session: session, motion: rec.motion) { m in
                    focus = TimelineFocus(startMs: Double(m.startMs), endMs: Double(m.endMs))
                }
            } else if session.status == .live {
                ProgressView().padding(.top, 40)
            } else {
                ContentUnavailableView("Recordings", systemImage: "film.stack", description: Text("No cloud recordings yet. Connect to the camera to view local SD footage."))
            }
        }
        .task {
            if session.recordings == nil {
                await session.refreshRecordings()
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
    let focus: TimelineFocus?

    static let presets: [(String, Double)] = [("24h", 86_400_000), ("6h", 21_600_000), ("1h", 3_600_000), ("10m", 600_000), ("2m", 120_000)]
    static let speeds: [Double] = [1, 2, 4, 8]
    static let day: Double = 86_400_000
    static let minSpan: Double = 60_000
    /// At or below this span, the ticks show seconds.
    static let fineSpan: Double = 300_000
    static let clipPreroll: Double = 3_000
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
    /// An event's picture, uncropped (16:9) and as tall as the strip.
    static let cardWidth: CGFloat = stripHeight * 16 / 9
    /// Least room between two event pictures.
    static let cardGap: CGFloat = 4

    /// A motion event's own picture, drawn whole at its start.
    struct EventCard {
        let event: MotionSpan
        let thumb: ThumbStore.Thumb
        let rect: CGRect
    }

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
    @State private var playSeq = 0
    @State private var fetched = Date()

    enum DragKind {
        case scrub
        case pan(startEnd: Double)
    }

    private struct FetchKey: Equatable {
        let slot: Int
        let bucket: Int
        let ready: Bool
        let events: Int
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
                        .onTapGesture { p in tap(x: p.x, width: w, window: win) }
                        .task(id: FetchKey(slot: Int(slot), bucket: Int((win.from / slot).rounded(.down)), ready: session.thumbnailsReady, events: recordings.motion.count)) {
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
                    Button { zoom(to: p.1) } label: {
                        Text(p.0)
                            .font(.caption.weight(.semibold))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 6)
                            .background(span == p.1 ? AnyShapeStyle(.tint.opacity(0.3)) : AnyShapeStyle(.white.opacity(0.08)), in: .capsule)
                            .foregroundStyle(span == p.1 ? .primary : .secondary)
                    }
                }
                Menu {
                    ForEach(Self.speeds, id: \.self) { s in
                        Button("\(Int(s))×") { session.setSpeed(s) }
                    }
                } label: {
                    let curSpeed = session.playback?.speed ?? session.playbackSpeed
                    Text("\(Int(curSpeed))×")
                        .font(.caption.weight(.semibold).monospacedDigit())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                        .background(curSpeed > 1 ? AnyShapeStyle(.tint.opacity(0.3)) : AnyShapeStyle(.white.opacity(0.08)), in: .capsule)
                        .foregroundStyle(curSpeed > 1 ? .primary : .secondary)
                }
                .accessibilityLabel("Playback speed \(Int(session.playback?.speed ?? session.playbackSpeed)) times")
                if end != nil {
                    Button { withAnimation(.snappy) { end = nil } } label: {
                        Text("Now")
                            .font(.caption.weight(.semibold))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 6)
                            .background(.white.opacity(0.12), in: .capsule)
                            .foregroundStyle(.primary)
                    }
                }
            }
            .buttonStyle(.plain)
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 16)
        }
        .onChange(of: recordings) { fetched = Date() }
        .onChange(of: focus) { _, f in
            guard let f else { return }
            focusClip(f)
        }
        .onChange(of: session.mode) { _, mode in
            if mode == .live { held = nil }
        }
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
    private func recordingSpan(at t: Double, slack: Double) -> RecordingSpan? {
        let spans = recordings.spans
        var lo = 0, hi = spans.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if Double(spans[mid].endMs) + slack < t { lo = mid + 1 } else { hi = mid }
        }
        guard lo < spans.count, Double(spans[lo].startMs) - slack <= t else { return nil }
        return spans[lo]
    }

    private func recorded(_ t: Double, slack: Double) -> Bool {
        recordingSpan(at: t, slack: slack) != nil
    }

    /// Back up by `ms` before `t`, without stepping backward out of the recording span or past 24h.
    private func preroll(_ t: Double, by ms: Double, now: Double) -> Double {
        let backed = max(now - Self.day, t - ms)
        if let s = recordingSpan(at: t, slack: 3000) {
            return max(Double(s.startMs), backed)
        }
        return backed
    }

    /// The thumbnail drawn for a tile centered at `mid` (this grid's picture, or a coarser one until it arrives).
    private func tileThumb(at mid: Double, slot: Double) -> ThumbStore.Thumb? {
        guard mid >= 0 else { return nil }
        return session.thumbs.nearest(UInt64(mid), within: UInt64(slot / 2))
            ?? session.thumbs.nearest(UInt64(mid), within: UInt64(slot * 4))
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
        // Each event's own picture (taken as motion started), labelled and newest first.
        let events = visibleMotion(window)
            .filter { !session.thumbs.isAnswered(MotionList.pictureTime($0)) }
            .sorted(by: Self.cardOrder)
            .prefix(16)
            .map(MotionList.pictureTime)
        if !events.isEmpty { session.wantThumbs(Array(events), tolerance: MotionList.pictureTolerance) }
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
            guard let th = tileThumb(at: mid, slot: slot) else { continue }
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
        let visible = visibleMotion(window)
        guard !visible.isEmpty else { return }
        let laneY = Self.top + Self.stripHeight + 3
        // Draw each grouped motion session as one smooth continuous orange capsule.
        for m in visible {
            let s = max(Double(m.startMs), window.from)
            let e = min(max(Double(m.endMs), Double(m.startMs) + 1), window.to)
            guard e > s else { continue }
            let x0 = max(0, x(s, window, size.width))
            let x1 = min(size.width, max(x0 + 3, x(e, window, size.width)))
            let rect = CGRect(x: x0, y: laneY, width: x1 - x0, height: Self.laneHeight)
            g.fill(Path(roundedRect: rect, cornerRadius: Self.laneHeight / 2), with: .color(.orange.opacity(0.9)))
        }
        // Thin start marks across the filmstrip only while they stay well-spaced.
        if CGFloat(visible.count) * 10 <= size.width {
            for m in visible {
                let mx = x(Double(m.startMs), window, size.width)
                tiles.fill(Path(CGRect(x: mx - 0.75, y: Self.top, width: 1.5, height: Self.stripHeight)), with: .color(.orange.opacity(0.95)))
            }
        }

        // At each event's start where there is room: its own picture, whole,
        // with what was seen (person, pet…) on it.
        let cards = eventCards(visible, window: window, width: size.width)
        for c in cards {
            let shape = Path(roundedRect: c.rect, cornerRadius: 6)
            var cell = tiles
            cell.clip(to: shape)
            cell.fill(shape, with: .color(.black))
            cell.draw(Image(uiImage: c.thumb.small), in: c.rect)
            tiles.stroke(shape, with: .color(.black.opacity(0.5)), lineWidth: 3)
            tiles.stroke(shape, with: .color(.orange), lineWidth: 1.5)
            drawBadge(&tiles, labels: c.event.labels, at: CGPoint(x: c.rect.minX + 4, y: c.rect.minY + 4))
        }
        // Labelled events with no picture shown: just the badge, at the mark.
        if CGFloat(visible.count) * 10 <= size.width {
            let shown = Set(cards.map(\.event.startMs))
            for m in visible where !shown.contains(m.startMs) && m.labels.contains(where: \.isKnown) {
                let mx = x(Double(m.startMs), window, size.width)
                guard !cards.contains(where: { $0.rect.insetBy(dx: -24, dy: 0).contains(CGPoint(x: mx, y: $0.rect.midY)) }) else { continue }
                drawBadge(&tiles, labels: m.labels, at: CGPoint(x: min(max(mx + 2, 2), size.width - 30), y: Self.top + 4))
            }
        }
    }

    /// Person / pet / vehicle symbols on a dark capsule, its top-left at `p`.
    private func drawBadge(_ g: inout GraphicsContext, labels: [DetectClass], at p: CGPoint) {
        let known = labels.filter(\.isKnown)
        guard !known.isEmpty else { return }
        let text = known.dropFirst().reduce(Text(Image(systemName: known[0].symbol))) { t, cls in
            Text("\(t) \(Image(systemName: cls.symbol))")
        }
        let resolved = g.resolve(text.font(.system(size: 10, weight: .bold)).foregroundStyle(.white))
        let ts = resolved.measure(in: CGSize(width: 200, height: 40))
        let rect = CGRect(x: p.x, y: p.y, width: ts.width + 10, height: max(ts.height, 12) + 4)
        g.fill(Path(roundedRect: rect, cornerRadius: rect.height / 2), with: .color(.black.opacity(0.65)))
        g.draw(resolved, at: CGPoint(x: rect.midX, y: rect.midY), anchor: .center)
    }

    /// Motion events overlapping the range (binary search: there may be thousands).
    private func visibleMotion(_ window: Window) -> ArraySlice<MotionSpan> {
        let all = recordings.motion
        var lo = 0, hi = all.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if Double(all[mid].endMs) < window.from { lo = mid + 1 } else { hi = mid }
        }
        var endIdx = lo
        while endIdx < all.count, Double(all[endIdx].startMs) <= window.to { endIdx += 1 }
        return all[lo..<endIdx]
    }

    /// People and pets before plain motion, then newest first.
    static func cardOrder(_ a: MotionSpan, _ b: MotionSpan) -> Bool {
        let la = a.labels.contains(where: \.isKnown), lb = b.labels.contains(where: \.isKnown)
        return la != lb ? la : a.startMs > b.startMs
    }

    /// Where events' own pictures go: starting at each event's start, never
    /// overlapping; when they don't all fit, people and pets first, then the
    /// newest. Events whose picture hasn't come yet take no room.
    private func eventCards(_ visible: ArraySlice<MotionSpan>, window: Window, width: CGFloat) -> [EventCard] {
        guard width > Self.cardWidth * 1.5 else { return [] }
        let ranked = visible.sorted(by: Self.cardOrder)
        var cards: [EventCard] = []
        for m in ranked {
            let mx = x(Double(m.startMs), window, width)
            guard mx >= -Self.cardWidth / 2, mx <= width else { continue }
            let rect = CGRect(x: min(max(mx, 0), width - Self.cardWidth), y: Self.top, width: Self.cardWidth, height: Self.stripHeight)
            guard !cards.contains(where: { $0.rect.insetBy(dx: -Self.cardGap, dy: 0).intersects(rect) }) else { continue }
            guard let th = session.thumbs.eventShot(MotionList.pictureTime(m), within: MotionList.pictureTolerance) else { continue }
            cards.append(EventCard(event: m, thumb: th, rect: rect))
            if cards.count >= Int(width / Self.cardWidth) { break }
        }
        return cards
    }

    private func ticks(window: Window) -> some View {
        let fine = span <= Self.fineSpan
        let n = fine ? 3 : 4
        return HStack {
            ForEach(0...n, id: \.self) { i in
                let ms = window.from + (window.to - window.from) * Double(i) / Double(n)
                Text(fine ? Fmt.clock(ms) : Fmt.time(UInt64(max(0, ms))))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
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

    /// Frame `t` in a zoomed-in window (slightly left of center so playback has room ahead).
    private func focusWindow(on t: Double, span newSpan: Double, now: Double) {
        let clampedSpan = min(Self.day, max(Self.minSpan, newSpan))
        let latest = now + clampedSpan * Self.lead
        let targetEnd = t + clampedSpan * 0.65
        span = clampedSpan
        if targetEnd >= now + clampedSpan * Self.lead * 0.5 {
            end = nil
        } else {
            end = min(max(targetEnd, now - Self.day + clampedSpan), latest)
        }
    }

    /// Move the timeline (keeping the current zoom level) to a motion clip selected from the list.
    private func focusClip(_ f: TimelineFocus) {
        let now = nowMs(Date())
        scrubbing = nil
        session.scrub = nil
        let target = preroll(f.startMs, by: Self.clipPreroll, now: now)
        let win = window(now: now)
        if target < win.from || target > win.to {
            withAnimation(.snappy) {
                focusWindow(on: target, span: span, now: now)
            }
        }
        play(target, now: now)
    }

    /// Play exactly the tapped moment (no snapping to a picture or an event).
    private func tap(x px: CGFloat, width: CGFloat, window: Window) {
        play(time(px, window, width), now: nowMs(Date()))
    }

    /// Play from `t`; past the end of the recordings (now) means live.
    private func play(_ t: Double, now: Double) {
        if t >= now - 2000 {
            playSeq &+= 1
            held = nil
            if session.mode == .playback { session.goLive() }
            return
        }
        guard recorded(t, slack: 3000) else {
            held = nil
            session.notice = .init(text: "Nothing recorded then.", isError: false)
            return
        }
        playSeq &+= 1
        let seq = playSeq
        tick += 1
        held = t
        Task {
            await session.play(at: t)
            if seq == playSeq { held = nil }
        }
    }
}

struct PlaybackControls: View {
    let session: CameraSession

    var body: some View {
        HStack(spacing: 24) {
            if let p = session.playback, session.mode == .playback {
                Button { Task { await session.play(at: p.position(at: Date()) - 30_000) } } label: {
                    Image(systemName: "gobackward.30")
                }
                .accessibilityLabel("Back 30 seconds")
                Button { Task { await session.play(at: p.position(at: Date()) - 10_000) } } label: {
                    Image(systemName: "gobackward.10")
                }
                .accessibilityLabel("Back 10 seconds")
                Button { session.togglePause() } label: {
                    Image(systemName: p.paused ? "play.fill" : "pause.fill")
                        .font(.title)
                        .frame(width: 36)
                }
                .accessibilityLabel(p.paused ? "Play" : "Pause")
                Button { Task { await session.play(at: p.position(at: Date()) + 10_000) } } label: {
                    Image(systemName: "goforward.10")
                }
                .accessibilityLabel("Forward 10 seconds")
                Button { Task { await session.play(at: p.position(at: Date()) + 30_000) } } label: {
                    Image(systemName: "goforward.30")
                }
                .accessibilityLabel("Forward 30 seconds")
            } else {
                Text("Drag the playhead or tap a moment to play it.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
        .buttonStyle(.plain)
        .font(.title3)
        .padding(.horizontal, 20)
        .frame(maxWidth: .infinity)
        .frame(height: 40)
    }
}

struct MotionList: View {
    let session: CameraSession
    let motion: [MotionSpan]
    let onSelect: (MotionSpan) -> Void

    var body: some View {
        List {
            Section {
                if motion.isEmpty {
                    Text("No motion in the last 24 hours.").foregroundStyle(.secondary)
                }
                ForEach(motion.reversed(), id: \.self) { m in
                    Button {
                        onSelect(m)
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
                            VStack(alignment: .leading, spacing: 3) {
                                HStack(spacing: 6) {
                                    Text(Fmt.time(m.startMs))
                                        .font(.body.weight(.medium).monospacedDigit())
                                        .lineLimit(1)
                                        .fixedSize()
                                    ForEach(m.labels.filter { $0 != .unknown }, id: \.self) { cls in
                                        HStack(spacing: 3) {
                                            Image(systemName: cls.symbol)
                                            Text(cls.title)
                                        }
                                        .font(.caption2.weight(.semibold))
                                        .lineLimit(1)
                                        .fixedSize()
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(.white.opacity(0.12), in: .capsule)
                                        .foregroundStyle(.primary)
                                    }
                                }
                                Text(relative(m.startMs))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                    .minimumScaleFactor(0.85)
                            }
                            Spacer(minLength: 6)
                            HStack(spacing: 8) {
                                Text(Fmt.duration(m.endMs - m.startMs))
                                    .font(.callout.monospacedDigit())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                Image(systemName: "play.circle.fill")
                                    .foregroundStyle(.tint)
                            }
                            .fixedSize()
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
        return session.thumbs.eventShot(Self.pictureTime(m), within: Self.pictureTolerance)
    }

    private func relative(_ ms: UInt64) -> String {
        Date(timeIntervalSince1970: Double(ms) / 1000).formatted(.relative(presentation: .named))
    }
}

extension DetectClass {
    /// A class the camera named (not `unknown`).
    var isKnown: Bool { self != .unknown }
}
