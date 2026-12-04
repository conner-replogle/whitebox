import SwiftUI
import WhiteboxKit

/// Developer mode: SSH into the camera as root with a password you choose.
/// Owner only, and every change asks for Face ID first. Off, root has no
/// password and the camera's SSH server is stopped.
struct DeveloperModeView: View {
    let session: CameraSession
    @Environment(\.dismiss) private var dismiss
    @State private var password = ""
    @State private var confirm = ""
    @State private var busy = false
    @State private var error: String?
    @State private var done = 0

    private var on: Bool { session.state?.devMode == true }

    private var problem: String? {
        if password.isEmpty { return nil }
        if !DevMode.passwordLength.contains(password.count) {
            return "Use \(DevMode.passwordLength.lowerBound) to \(DevMode.passwordLength.upperBound) characters."
        }
        if password.contains(":") || password.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) {
            return "The password can't contain “:”."
        }
        if !confirm.isEmpty, confirm != password { return "The passwords don't match." }
        return nil
    }

    private var canSet: Bool { !password.isEmpty && problem == nil && confirm == password && !busy && session.controlReady }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("SSH", value: on ? "On" : "Off")
                    if on, let address = session.state?.sshAddress {
                        LabeledContent("Connect with") {
                            Text("ssh root@\(address)").font(.footnote.monospaced()).textSelection(.enabled)
                        }
                    }
                } footer: {
                    Text("For working on the camera itself. Anyone on the camera's network who knows the password can sign in as root and change anything, so turn it off when you're done.")
                }

                Section {
                    SecureField("Password", text: $password).textContentType(.newPassword)
                    SecureField("Confirm password", text: $confirm).textContentType(.newPassword)
                    Button(on ? "Change Password" : "Turn On") { Task { await set(true) } }
                        .disabled(!canSet)
                } header: {
                    Text(on ? "New root password" : "Root password")
                } footer: {
                    if let problem { Text(problem).foregroundStyle(.red) } else {
                        Text("\(DevMode.passwordLength.lowerBound) or more characters.")
                    }
                }

                if on {
                    Section {
                        Button("Turn Off", role: .destructive) { Task { await set(false) } }
                            .disabled(busy || !session.controlReady)
                    } footer: {
                        Text("Clears the password and stops SSH on the camera.")
                    }
                }

                if let error {
                    Section { Text(error).foregroundStyle(.red) }
                }
            }
            .navigationTitle("Developer Mode")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
                if busy { ToolbarItem(placement: .principal) { ProgressView() } }
            }
            .sensoryFeedback(.success, trigger: done)
        }
    }

    private func set(_ turnOn: Bool) async {
        let reason = turnOn ? (on ? "Change the camera's root password" : "Turn on developer mode") : "Turn off developer mode"
        guard await AppLock.authenticate(reason) else { return }
        busy = true
        error = nil
        defer { busy = false }
        do {
            try await session.setDevMode(turnOn, password: turnOn ? password : nil)
            password = ""
            confirm = ""
            done += 1
        } catch {
            self.error = error.localizedDescription
        }
    }
}
