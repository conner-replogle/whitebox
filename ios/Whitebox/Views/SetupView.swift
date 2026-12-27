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
        skipWifi || SetupCode.Wifi(ssid: ssid, password: password).isValid
    }

    var body: some View {
        NavigationStack {
            Group {
                if let flow {
                    SetupCodeView(flow: flow) { camera, name in
                        dismiss()
                        model.add(camera)
                        if let name { model.session(camera.id)?.renameWhenConnected(name) }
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
                Text(skipWifi ? "The camera keeps its current network." : "A 2.4 GHz network with a password (8–63 characters). The name can't contain \" or \\. The details go only to the camera, inside the code it reads.")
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
        guard let keys = model.keys, let device = model.deviceInfo,
              let url = URL(string: server.trimmingCharacters(in: .whitespaces)), url.scheme == "https" else {
            error = "The server must be an https:// address."
            return
        }
        let f = SetupFlow(keys: keys, device: device, wifi: skipWifi ? nil : .init(ssid: ssid, password: password), server: url)
        flow = f
        f.start()
    }
}

struct SetupCodeView: View {
    let flow: SetupFlow
    /// The camera, and a new name for it (nil: keep the camera's).
    let onPaired: (PairedCamera, String?) -> Void
    @State private var savedBrightness: CGFloat?
    @State private var name = ""
    @FocusState private var naming: Bool

    var body: some View {
        VStack(spacing: 22) {
            switch flow.phase {
            case .showing, .claiming:
                QRCode(text: flow.text, correction: "M")
                    .padding(18)
                    .background(.white, in: .rect(cornerRadius: 24))
                    .frame(maxWidth: 330)
                    .accessibilityLabel("Setup code for the camera")
                Label(wifiNote, systemImage: flow.code.wifi == nil ? "wifi.slash" : "wifi")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 12) {
                    step(1, "Hold the camera's button until it double-beeps (5 seconds), then let go. A new camera is already listening.")
                    step(2, "Hold this screen steady, facing the lens, about 30 cm (1 ft) away.")
                    step(3, "The camera says when it has read the code, then joins Wi-Fi and may restart.")
                }
                .padding(.horizontal, 8)
                HStack(spacing: 8) {
                    ProgressView()
                    Text(status)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if case .showing = flow.phase, let hint = flow.hint {
                    Text(hint)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
            case .paired(let camera):
                Spacer()
                Image(systemName: "checkmark.circle.fill").font(.system(size: 60)).foregroundStyle(.green)
                Text("\(camera.camera.name) is yours").font(.title2.bold())
                Text("Only iPhones you approve can see it.").foregroundStyle(.secondary)
                if camera.role == .owner {
                    TextField("Name", text: $name, prompt: Text(camera.camera.name))
                        .textInputAutocapitalization(.words)
                        .focused($naming)
                        .submitLabel(.done)
                        .padding(12)
                        .background(.quaternary, in: .rect(cornerRadius: 10))
                        .onAppear { if name.isEmpty { name = camera.camera.name } }
                    Text("Name it after where it is, like Front Door. Every iPhone that uses it sees this name.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
                Button {
                    let n = CameraName.clean(name)
                    onPaired(camera, n == camera.camera.name ? nil : n)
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
            // Keep the screen awake. Not full brightness: through the camera a
            // bright screen in a dim room blows out into a white blur.
            UIApplication.shared.isIdleTimerDisabled = true
            if let screen = (UIApplication.shared.connectedScenes.first as? UIWindowScene)?.screen, screen.brightness > 0.6 {
                savedBrightness = screen.brightness
                screen.brightness = 0.6
            }
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
            if let b = savedBrightness, let screen = (UIApplication.shared.connectedScenes.first as? UIWindowScene)?.screen {
                screen.brightness = b
            }
        }
    }

    private var wifiNote: String {
        if let w = flow.code.wifi { return "Includes Wi-Fi: \(w.ssid)" }
        return "No Wi-Fi: only for a camera that is already online"
    }

    private var status: String {
        if case .claiming(let name) = flow.phase { return "\(name) read the code. Finishing…" }
        return "Waiting for the camera…"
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
