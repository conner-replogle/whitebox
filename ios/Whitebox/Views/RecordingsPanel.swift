import SwiftUI
import WhiteboxKit

/// The last 24 hours: a timeline (drag to move, pinch to zoom, tap to play),
/// playback controls, and the motion events.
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

struct TimelineBar: View {
    let session: CameraSession
    let recordings: CameraSession.Recordings

    static let presets: [(String, Double)] = [("24h", 86_400_000), ("6h", 21_600_000), ("1h", 3_600_000), ("10m", 600_000)]
    @State private var span: Double = 3_600_000
    /// Right edge of the view; nil follows "now" (or the playhead).
    @State private var end: Double?
    @State private var dragStartEnd: Double?
    @State private var pinchStartSpan: Double?
    @State private var tapTick = 0

    private var now: Double { Double(recordings.nowMs) + Date().timeIntervalSince(fetched) * 1000 }
    @State private var fetched = Date()

    var body: some View {
        VStack(spacing: 8) {
            TimelineView(.animation(minimumInterval: 1 / 30, paused: session.playback?.paused ?? true)) { ctx in
                GeometryReader { geo in
                    let w = geo.size.width
                    let window = window(at: ctx.date)
                    let pos = session.playback?.position(at: ctx.date)
                    Canvas { g, size in
                        draw(&g, size: size, window: window, playhead: pos)
                    }
                    .contentShape(.rect)
                    .gesture(drag(width: w, window: window))
                    .simultaneousGesture(pinch)
                    .onTapGesture { p in tap(x: p.x, width: w, window: window) }
                    .overlay(alignment: .bottom) { ticks(window: window, width: w) }
                }
            }
            .frame(height: 74)
            .padding(.horizontal, 16)
            .accessibilityElement()
            .accessibilityLabel("Recordings timeline")
            .accessibilityHint("Tap to play from that time. Drag to move, pinch to zoom.")

            HStack(spacing: 6) {
                ForEach(Self.presets, id: \.0) { p in
                    Button(p.0) { withAnimation(.snappy) { span = p.1 } }
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(span == p.1 ? AnyShapeStyle(.tint.opacity(0.3)) : AnyShapeStyle(.white.opacity(0.07)), in: .capsule)
                        .foregroundStyle(span == p.1 ? .primary : .secondary)
                }
                Spacer()
                if end != nil {
                    Button("Now") { withAnimation(.snappy) { end = nil } }
                        .font(.caption.weight(.semibold))
                }
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 16)
        }
        .onChange(of: recordings) { fetched = Date() }
        .sensoryFeedback(.selection, trigger: tapTick)
    }

    private func window(at date: Date) -> (from: Double, to: Double) {
        let nowMs = Double(recordings.nowMs) + date.timeIntervalSince(fetched) * 1000
        var to = end ?? nowMs
        // Follow the playhead while it's playing and the user isn't steering.
        if end == nil, let p = session.playback?.position(at: date), session.mode == .playback {
            to = min(nowMs, max(p + span * 0.3, nowMs - 86_400_000 + span))
        }
        to = min(max(to, nowMs - 86_400_000 + span), nowMs)
        return (to - span, to)
    }

    private func x(_ ms: Double, _ window: (from: Double, to: Double), _ width: CGFloat) -> CGFloat {
        CGFloat((ms - window.from) / (window.to - window.from)) * width
    }

    private func draw(_ g: inout GraphicsContext, size: CGSize, window: (from: Double, to: Double), playhead: Double?) {
        let track = CGRect(x: 0, y: 14, width: size.width, height: 30)
        g.fill(Path(roundedRect: track, cornerRadius: 8), with: .color(.white.opacity(0.07)))
        for s in recordings.spans {
            let a = max(0, x(Double(s.startMs), window, size.width)), b = min(size.width, x(Double(s.endMs), window, size.width))
            guard b > a else { continue }
            g.fill(Path(roundedRect: CGRect(x: a, y: track.minY, width: max(2, b - a), height: track.height), cornerRadius: 6), with: .color(.blue.opacity(0.55)))
        }
        for m in recordings.motion {
            let a = x(Double(m.startMs), window, size.width), b = x(Double(m.endMs), window, size.width)
            guard b >= 0, a <= size.width else { continue }
            let r = CGRect(x: a, y: track.minY, width: max(3, b - a), height: track.height)
            g.fill(Path(roundedRect: r, cornerRadius: 2), with: .color(.orange.opacity(0.9)))
        }
        if let p = playhead {
            let px = x(p, window, size.width)
            if px >= 0, px <= size.width {
                g.fill(Path(roundedRect: CGRect(x: px - 1.5, y: 6, width: 3, height: 46), cornerRadius: 1.5), with: .color(.white))
                g.fill(Path(ellipseIn: CGRect(x: px - 5, y: 2, width: 10, height: 10)), with: .color(.white))
            }
        }
    }

    private func ticks(window: (from: Double, to: Double), width: CGFloat) -> some View {
        let n = 4
        return HStack {
            ForEach(0...n, id: \.self) { i in
                Text(Fmt.time(UInt64(window.from + (window.to - window.from) * Double(i) / Double(n))))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                if i < n { Spacer(minLength: 0) }
            }
        }
    }

    private func drag(width: CGFloat, window: (from: Double, to: Double)) -> some Gesture {
        DragGesture(minimumDistance: 8)
            .onChanged { g in
                let start = dragStartEnd ?? window.to
                dragStartEnd = start
                end = start - Double(g.translation.width / width) * span
            }
            .onEnded { _ in
                dragStartEnd = nil
                if let e = end, e >= now - 1000 { end = nil }
            }
    }

    private var pinch: some Gesture {
        MagnifyGesture()
            .onChanged { g in
                let start = pinchStartSpan ?? span
                pinchStartSpan = start
                span = min(86_400_000, max(60_000, start / g.magnification))
            }
            .onEnded { _ in pinchStartSpan = nil }
    }

    /// Play from the tapped moment; a tap near a motion event starts just before it.
    private func tap(x px: CGFloat, width: CGFloat, window: (from: Double, to: Double)) {
        var t = window.from + Double(px / width) * span
        if let m = recordings.motion.min(by: { abs(x(Double($0.startMs), window, width) - px) < abs(x(Double($1.startMs), window, width) - px) }),
           abs(x(Double(m.startMs), window, width) - px) < 14 {
            t = Double(m.startMs) - 3000
        }
        guard recordings.spans.contains(where: { Double($0.startMs) - 3000 <= t && t <= Double($0.endMs) }) else {
            session.notice = .init(text: "Nothing recorded then.", isError: false)
            return
        }
        tapTick += 1
        Task { await session.play(at: t) }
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
                Text("Tap the timeline or a motion event to play.")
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
                            Image(systemName: "figure.walk.motion")
                                .foregroundStyle(.orange)
                                .frame(width: 28)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(Fmt.time(m.startMs)).font(.body.monospacedDigit())
                                Text(relative(m.startMs)).font(.caption).foregroundStyle(.secondary)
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
    }

    private func relative(_ ms: UInt64) -> String {
        Date(timeIntervalSince1970: Double(ms) / 1000).formatted(.relative(presentation: .named))
    }
}
