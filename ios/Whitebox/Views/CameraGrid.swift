import SwiftUI
import WhiteboxKit

/// Every camera live at once, muted. Tap one to open it. A tile streams only
/// while it is on screen; until its video comes, it shows the newest picture.
struct CameraGrid: View {
    @Environment(AppModel.self) private var model
    @Binding var renaming: PairedCamera?
    @Binding var removing: PairedCamera?

    var body: some View {
        GeometryReader { geo in
            ScrollView {
                LazyVGrid(columns: columns(width: geo.size.width), spacing: 8) {
                    ForEach(model.cameras) { cam in
                        if let s = model.session(cam.id) {
                            Button { model.path.append(cam.id) } label: { CameraTile(session: s) }
                                .buttonStyle(.plain)
                                .contextMenu { CameraMenu(camera: cam, renaming: $renaming, removing: $removing) }
                        }
                    }
                }
                .padding(8)
            }
        }
        .background(Color.black)
    }

    /// One column for a single camera; otherwise as many ~300 pt columns as
    /// fit, at least two.
    private func columns(width: CGFloat) -> [GridItem] {
        let n = model.cameras.count <= 1 ? 1 : max(2, Int(width / 300))
        return Array(repeating: GridItem(.flexible(), spacing: 8), count: n)
    }
}

struct CameraTile: View {
    let session: CameraSession

    private var showsVideo: Bool {
        session.status == .live && session.mode == .live && session.state?.privacy != true
    }

    var body: some View {
        ZStack {
            LatestPicture(session: session)
            VideoView(track: session.liveTrack, fill: true)
                .opacity(showsVideo ? 1 : 0)
            if session.state?.privacy == true {
                Image(systemName: "eye.slash.fill")
                    .font(.title3)
                    .padding(10)
                    .background(.black.opacity(0.5), in: .circle)
            } else if session.online == false {
                Image(systemName: "wifi.slash")
                    .font(.title3)
                    .padding(10)
                    .background(.black.opacity(0.5), in: .circle)
            } else if !showsVideo {
                ProgressView().tint(.white)
            }
            VStack {
                HStack {
                    Spacer()
                    if session.motion {
                        Image(systemName: "figure.walk.motion")
                            .font(.caption.weight(.semibold))
                            .padding(5)
                            .background(.orange.opacity(0.9), in: .circle)
                            .foregroundStyle(.black)
                            .transition(.scale.combined(with: .opacity))
                    }
                }
                Spacer()
                HStack(spacing: 5) {
                    Circle().fill(session.dotColor).frame(width: 6, height: 6)
                    Text(session.name)
                        .font(.caption.weight(.semibold))
                        .lineLimit(1)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 7).padding(.vertical, 4)
                .background(.black.opacity(0.5), in: .capsule)
            }
            .padding(6)
        }
        .foregroundStyle(.white)
        .aspectRatio(16 / 9, contentMode: .fit)
        .clipShape(.rect(cornerRadius: 10))
        .contentShape(.rect(cornerRadius: 10))
        .animation(.easeInOut(duration: 0.25), value: showsVideo)
        .animation(.spring(duration: 0.3), value: session.motion)
        .onAppear { session.setWantsStream(true, by: .grid) }
        .onDisappear { session.setWantsStream(false, by: .grid) }
        .task(id: showsVideo) {
            guard showsVideo else { return }
            try? await Task.sleep(for: .seconds(1))
            while !Task.isCancelled {
                await session.keepLastFrame()
                try? await Task.sleep(for: .seconds(10))
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(session.name)
        .accessibilityValue(session.statusText)
        .accessibilityAddTraits(.isButton)
    }
}
