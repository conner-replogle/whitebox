import SwiftUI
import WhiteboxKit

struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @Environment(\.dismiss) private var dismiss
    @State private var forgetting: PairedCamera?

    var body: some View {
        @Bindable var model = model
        @Bindable var lock = lock
        NavigationStack {
            Form {
                Section("This iPhone") {
                    LabeledContent("Name") {
                        TextField("iPhone", text: $model.deviceName).multilineTextAlignment(.trailing)
                    }
                    LabeledContent("Keys", value: model.hardwareBacked ? "Secure Enclave" : "Keychain (no Secure Enclave)")
                    if let id = model.keys?.id {
                        LabeledContent("Device ID") {
                            Text(id).font(.caption.monospaced()).textSelection(.enabled)
                        }
                    }
                }
                Section {
                    Toggle("Require Face ID", isOn: $lock.enabled)
                } footer: {
                    Text("Ask for Face ID or your passcode when Whitebox opens.")
                }
                Section("Cameras") {
                    ForEach(model.cameras) { c in
                        LabeledContent(c.camera.name, value: c.role == .owner ? "Owner" : "Member")
                            .swipeActions {
                                Button("Forget", role: .destructive) { forgetting = c }
                            }
                    }
                }
                Section("Privacy") {
                    Label("Only iPhones you approve can watch, play recordings or control a camera.", systemImage: "person.badge.shield.checkmark")
                    Label("Video, audio, photos and controls are end-to-end encrypted. The relay only forwards sealed messages.", systemImage: "lock.shield")
                    Label("This iPhone's keys never leave it and are not backed up.", systemImage: "key")
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .confirmationDialog("Forget \(forgetting?.camera.name ?? "")?", isPresented: Binding(get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }), titleVisibility: .visible) {
                Button("Forget Camera", role: .destructive) {
                    if let c = forgetting { model.forget(c.id) }
                }
            } message: {
                Text("This only removes it from this iPhone. To stop this iPhone from connecting, remove it in the camera's Devices.")
            }
        }
    }
}
