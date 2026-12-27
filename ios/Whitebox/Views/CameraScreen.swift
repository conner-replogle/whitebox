import SwiftUI
import WhiteboxKit

/// The camera: video first, everything else out of its way.
struct CameraScreen: View {
    let session: CameraSession
    @Environment(AppModel.self) private var model
    @Environment(PhotoStore.self) private var photos
    @State private var tab: Tab = .live
    @State private var fullscreen = false
    @State private var showDevices = false
    @State private var showPhotos = false
    @State private var showCameraSettings = false
    @State private var flash = false
    @State private var saved = 0

    enum Tab: String, CaseIterable {
        case live = "Live", recordings = "Recordings"
    }

    var body: some View {
        VStack(spacing: 0) {
            VideoStage(session: session, fullscreen: $fullscreen, flash: flash)
                .aspectRatio(16 / 9, contentMode: .fit)
                .clipShape(.rect(cornerRadius: 0))
            Picker("View", selection: $tab) {
                ForEach(Tab.allCases, id: \.self) { Text($0.rawValue) }
            }
            .pickerStyle(.segmented)
            .padding(.horizontal, 16)
            .padding(.top, 14)
            .padding(.bottom, 4)
            Group {
                switch tab {
                case .live: LivePanel(session: session, takePhoto: takePhoto)
                case .recordings: RecordingsPanel(session: session)
                }
            }
            .frame(maxHeight: .infinity, alignment: .top)
        }
        .background(Color.black)
        .navigationTitle(session.name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbarBackground(.black, for: .navigationBar)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if !session.pendingJoins.isEmpty {
                    Button { showDevices = true } label: {
                        Image(systemName: "person.2.badge.plus")
                            .symbolRenderingMode(.multicolor)
                    }
                    .accessibilityLabel("Devices, \(session.pendingJoins.count) waiting")
                }
                Button { showPhotos = true } label: {
                    Image(systemName: "photo.on.rectangle")
                }
                .accessibilityLabel("Photos")
                Button { showCameraSettings = true } label: {
                    Image(systemName: "gearshape")
                }
                .accessibilityLabel("Camera Settings")
            }
        }
        .onAppear {
            session.setWantsStream(true)
            if session.pendingAlertPlayMs != nil || session.mode == .playback {
                tab = .recordings
            }
        }
        // Presenting full screen can report a disappear; the stream must survive it.
        .onDisappear { if !fullscreen { session.setWantsStream(false) } }
        .onChange(of: session.alertPlaybackTrigger) { _, _ in
            tab = .recordings
        }
        // What the camera list shows for this camera after leaving.
        .task(id: session.status == .live && session.mode == .live) {
            guard session.status == .live, session.mode == .live else { return }
            try? await Task.sleep(for: .seconds(1))
            while !Task.isCancelled {
                await session.keepLastFrame()
                try? await Task.sleep(for: .seconds(10))
            }
        }
        .onChange(of: tab) { _, t in
            if t == .live, session.mode == .playback { session.goLive() }
            if t == .recordings { Task { await session.refreshRecordings() } }
        }
        .onChange(of: session.pendingJoins.count) { old, new in if new > old { showDevices = true } }
        .fullScreenCover(isPresented: $fullscreen) {
            FullscreenVideo(session: session, takePhoto: takePhoto)
        }
        .sheet(isPresented: $showDevices) { DevicesView(session: session) }
        .sheet(isPresented: $showPhotos) { PhotosView() }
        .sheet(isPresented: $showCameraSettings) { CameraSettingsView(session: session) }
        .noticeToast(session: session)
        .sensoryFeedback(.success, trigger: saved)
    }

    private func takePhoto() {
        Task {
            guard let image = await session.snapshotAsync() else {
                session.notice = .init(text: "No picture yet. Try again once video is showing.", isError: true)
                return
            }
            withAnimation(.easeOut(duration: 0.08)) { flash = true }
            Task {
                try? await Task.sleep(for: .milliseconds(120))
                withAnimation(.easeIn(duration: 0.25)) { flash = false }
            }
            if await photos.saveAsync(image, camera: session.name) != nil {
                saved += 1
                session.notice = .init(text: "Photo saved in Whitebox.", isError: false)
            } else {
                session.notice = .init(text: "Could not save photo.", isError: true)
            }
        }
    }
}

/// The picture nearest the time under a finger scrubbing the filmstrip.
/// Shows the already-decoded tile immediately while the full 640x360 frame
/// decodes off the main thread, keeping 60–120 Hz scrubbing smooth.
struct ScrubPreview: View {
    let session: CameraSession
    let timeMs: Double
    let within: Double
    let fill: Bool
    @State private var fullImage: (wallMs: UInt64, image: UIImage)?

    var body: some View {
        let _ = session.thumbsVersion
        let th = session.thumbs.nearest(UInt64(max(0, timeMs)), within: UInt64(within))
        let display: UIImage? = if let th {
            session.thumbs.cachedFull(th.wallMs) ?? (fullImage?.wallMs == th.wallMs ? fullImage?.image : nil) ?? th.small
        } else {
            nil
        }
        ZStack(alignment: .bottom) {
            Color.black
            if let img = display {
                Image(uiImage: img)
                    .resizable()
                    .aspectRatio(contentMode: fill ? .fill : .fit)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .clipped()
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            Text(Fmt.clock(timeMs))
                .font(.subheadline.weight(.semibold).monospacedDigit())
                .padding(.horizontal, 10).padding(.vertical, 4)
                .background(.black.opacity(0.6), in: .capsule)
                .padding(.bottom, 10)
        }
        .task(id: th?.wallMs) {
            guard let th, session.thumbs.cachedFull(th.wallMs) == nil else { return }
            if let img = await ThumbStore.decodeFull(th.jpeg), !Task.isCancelled {
                session.thumbs.cacheFull(th.wallMs, image: img)
                fullImage = (th.wallMs, img)
            }
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

/// Live and recorded video stay mounted and crossfade, so switching never
/// flashes black. Swipe to pan and tilt; double-tap to fill.
struct VideoStage: View {
    let session: CameraSession
    @Binding var fullscreen: Bool
    var flash = false
    var showsFullscreenButton = true
    /// The inline stage owns the photo grabber; a second stage must not detach it.
    var grabs = true
    @State private var fill = false
    @State private var drag: CGSize = .zero
    @AppStorage(Prefs.motionTagging) private var tagging = true

    private var privacy: Bool { session.state?.privacy == true }

    var body: some View {
        ZStack {
            Color.black
            VideoView(track: session.liveTrack, fill: fill, grabber: grabs && session.mode == .live ? session.grabber : nil)
                .opacity(session.mode == .live ? 1 : 0)
            if tagging, session.mode == .live, session.status == .live, !privacy {
                MotionTags(boxes: session.motionBoxes, fill: fill)
            }
            if privacy, session.mode == .live, session.status == .live {
                PrivacyCover(session: session)
                    .transition(.opacity)
            }
            VideoView(track: session.recordedTrack, fill: fill, grabber: grabs && session.mode == .playback && !session.isCloudPlayback ? session.grabber : nil)
                .opacity(session.mode == .playback && !session.isCloudPlayback ? 1 : 0)
            CloudVideoView(player: session.cloudPlayer, fill: fill)
                .opacity(session.isCloudPlayback ? 1 : 0)
            if session.isCloudPlayback, session.cloudPlayer.isLoading {
                ProgressView()
                    .tint(.white)
                    .padding(12)
                    .background(.black.opacity(0.45), in: .circle)
            }
            if let scrub = session.scrub {
                ScrubPreview(session: session, timeMs: scrub.timeMs, within: scrub.within, fill: fill)
                    .transition(.opacity)
            }
            if session.status != .live, !session.isCloudPlayback {
                StatusOverlay(session: session)
                    .transition(.opacity)
            }
            Color.white.opacity(flash ? 0.6 : 0).allowsHitTesting(false)
            VStack {
                HStack(alignment: .top) {
                    ModeBadge(session: session)
                    Spacer()
                    if session.mode == .live, session.motion {
                        Label("Motion", systemImage: "figure.walk.motion")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 8).padding(.vertical, 4)
                            .background(.orange.opacity(0.9), in: .capsule)
                            .foregroundStyle(.black)
                            .transition(.scale.combined(with: .opacity))
                    }
                }
                Spacer()
                HStack(alignment: .bottom) {
                    if let v = session.viewers, v.live + v.playback > 1 {
                        Label("\(v.live + v.playback)", systemImage: "eye")
                            .font(.caption2.weight(.medium))
                            .padding(.horizontal, 7).padding(.vertical, 3)
                            .background(.black.opacity(0.45), in: .capsule)
                            .accessibilityLabel("\(v.live + v.playback) viewers")
                    }
                    Spacer()
                    OverlayButton(systemImage: session.soundOn ? "speaker.wave.2.fill" : "speaker.slash.fill",
                                  label: session.soundOn ? "Mute" : "Unmute") { session.soundOn.toggle() }
                    if showsFullscreenButton {
                        OverlayButton(systemImage: "arrow.up.left.and.arrow.down.right", label: "Full screen") { fullscreen = true }
                    }
                }
            }
            .padding(10)
        }
        .contentShape(.rect)
        .animation(.easeInOut(duration: 0.25), value: session.mode)
        .animation(.easeInOut(duration: 0.2), value: session.status)
        .animation(.easeInOut(duration: 0.3), value: privacy)
        .animation(.spring(duration: 0.3), value: session.motion)
        .onTapGesture(count: 2) { withAnimation { fill.toggle() } }
        .gesture(
            DragGesture(minimumDistance: 24)
                .onEnded { g in
                    guard session.mode == .live, session.hasPTZ, session.controlReady, !privacy else { return }
                    // Swipe the picture where you want to look: drag right pans left.
                    let pan = Int(-g.translation.width * 3)
                    let tilt = Int(g.translation.height * 2)
                    if abs(pan) > 40 || abs(tilt) > 40 { session.ptz(pan: pan, tilt: tilt) }
                }
        )
    }
}

struct ModeBadge: View {
    let session: CameraSession

    private var visible: Bool { session.status == .live || session.isCloudPlayback }

    var body: some View {
        Group {
            if session.isCloudPlayback {
                TimelineView(.periodic(from: .now, by: 1)) { ctx in
                    HStack(spacing: 5) {
                        Image(systemName: "icloud.fill")
                        Text(session.playback.map { Fmt.clock($0.position(at: ctx.date)) } ?? "Cloud")
                            .monospacedDigit()
                    }
                }
            } else if session.status == .live {
                if session.mode == .live, session.state?.privacy == true {
                    Label("PRIVATE", systemImage: "eye.slash.fill")
                } else if session.mode == .live {
                    HStack(spacing: 5) {
                        Circle().fill(.red).frame(width: 7, height: 7)
                        Text("LIVE")
                        if let ms = session.stats?.latencyMs {
                            Text("·")
                                .foregroundStyle(.white.opacity(0.5))
                            Text(Fmt.latency(ms))
                                .monospacedDigit()
                                .foregroundStyle(Fmt.latencyColor(ms))
                        }
                    }
                } else {
                    TimelineView(.periodic(from: .now, by: 1)) { ctx in
                        HStack(spacing: 5) {
                            Image(systemName: "clock.arrow.circlepath")
                            Text(session.playback.map { Fmt.clock($0.position(at: ctx.date)) } ?? "Playback")
                                .monospacedDigit()
                        }
                    }
                }
            }
        }
        .font(.caption.weight(.bold))
        .padding(.horizontal, 8).padding(.vertical, 4)
        .background(.black.opacity(0.5), in: .capsule)
        .opacity(visible ? 1 : 0)
    }
}

struct StatusOverlay: View {
    let session: CameraSession

    var body: some View {
        VStack(spacing: 10) {
            switch session.status {
            case .offline:
                Image(systemName: "wifi.slash").font(.title2)
            case .failed:
                Image(systemName: "exclamationmark.triangle").font(.title2)
            default:
                ProgressView().tint(.white)
            }
            if let m = session.message {
                Text(m)
                    .font(.footnote)
                    .multilineTextAlignment(.center)
                    .foregroundStyle(.white.opacity(0.85))
                    .padding(.horizontal, 32)
            }
            if session.status == .failed || session.status == .offline {
                Button("Retry") { session.retryNow() }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(.black.opacity(0.55))
    }
}

struct OverlayButton: View {
    let systemImage: String
    let label: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.system(size: 14, weight: .semibold))
                .frame(width: 32, height: 32)
                .background(.black.opacity(0.45), in: .circle)
        }
        .foregroundStyle(.white)
        .accessibilityLabel(label)
    }
}

// MARK: - Live

struct LivePanel: View {
    let session: CameraSession
    let takePhoto: () -> Void

    var body: some View {
        VStack(spacing: 22) {
            HStack(spacing: 0) {
                TalkButton(session: session)
                    .frame(maxWidth: .infinity)
                ControlButton(systemImage: "camera.fill", label: "Photo", action: takePhoto)
                    .frame(maxWidth: .infinity)
                    .disabled(session.status != .live || isPrivate)
                NightMenu(session: session)
                    .frame(maxWidth: .infinity)
                PrivacyButton(session: session)
                    .frame(maxWidth: .infinity)
            }
            .padding(.top, 18)
            if session.hasPTZ, !isPrivate {
                PTZPad(session: session)
                    .disabled(!session.controlReady)
                Text("Or swipe the picture to look around.")
                    .font(.footnote)
                    .foregroundStyle(.tertiary)
            }
            if let s = session.stats, session.status == .live, !isPrivate {
                Text(Fmt.stats(s))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(.horizontal, 24)
        .disabled(session.status != .live)
    }

    private var isPrivate: Bool { session.state?.privacy == true }
}

/// Privacy mode: the camera stops watching, listening, recording and
/// alerting, and turns its lens down into its base.
struct PrivacyButton: View {
    let session: CameraSession

    var body: some View {
        let on = session.state?.privacy == true
        ControlButton(systemImage: on ? "eye.slash.fill" : "eye.slash", label: "Privacy", active: on) {
            session.setPrivacy(!on)
        }
        .disabled(session.state == nil)
        .sensoryFeedback(.impact(weight: .medium), trigger: on)
        .accessibilityLabel("Privacy mode")
        .accessibilityValue(on ? "On" : "Off")
        .accessibilityHint("The camera stops watching, listening and recording, and turns its lens away")
    }
}

/// Over the live picture while privacy mode is on.
struct PrivacyCover: View {
    let session: CameraSession

    var body: some View {
        VStack(spacing: 10) {
            Image(systemName: "eye.slash.fill").font(.title)
            Text("Privacy Mode").font(.headline)
            Text("The camera isn't watching, listening, recording or sending alerts.")
                .font(.footnote)
                .multilineTextAlignment(.center)
                .foregroundStyle(.white.opacity(0.75))
                .padding(.horizontal, 32)
            Button("Turn Off") { session.setPrivacy(false) }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .tint(.white)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(.black)
    }
}

struct ControlButton: View {
    let systemImage: String
    let label: String
    var active = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            ControlButtonLabel(systemImage: systemImage, label: label, active: active)
        }
        .buttonStyle(.plain)
    }
}

struct ControlButtonLabel: View {
    let systemImage: String
    let label: String
    var active = false
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: systemImage)
                .font(.system(size: 22, weight: .medium))
                .frame(width: 62, height: 62)
                .background(active ? AnyShapeStyle(.tint) : AnyShapeStyle(.white.opacity(0.1)), in: .circle)
                .foregroundStyle(active ? .white : .primary)
            Text(label)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .opacity(enabled ? 1 : 0.4)
        .contentShape(.rect)
    }
}

/// Hold to talk through the camera's speaker.
struct TalkButton: View {
    let session: CameraSession
    @State private var pressed = false

    var body: some View {
        ControlButtonLabel(systemImage: session.talking ? "mic.fill" : "mic", label: session.talking ? "Talking" : "Hold to Talk", active: session.talking)
            .scaleEffect(pressed ? 0.94 : 1)
            .animation(.spring(duration: 0.2), value: pressed)
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { _ in
                        if !pressed {
                            pressed = true
                            session.setTalking(true)
                        }
                    }
                    .onEnded { _ in
                        pressed = false
                        session.setTalking(false)
                    }
            )
            .sensoryFeedback(.impact(weight: .medium), trigger: pressed)
            .accessibilityElement()
            .accessibilityLabel("Talk")
            .accessibilityHint("Hold to speak through the camera")
            .accessibilityAddTraits(.isButton)
    }
}

struct NightMenu: View {
    let session: CameraSession

    var body: some View {
        Menu {
            Picker("Night vision", selection: Binding(get: { session.state?.night ?? .auto }, set: { session.setNight($0) })) {
                Label("Automatic", systemImage: "circle.lefthalf.filled").tag(NightMode.auto)
                Label("Day", systemImage: "sun.max").tag(NightMode.day)
                Label("Night", systemImage: "moon.stars").tag(NightMode.night)
            }
        } label: {
            ControlButtonLabel(systemImage: icon, label: label)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Night vision, \(label)")
    }

    private var icon: String {
        switch session.state?.night ?? .auto {
        case .auto: "circle.lefthalf.filled"
        case .day: "sun.max"
        case .night: "moon.stars.fill"
        }
    }

    private var label: String {
        switch session.state?.night ?? .auto {
        case .auto: "Auto"
        case .day: "Day"
        case .night: "Night"
        }
    }
}

/// Pan and tilt (motor steps per press, as in the camera's own app).
struct PTZPad: View {
    let session: CameraSession
    @State private var tick = 0
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        ZStack {
            Circle().fill(.white.opacity(0.06)).frame(width: 150, height: 150)
            VStack(spacing: 0) {
                arrow("chevron.up", "Tilt up", 0, 150)
                HStack(spacing: 0) {
                    arrow("chevron.left", "Pan left", -300, 0)
                    Circle().fill(.white.opacity(0.1)).frame(width: 18, height: 18).frame(width: 50, height: 50)
                    arrow("chevron.right", "Pan right", 300, 0)
                }
                arrow("chevron.down", "Tilt down", 0, -150)
            }
        }
        .opacity(enabled ? 1 : 0.4)
        .sensoryFeedback(.selection, trigger: tick)
    }

    private func arrow(_ icon: String, _ label: String, _ pan: Int, _ tilt: Int) -> some View {
        Button {
            tick += 1
            session.ptz(pan: pan, tilt: tilt)
        } label: {
            Image(systemName: icon)
                .font(.system(size: 18, weight: .semibold))
                .frame(width: 50, height: 50)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .buttonRepeatBehavior(.enabled)
        .accessibilityLabel(label)
    }
}

// MARK: - Fullscreen

struct FullscreenVideo: View {
    let session: CameraSession
    let takePhoto: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var dummy = true

    var body: some View {
        ZStack(alignment: .topLeading) {
            VideoStage(session: session, fullscreen: $dummy, showsFullscreenButton: false, grabs: false)
                .ignoresSafeArea()
            HStack {
                OverlayButton(systemImage: "xmark", label: "Close") { dismiss() }
                Spacer()
                OverlayButton(systemImage: "camera.fill", label: "Take photo", action: takePhoto)
            }
            .padding()
        }
        .background(.black)
        .statusBarHidden()
        .persistentSystemOverlays(.hidden)
    }
}

// MARK: - Notices

extension View {
    func noticeToast(session: CameraSession) -> some View {
        modifier(NoticeToast(session: session))
    }
}

struct NoticeToast: ViewModifier {
    let session: CameraSession

    func body(content: Content) -> some View {
        content.overlay(alignment: .bottom) {
            if let n = session.notice {
                Label(n.text, systemImage: n.isError ? "exclamationmark.circle.fill" : "checkmark.circle.fill")
                    .font(.subheadline.weight(.medium))
                    .padding(.horizontal, 16).padding(.vertical, 12)
                    .background(.ultraThinMaterial, in: .capsule)
                    .padding(.bottom, 24)
                    .padding(.horizontal, 24)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                    .task(id: n.id) {
                        try? await Task.sleep(for: .seconds(2.5))
                        if session.notice?.id == n.id { session.notice = nil }
                    }
                    .onTapGesture { session.notice = nil }
            }
        }
        .animation(.spring(duration: 0.35), value: session.notice)
    }
}

enum Fmt {
    static func clock(_ ms: Double) -> String {
        Date(timeIntervalSince1970: ms / 1000).formatted(date: .omitted, time: .standard)
    }

    static func time(_ ms: UInt64) -> String {
        Date(timeIntervalSince1970: Double(ms) / 1000).formatted(date: .omitted, time: .shortened)
    }

    static func duration(_ ms: UInt64) -> String {
        let s = Int(ms / 1000)
        return s < 60 ? "\(max(1, s))s" : "\(s / 60)m \(s % 60)s"
    }

    static func latency(_ ms: Double) -> String {
        ms >= 1000 ? String(format: "%.1fs", ms / 1000) : "\(Int(ms.rounded())) ms"
    }

    static func latencyColor(_ ms: Double) -> Color {
        if ms >= 350 { return .orange }
        if ms >= 150 { return .yellow }
        return .white.opacity(0.85)
    }

    static func stats(_ s: StreamStats) -> String {
        var parts: [String] = []
        if let h = s.height { parts.append("\(h)p") }
        parts.append("\(Int(s.fps.rounded())) fps")
        parts.append(s.kbps >= 1000 ? String(format: "%.1f Mbps", s.kbps / 1000) : "\(Int(s.kbps)) kbps")
        if let ms = s.latencyMs { parts.append(latency(ms)) }
        parts.append("end-to-end encrypted")
        return parts.joined(separator: " · ")
    }
}
