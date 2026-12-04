import CoreImage.CIFilterBuiltins
import SwiftUI
import WhiteboxKit

/// Who can see this camera. Owners invite, approve (with Face ID) and remove.
struct DevicesView: View {
    let session: CameraSession
    var embedded: Bool = false
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var devices: [DeviceSummary] = []
    @State private var you = ""
    @State private var loading = true
    @State private var error: String?
    @State private var inviting = false
    @State private var confirmRemove: DeviceSummary?
    @State private var busy: String?
    @State private var done = 0

    var body: some View {
        if embedded {
            content
        } else {
            NavigationStack { content }
        }
    }

    private var content: some View {
        List {
            if session.isOwner, !session.pendingJoins.isEmpty {
                Section {
                    ForEach(session.pendingJoins) { r in pendingRow(r) }
                } header: {
                    Text("Waiting for approval")
                } footer: {
                    Text("Approve only if the code matches the one on the other iPhone.")
                }
            }
            Section {
                if loading && devices.isEmpty {
                    HStack { Spacer(); ProgressView(); Spacer() }
                }
                ForEach(devices) { d in deviceRow(d) }
            } header: {
                Text("Paired devices")
            } footer: {
                if let error { Text(error).foregroundStyle(.red) }
            }
            Section {
                Label("Video, audio, photos and controls are encrypted between the camera and each device above. The relay server can't see them.", systemImage: "lock.shield")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
        .navigationTitle("Devices")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if !embedded {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
            if session.isOwner {
                ToolbarItem(placement: embedded ? .topBarTrailing : .topBarLeading) {
                    Button { inviting = true } label: { Label("Add iPhone", systemImage: "plus") }
                        .disabled(!session.controlReady)
                }
            }
        }
        .task { await load() }
        .refreshable { await load() }
        .sheet(isPresented: $inviting) { InviteView(session: session) }
        .confirmationDialog("Remove \(confirmRemove?.name ?? "")?", isPresented: Binding(get: { confirmRemove != nil }, set: { if !$0 { confirmRemove = nil } }), titleVisibility: .visible) {
            Button(confirmRemove?.id == you ? "Remove This iPhone" : "Remove", role: .destructive) {
                if let d = confirmRemove { Task { await remove(d) } }
            }
        } message: {
            Text(confirmRemove?.id == you ? "This iPhone will no longer be able to see the camera." : "It will be disconnected and can't connect again unless invited.")
        }
        .sensoryFeedback(.success, trigger: done)
    }

    private func pendingRow(_ r: PendingJoin) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Image(systemName: "iphone.gen3").font(.title2).foregroundStyle(.tint)
                VStack(alignment: .leading) {
                    Text(r.device.name).font(.headline)
                    Text(r.device.model).font(.caption).foregroundStyle(.secondary)
                }
            }
            HStack {
                Text("Code").foregroundStyle(.secondary)
                Spacer()
                Text(Trust.formatSafety(r.safety)).font(.title3.monospaced().weight(.semibold))
            }
            HStack(spacing: 12) {
                Button("Decline", role: .destructive) { Task { await decide(r, approve: false) } }
                    .buttonStyle(.bordered)
                Button("Approve") { Task { await decide(r, approve: true) } }
                    .buttonStyle(.borderedProminent)
            }
            .disabled(busy != nil || !session.controlReady)
            .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .padding(.vertical, 4)
    }

    private func deviceRow(_ d: DeviceSummary) -> some View {
        HStack(spacing: 12) {
            Image(systemName: d.model.hasPrefix("iPad") ? "ipad" : (d.model.hasPrefix("iPhone") ? "iphone.gen3" : "desktopcomputer"))
                .foregroundStyle(.secondary)
                .frame(width: 26)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(d.name)
                    if d.id == you {
                        Text("This iPhone").font(.caption2.weight(.semibold)).foregroundStyle(.tint)
                    }
                }
                Text("Added \(Date(timeIntervalSince1970: Double(d.addedMs) / 1000).formatted(date: .abbreviated, time: .omitted))")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            Text(d.role == .owner ? "Owner" : "Member")
                .font(.caption.weight(.medium))
                .padding(.horizontal, 8).padding(.vertical, 3)
                .background(d.role == .owner ? AnyShapeStyle(.tint.opacity(0.2)) : AnyShapeStyle(.white.opacity(0.08)), in: .capsule)
        }
        .swipeActions {
            if session.isOwner || d.id == you {
                Button("Remove", role: .destructive) { confirmRemove = d }
            }
        }
    }

    private func load() async {
        loading = true
        defer { loading = false }
        do {
            let r = try await session.listDevices()
            devices = r.devices
            you = r.you
            error = nil
        } catch {
            self.error = session.controlReady ? error.localizedDescription : "Connect to the camera to manage devices."
        }
    }

    private func decide(_ r: PendingJoin, approve: Bool) async {
        guard await AppLock.authenticate(approve ? "Approve \(r.device.name)" : "Decline \(r.device.name)") else { return }
        busy = r.requestID
        defer { busy = nil }
        do {
            if approve { try await session.approve(r, asOwner: false) } else { try await session.deny(r) }
            done += 1
            await load()
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func remove(_ d: DeviceSummary) async {
        guard await AppLock.authenticate("Remove \(d.name)") else { return }
        do {
            try await session.revoke(d.id)
            done += 1
            if d.id == you {
                model.forget(session.id)
                dismiss()
            } else {
                await load()
            }
        } catch {
            self.error = error.localizedDescription
        }
    }
}

/// A one-time invite (10 minutes) as a QR code and a link to share.
struct InviteView: View {
    let session: CameraSession
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var link: WhiteboxLink?
    @State private var expires: Date?
    @State private var error: String?

    var body: some View {
        NavigationStack {
            VStack(spacing: 20) {
                if let link, let expires {
                    Text("On the other iPhone, open Whitebox and scan this code.")
                        .multilineTextAlignment(.center)
                        .foregroundStyle(.secondary)
                    QRCode(text: link.url.absoluteString)
                        .frame(width: 240, height: 240)
                        .padding(16)
                        .background(.white, in: .rect(cornerRadius: 20))
                    TimelineView(.periodic(from: .now, by: 1)) { ctx in
                        let left = max(0, Int(expires.timeIntervalSince(ctx.date)))
                        Text(left > 0 ? "Expires in \(left / 60):\(String(format: "%02d", left % 60))" : "Expired")
                            .font(.footnote.monospacedDigit())
                            .foregroundStyle(left > 0 ? Color.secondary : Color.red)
                    }
                    ShareLink(item: link.url, subject: Text("Join \(link.name)"), message: Text("Open this on your iPhone to join \(link.name) in Whitebox.")) {
                        Label("Share Link", systemImage: "square.and.arrow.up")
                    }
                    .buttonStyle(.bordered)
                    Text("You'll be asked to approve it here, after checking a code shown on both phones. Invites work once.")
                        .font(.footnote)
                        .foregroundStyle(.tertiary)
                        .multilineTextAlignment(.center)
                } else if let error {
                    ContentUnavailableView("Couldn't create an invite", systemImage: "exclamationmark.triangle", description: Text(error))
                } else {
                    ProgressView()
                }
            }
            .padding(24)
            .navigationTitle("Add iPhone")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .task { await create() }
        }
    }

    private func create() async {
        do {
            let inv = try await session.createInvite()
            let cam = session.paired.camera
            guard let sig = Data(base64URL: cam.sigPub), let kem = Data(base64URL: cam.kemPub) else { return }
            link = WhiteboxLink(kind: .join, server: session.paired.server, hubID: cam.hubID, name: cam.name, sigPub: sig, kemPub: kem, secret: inv.secret, invitedBy: model.deviceName)
            // The camera's clock may differ from ours: count down from now.
            expires = Date().addingTimeInterval(10 * 60)
        } catch {
            self.error = error.localizedDescription
        }
    }
}

struct QRCode: View {
    let text: String
    var correction = "M"

    var body: some View {
        if let image = Self.render(text, correction: correction) {
            Image(uiImage: image)
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .accessibilityLabel("Invite QR code")
        }
    }

    private static let ciContext = CIContext(options: [.cacheIntermediates: false])

    static func render(_ text: String, correction: String = "M") -> UIImage? {
        let f = CIFilter.qrCodeGenerator()
        f.message = Data(text.utf8)
        f.correctionLevel = correction
        guard let out = f.outputImage?.transformed(by: CGAffineTransform(scaleX: 10, y: 10)),
              let cg = Self.ciContext.createCGImage(out, from: out.extent) else { return nil }
        return UIImage(cgImage: cg)
    }
}
