import AVFoundation
import SwiftUI
import WhiteboxKit

/// First run: name the phone, then set up a camera (show it a code) or join
/// one with an owner's invite.
struct OnboardingView: View {
    @Environment(AppModel.self) private var model
    @State private var settingUp = false
    @State private var scanning = false
    @State private var pasting = false

    var body: some View {
        @Bindable var model = model
        VStack(spacing: 0) {
            Spacer()
            Image("Logo")
                .resizable()
                .scaledToFit()
                .frame(height: 72)
                .foregroundStyle(.white)
                .padding(.bottom, 22)
                .accessibilityHidden(true)
            Text("Whitebox")
                .font(.largeTitle.bold())
            Text("Your camera, end-to-end encrypted. Only iPhones you approve can watch it or control it.")
                .font(.body)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 32)
                .padding(.top, 8)
            Spacer()
            VStack(alignment: .leading, spacing: 6) {
                Text("This iPhone's name")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                TextField("iPhone", text: $model.deviceName)
                    .textContentType(.name)
                    .submitLabel(.done)
                    .padding(12)
                    .background(.quaternary, in: .rect(cornerRadius: 12))
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 20)
            AddCameraButtons(settingUp: $settingUp, scanning: $scanning, pasting: $pasting)
                .padding(.horizontal, 24)
            Text("Already have a camera set up by someone else? Ask its owner for an invite.")
                .font(.footnote)
                .foregroundStyle(.tertiary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 32)
                .padding(.vertical, 20)
        }
        .sheet(isPresented: $settingUp) { SetupView() }
        .sheet(isPresented: $scanning) { ScanSheet() }
        .sheet(isPresented: $pasting) { PasteLinkSheet() }
    }
}

struct AddCameraButtons: View {
    @Binding var settingUp: Bool
    @Binding var scanning: Bool
    @Binding var pasting: Bool

    var body: some View {
        VStack(spacing: 10) {
            Button {
                settingUp = true
            } label: {
                Label("Set Up a Camera", systemImage: "plus.viewfinder")
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            HStack(spacing: 10) {
                Button {
                    scanning = true
                } label: {
                    Label("Scan Invite", systemImage: "qrcode.viewfinder").frame(maxWidth: .infinity)
                }
                Button {
                    pasting = true
                } label: {
                    Label("Paste Invite", systemImage: "doc.on.clipboard").frame(maxWidth: .infinity)
                }
            }
            .buttonStyle(.bordered)
            .controlSize(.large)
        }
    }
}

struct ScanSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var invalid = false

    var body: some View {
        NavigationStack {
            ZStack {
                QRScanner { text in
                    if let link = WhiteboxLink(string: text) {
                        dismiss()
                        model.pendingLink = link
                    } else {
                        invalid = true
                    }
                }
                .ignoresSafeArea()
                RoundedRectangle(cornerRadius: 28)
                    .strokeBorder(.white.opacity(0.85), lineWidth: 3)
                    .frame(width: 250, height: 250)
                    .accessibilityHidden(true)
                VStack {
                    Spacer()
                    Text(invalid ? "That isn't a Whitebox invite." : "Point at the invite on the owner's iPhone")
                        .font(.callout.weight(.medium))
                        .padding(.horizontal, 16)
                        .padding(.vertical, 10)
                        .background(.ultraThinMaterial, in: .capsule)
                        .padding(.bottom, 40)
                }
            }
            .navigationTitle("Scan Invite")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
        }
        .sensoryFeedback(.error, trigger: invalid)
    }
}

struct PasteLinkSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var text = ""

    private var link: WhiteboxLink? { WhiteboxLink(string: text) }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("whitebox://…", text: $text, axis: .vertical)
                        .font(.footnote.monospaced())
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .lineLimit(3...8)
                } footer: {
                    Text(text.isEmpty || link != nil ? "The whitebox://join link the owner shared." : "That isn't a valid Whitebox invite.")
                }
            }
            .navigationTitle("Paste Invite")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Continue") {
                        dismiss()
                        model.pendingLink = link
                    }
                    .disabled(link == nil)
                }
            }
            .onAppear {
                if let s = UIPasteboard.general.string, WhiteboxLink(string: s) != nil { text = s }
            }
        }
        .presentationDetents([.medium])
    }
}

/// Asks to join the camera an invite names, and waits for an owner.
struct PairingSheet: View {
    let link: WhiteboxLink
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var flow: PairingFlow?

    var body: some View {
        NavigationStack {
            VStack(spacing: 24) {
                Spacer()
                content
                Spacer()
            }
            .padding(24)
            .frame(maxWidth: .infinity)
            .navigationTitle("Join Camera")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        flow?.stop()
                        dismiss()
                    }
                }
            }
        }
        .interactiveDismissDisabled()
        .task {
            guard flow == nil, let keys = model.keys, let device = model.deviceInfo else { return }
            let f = PairingFlow(link: link, keys: keys, device: device)
            flow = f
            f.start()
        }
        .onDisappear { flow?.stop() }
        .sensoryFeedback(.success, trigger: isPaired)
    }

    private var isPaired: Bool {
        if case .paired = flow?.phase { true } else { false }
    }

    @ViewBuilder private var content: some View {
        switch flow?.phase ?? .connecting {
        case .connecting, .waiting:
            ProgressView().controlSize(.large)
            Text("Asking \(link.name)…")
                .font(.headline)
        case .approval(let safety):
            Image(systemName: "person.badge.clock")
                .font(.system(size: 44))
                .foregroundStyle(.tint)
            VStack(spacing: 8) {
                Text("Waiting for approval")
                    .font(.title2.bold())
                Text("\(link.invitedBy ?? "The owner") needs to approve this iPhone. Check that this code matches the one on their screen.")
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            SafetyCode(code: safety)
            if safety != flow?.localSafety {
                Label("This code doesn't match what this iPhone expects. Cancel.", systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.red)
            }
        case .paired(let camera):
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 56))
                .foregroundStyle(.green)
            Text(camera.role == .owner ? "You own \(camera.camera.name)" : "Joined \(camera.camera.name)")
                .font(.title2.bold())
            Text("Video, photos and controls are encrypted between the camera and this iPhone.")
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            Button {
                dismiss()
                model.add(camera)
            } label: {
                Text("Open Live View").frame(maxWidth: .infinity).padding(.vertical, 6)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
        case .failed(let message):
            Image(systemName: "xmark.octagon.fill")
                .font(.system(size: 48))
                .foregroundStyle(.red)
            Text("Couldn't join")
                .font(.title2.bold())
            Text(message)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            Button("Close") { dismiss() }
                .buttonStyle(.bordered)
        }
    }
}

struct SafetyCode: View {
    let code: String

    var body: some View {
        Text(Trust.formatSafety(code))
            .font(.system(size: 40, weight: .semibold, design: .monospaced))
            .padding(.horizontal, 24)
            .padding(.vertical, 14)
            .background(.quaternary, in: .rect(cornerRadius: 16))
            .accessibilityLabel("Safety code \(code.map(String.init).joined(separator: " "))")
    }
}

/// QR scanning with AVFoundation (works on every iPhone; shows a message in
/// the simulator, which has no camera).
struct QRScanner: UIViewControllerRepresentable {
    let onCode: (String) -> Void

    func makeUIViewController(context: Context) -> ScannerController {
        let c = ScannerController()
        c.onCode = onCode
        return c
    }

    func updateUIViewController(_ c: ScannerController, context: Context) {}

    final class ScannerController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
        var onCode: ((String) -> Void)?
        private let session = AVCaptureSession()
        private var last: String?
        /// AVCaptureSession start/stop block; Apple asks for a background queue.
        private static let queue = DispatchQueue(label: "sh.whitebox.scanner")

        nonisolated private struct SessionBox: @unchecked Sendable {
            let session: AVCaptureSession
        }

        override func viewDidLoad() {
            super.viewDidLoad()
            view.backgroundColor = .black
            Task {
                guard await AVCaptureDevice.requestAccess(for: .video) else { return showMessage("Allow camera access in Settings to scan codes.") }
                setup()
            }
        }

        private func setup() {
            guard let device = AVCaptureDevice.default(for: .video), let input = try? AVCaptureDeviceInput(device: device), session.canAddInput(input) else {
                return showMessage("No camera here. Use Paste Link instead.")
            }
            session.addInput(input)
            let out = AVCaptureMetadataOutput()
            guard session.canAddOutput(out) else { return }
            session.addOutput(out)
            out.setMetadataObjectsDelegate(self, queue: .main)
            out.metadataObjectTypes = [.qr]
            let layer = AVCaptureVideoPreviewLayer(session: session)
            layer.videoGravity = .resizeAspectFill
            layer.frame = view.bounds
            view.layer.addSublayer(layer)
            let box = SessionBox(session: session)
            Self.queue.async { box.session.startRunning() }
        }

        override func viewDidLayoutSubviews() {
            super.viewDidLayoutSubviews()
            view.layer.sublayers?.first { $0 is AVCaptureVideoPreviewLayer }?.frame = view.bounds
        }

        override func viewWillDisappear(_ animated: Bool) {
            super.viewWillDisappear(animated)
            let box = SessionBox(session: session)
            Self.queue.async { box.session.stopRunning() }
        }

        private func showMessage(_ text: String) {
            let l = UILabel()
            l.text = text
            l.textColor = .secondaryLabel
            l.numberOfLines = 0
            l.textAlignment = .center
            l.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(l)
            NSLayoutConstraint.activate([
                l.centerXAnchor.constraint(equalTo: view.centerXAnchor),
                l.centerYAnchor.constraint(equalTo: view.centerYAnchor, constant: -160),
                l.widthAnchor.constraint(equalTo: view.widthAnchor, multiplier: 0.8),
            ])
        }

        nonisolated func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection) {
            guard let code = (objects.first as? AVMetadataMachineReadableCodeObject)?.stringValue else { return }
            MainActor.assumeIsolated {
                guard code != last else { return }
                last = code
                onCode?(code)
            }
        }
    }
}
