import SwiftUI
import WhiteboxKit

/// Cameras on this iPhone. With one camera the app opens straight past this.
struct HomeView: View {
    @Environment(AppModel.self) private var model
    @State private var settingUp = false
    @State private var scanning = false
    @State private var pasting = false
    @State private var showPhotos = false
    @State private var showSettings = false
    @State private var showFeedback = false
    @State private var renaming: PairedCamera?
    @State private var removing: PairedCamera?
    /// Every camera live at once, instead of the list.
    @AppStorage("homeGrid") private var grid = false

    var body: some View {
        Group {
            if grid {
                CameraGrid(renaming: $renaming, removing: $removing)
            } else {
                cameraList
            }
        }
        .navigationTitle("Cameras")
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                HStack(spacing: 12) {
                    Button { showSettings = true } label: { Image(systemName: "gearshape") }
                        .accessibilityLabel("Settings")
                    Button { showFeedback = true } label: { Image(systemName: "ladybug") }
                        .accessibilityLabel("Send Feedback")
                }
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button { withAnimation { grid.toggle() } } label: {
                    Image(systemName: grid ? "list.bullet" : "square.grid.2x2")
                }
                .accessibilityLabel(grid ? "Show as List" : "Show All Live")
                Button { showPhotos = true } label: { Image(systemName: "photo.on.rectangle") }
                    .accessibilityLabel("Photos")
                Menu {
                    Button { settingUp = true } label: { Label("Set Up a Camera", systemImage: "plus.viewfinder") }
                    Button { scanning = true } label: { Label("Scan Invite", systemImage: "qrcode.viewfinder") }
                    Button { pasting = true } label: { Label("Paste Invite", systemImage: "doc.on.clipboard") }
                } label: {
                    Image(systemName: "plus")
                }
                .accessibilityLabel("Add camera")
            }
        }
        .sheet(isPresented: $settingUp) { SetupView() }
        .sheet(isPresented: $scanning) { ScanSheet() }
        .sheet(isPresented: $pasting) { PasteLinkSheet() }
        .sheet(isPresented: $showPhotos) { PhotosView() }
        .sheet(isPresented: $showSettings) { SettingsView() }
        .sheet(isPresented: $showFeedback) { FeedbackView() }
        .cameraManagement(renaming: $renaming, removing: $removing)
    }

    private var cameraList: some View {
        List {
            ForEach(model.cameras) { cam in
                if let s = model.session(cam.id) {
                    NavigationLink(value: cam.id) { CameraRow(session: s) }
                        .swipeActions {
                            Button("Remove", role: .destructive) { removing = cam }
                            if cam.role == .owner {
                                Button("Rename") { renaming = cam }.tint(.blue)
                            }
                        }
                        .contextMenu { CameraMenu(camera: cam, renaming: $renaming, removing: $removing) }
                }
            }
        }
        .listStyle(.insetGrouped)
    }
}

/// Rename / remove, for a camera's context menu.
struct CameraMenu: View {
    let camera: PairedCamera
    @Binding var renaming: PairedCamera?
    @Binding var removing: PairedCamera?

    var body: some View {
        if camera.role == .owner {
            Button { renaming = camera } label: { Label("Rename", systemImage: "pencil") }
        }
        Button(role: .destructive) { removing = camera } label: { Label("Remove Camera", systemImage: "trash") }
    }
}

/// The camera's newest picture (last live frame or recording thumbnail),
/// asked for again every minute while showing.
struct LatestPicture: View {
    let session: CameraSession

    var body: some View {
        ZStack {
            Rectangle().fill(.quaternary)
            if let p = session.latestPicture {
                Image(uiImage: p.image).resizable().scaledToFill()
                    .transition(.opacity)
            } else {
                Image("Logo").resizable().scaledToFit().frame(height: 22).foregroundStyle(.secondary)
            }
        }
        .animation(.easeOut(duration: 0.2), value: session.latestPicture?.at)
        .task(id: session.thumbnailsReady) {
            while session.thumbnailsReady, !Task.isCancelled {
                session.wantLatestThumb()
                try? await Task.sleep(for: .seconds(5))
                guard !Task.isCancelled, session.thumbnailsReady else { break }
                if session.latestPicture != nil {
                    try? await Task.sleep(for: .seconds(55))
                }
            }
        }
        .accessibilityHidden(true)
    }
}

struct CameraRow: View {
    let session: CameraSession

    var body: some View {
        HStack(spacing: 14) {
            LatestPicture(session: session)
                .frame(width: 112, height: 63)
                .clipShape(.rect(cornerRadius: 8))
            VStack(alignment: .leading, spacing: 3) {
                Text(session.name).font(.headline)
                HStack(spacing: 6) {
                    Circle().fill(session.dotColor).frame(width: 7, height: 7)
                    Text(session.statusText).font(.subheadline).foregroundStyle(.secondary)
                }
                if let at = session.latestPicture?.at {
                    TimelineView(.periodic(from: .now, by: 30)) { _ in
                        Text(at, format: .relative(presentation: .named))
                            .font(.caption)
                            .foregroundStyle(.tertiary)
                    }
                }
            }
            Spacer()
            if !session.pendingJoins.isEmpty {
                Label("\(session.pendingJoins.count)", systemImage: "person.badge.clock")
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 8).padding(.vertical, 4)
                    .background(.orange.opacity(0.2), in: .capsule)
                    .foregroundStyle(.orange)
                    .accessibilityLabel("\(session.pendingJoins.count) waiting for approval")
            }
        }
        .padding(.vertical, 4)
    }
}

extension CameraSession {
    var dotColor: Color {
        switch online {
        case true?:
            if state?.privacy == true { .secondary }
            else { motion ? .orange : .green }
        case false?: .red
        case nil: .gray
        }
    }

    var statusText: String {
        switch online {
        case true?:
            if state?.privacy == true { "Privacy Mode" }
            else { motion ? "Motion now" : "Online" }
        case false?: "Offline"
        case nil: "Connecting…"
        }
    }
}
