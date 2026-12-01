import SwiftUI
import UIKit
import WhiteboxKit

/// Set up a camera: Wi-Fi details, then a code to hold up to its lens.
struct SetupView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var ssid = ""
    @State private var password = ""
    @State private var reveal = false
    @State private var skipWifi = false
    @State private var server = SetupFlow.defaultServer.absoluteString
    @State private var flow: SetupFlow?
    @State private var error: String?

    private var wifiValid: Bool {
        skipWifi || (!ssid.isEmpty && ssid.utf8.count <= 32 && (password.isEmpty || (8...63).contains(password.utf8.count)))
    }

    var body: some View {
        NavigationStack {
            Group {
                if let flow {
                    SetupCodeView(flow: flow) { camera in
                        dismiss()
                        model.add(camera)
                    }
                } else {
                    form
                }
            }
            .navigationTitle("Set Up Camera")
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
        .interactiveDismissDisabled(flow != nil)
        .onDisappear { flow?.stop() }
    }

    private var form: some View {
        Form {
            Section {
                Toggle("Camera is already on Wi-Fi", isOn: $skipWifi.animation())
                if !skipWifi {
                    TextField("Network name", text: $ssid)
                        .textContentType(.none)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    HStack {
                        Group {
                            if reveal {
                                TextField("Password", text: $password)
                            } else {
                                SecureField("Password", text: $password)
                            }
                        }
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        Button { reveal.toggle() } label: { Image(systemName: reveal ? "eye.slash" : "eye") }
                            .buttonStyle(.plain)
                            .foregroundStyle(.secondary)
                            .accessibilityLabel(reveal ? "Hide password" : "Show password")
                    }
                }
            } header: {
                Text("Wi-Fi")
            } footer: {
                Text(skipWifi ? "The camera keeps its current network." : "A 2.4 GHz network. The details go only to the camera, inside the code it reads.")
            }
            Section {
                TextField("Server", text: $server)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .font(.callout.monospaced())
            } header: {
                Text("Advanced")
            } footer: {
                Text("The relay your camera is set up with. It can't see your video.")
            }
            if let error {
                Section { Text(error).foregroundStyle(.red) }
            }
            Section {
                Button {
                    start()
                } label: {
                    Text("Show Setup Code").frame(maxWidth: .infinity)
                }
                .disabled(!wifiValid)
            }
        }
    }

    private func start() {
        guard let keys = model.keys, let url = URL(string: server.trimmingCharacters(in: .whitespaces)), url.scheme == "https" else {
            error = "The server must be an https:// address."
            return
        }
        do {
            let f = try SetupFlow(keys: keys, name: model.deviceName, model: AppModel.model, wifi: skipWifi ? nil : (ssid, password), server: url)
            flow = f
            f.start()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

struct SetupCodeView: View {
    let flow: SetupFlow
    let onPaired: (PairedCamera) -> Void
    @State private var savedBrightness: CGFloat?

    var body: some View {
        VStack(spacing: 22) {
            switch flow.phase {
            case .showing:
                QRCode(text: flow.text)
                    .padding(18)
                    .background(.white, in: .rect(cornerRadius: 24))
                    .frame(maxWidth: 330)
                    .accessibilityLabel("Setup code for the camera")
                VStack(alignment: .leading, spacing: 12) {
                    step(1, "Hold the camera's button for 5 seconds until it beeps. A new camera is already listening.")
                    step(2, "Hold this screen 20–30 cm (8–12 in) in front of the lens.")
                    step(3, "Wait for the chime. The camera joins Wi-Fi and may restart.")
                }
                .padding(.horizontal, 8)
                HStack(spacing: 8) {
                    ProgressView()
                    Text(flow.cameraReadIt ? "The camera read the code. Finishing…" : "Waiting for the camera…")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            case .paired(let camera):
                Spacer()
                Image(systemName: "checkmark.circle.fill").font(.system(size: 60)).foregroundStyle(.green)
                Text("\(camera.camera.name) is yours").font(.title2.bold())
                Text("Only iPhones you approve can see it.").foregroundStyle(.secondary)
                Button {
                    onPaired(camera)
                } label: {
                    Text("Open Live View").frame(maxWidth: .infinity).padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                Spacer()
            case .failed(let message):
                Spacer()
                ContentUnavailableView("Setup didn't finish", systemImage: "exclamationmark.triangle", description: Text(message))
                Spacer()
            }
        }
        .padding(24)
        .frame(maxHeight: .infinity, alignment: .top)
        .sensoryFeedback(.success, trigger: flow.phase)
        .onAppear {
            // A bright, awake screen reads best through a camera lens.
            UIApplication.shared.isIdleTimerDisabled = true
            if let screen = (UIApplication.shared.connectedScenes.first as? UIWindowScene)?.screen {
                savedBrightness = screen.brightness
                screen.brightness = 1
            }
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
            if let b = savedBrightness, let screen = (UIApplication.shared.connectedScenes.first as? UIWindowScene)?.screen {
                screen.brightness = b
            }
        }
    }

    private func step(_ n: Int, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("\(n)")
                .font(.footnote.bold())
                .frame(width: 22, height: 22)
                .background(.tint.opacity(0.25), in: .circle)
            Text(text).font(.subheadline)
        }
    }
}
