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
    @State private var renaming: PairedCamera?
    @State private var removing: PairedCamera?

    var body: some View {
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
                        .contextMenu {
                            if cam.role == .owner {
                                Button { renaming = cam } label: { Label("Rename", systemImage: "pencil") }
                            }
                            Button(role: .destructive) { removing = cam } label: { Label("Remove Camera", systemImage: "trash") }
                        }
                }
            }
        }
        .listStyle(.insetGrouped)
        .navigationTitle("Cameras")
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                Button { showSettings = true } label: { Image(systemName: "gearshape") }
                    .accessibilityLabel("Settings")
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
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
        .cameraManagement(renaming: $renaming, removing: $removing)
    }
}

struct CameraRow: View {
    let session: CameraSession

    var body: some View {
        HStack(spacing: 14) {
            ZStack {
                RoundedRectangle(cornerRadius: 10).fill(.quaternary).frame(width: 44, height: 44)
                Image("Logo").resizable().scaledToFit().frame(height: 22).foregroundStyle(.primary)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text(session.name).font(.headline)
                HStack(spacing: 6) {
                    Circle().fill(dotColor).frame(width: 7, height: 7)
                    Text(statusText).font(.subheadline).foregroundStyle(.secondary)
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

    private var dotColor: Color {
        switch session.online {
        case true?:
            if session.state?.privacy == true { .secondary }
            else { session.motion ? .orange : .green }
        case false?: .red
        case nil: .gray
        }
    }

    private var statusText: String {
        switch session.online {
        case true?:
            if session.state?.privacy == true { "Privacy Mode" }
            else { session.motion ? "Motion now" : "Online" }
        case false?: "Offline"
        case nil: "Connecting…"
        }
    }
}
