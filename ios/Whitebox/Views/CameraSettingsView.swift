import SwiftUI
import WhiteboxKit

/// Settings for one camera: name, motion tracking, per-camera alerts, paired
/// devices, software updates, developer mode, and removal.
/// App-wide settings stay on the main Cameras screen (`SettingsView`).
struct CameraSettingsView: View {
    let session: CameraSession
    @Environment(AppModel.self) private var model
    @Environment(Alerts.self) private var alerts
    @Environment(\.dismiss) private var dismiss
    @State private var renaming: PairedCamera?
    @State private var removing: PairedCamera?

    private var versionLabel: String? {
        session.state?.firmware ?? session.state?.version
    }

    private var alertsEnabled: Bool { alerts.allowed }

    var body: some View {
        NavigationStack {
            Form {
                Section("Camera") {
                    if session.isOwner {
                        Button {
                            renaming = session.paired
                        } label: {
                            HStack {
                                Text("Name").foregroundStyle(.primary)
                                Spacer()
                                Text(session.name).foregroundStyle(.secondary)
                                Image(systemName: "chevron.right")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.tertiary)
                            }
                        }
                    } else {
                        LabeledContent("Name", value: session.name)
                    }
                    LabeledContent("Role", value: session.isOwner ? "Owner" : "Member")
                    LabeledContent("Status", value: statusText)
                    if let versionLabel {
                        LabeledContent("Firmware") {
                            Text(versionLabel).font(.footnote.monospaced()).foregroundStyle(.secondary)
                        }
                    }
                }

                if session.state?.tracking != nil || alertsEnabled {
                    Section {
                        if let tracking = session.state?.tracking {
                            Toggle(isOn: Binding(get: { tracking }, set: { session.setTracking($0) })) {
                                Label("Motion Tracking", systemImage: "dot.viewfinder")
                            }
                            .disabled(!session.controlReady)
                        }
                        if alertsEnabled {
                            Picker(selection: Binding(get: { alerts.mode(session.id) }, set: { alerts.setMode($0, for: session.id) })) {
                                ForEach(NotifyMode.choices) { Text($0.label).tag($0) }
                            } label: {
                                Label("Motion Alerts", systemImage: "bell")
                            }
                            if session.state?.detection == true && alerts.mode(session.id) != .off {
                                ForEach(DetectClass.choices) { cls in
                                    Toggle(isOn: Binding(
                                        get: { alerts.classes(session.id).contains(cls) },
                                        set: { alerts.setClass(cls, enabled: $0, for: session.id) }
                                    )) {
                                        Label("Alert on \(cls.title)", systemImage: cls.symbol)
                                    }
                                }
                            }
                        }
                    } header: {
                        Text("Motion & Alerts")
                    } footer: {
                        if session.state?.detection == true && alertsEnabled && alerts.mode(session.id) != .off {
                            Text("Turn on specific object types to filter alerts, or leave all off to alert on any motion.")
                        } else if session.state?.tracking != nil {
                            Text("Motion tracking turns the camera automatically to follow movement.")
                        }
                    }
                }

                Section("Sharing") {
                    NavigationLink {
                        DevicesView(session: session, embedded: true)
                    } label: {
                        HStack {
                            Label("Paired Devices", systemImage: "person.2")
                            Spacer()
                            if !session.pendingJoins.isEmpty {
                                Text("\(session.pendingJoins.count) waiting")
                                    .font(.caption.weight(.semibold))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(.orange.opacity(0.2), in: .capsule)
                                    .foregroundStyle(.orange)
                            }
                        }
                    }
                }

                if session.isOwner {
                    Section("Advanced") {
                        NavigationLink {
                            UpdateView(session: session)
                        } label: {
                            HStack {
                                Label("Software Update", systemImage: "arrow.down.circle")
                                Spacer()
                                if let fw = session.state?.firmware {
                                    Text(fw).font(.footnote.monospaced()).foregroundStyle(.secondary)
                                }
                            }
                        }
                        NavigationLink {
                            DeveloperModeView(session: session)
                        } label: {
                            HStack {
                                Label("Developer Mode", systemImage: "terminal")
                                Spacer()
                                Text(session.state?.devMode == true ? "On" : "Off")
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }

                Section {
                    Button(role: .destructive) {
                        removing = session.paired
                    } label: {
                        Label("Remove Camera…", systemImage: "trash")
                    }
                }
            }
            .navigationTitle("Camera Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .cameraManagement(renaming: $renaming, removing: $removing) {
                dismiss()
            }
        }
    }

    private var statusText: String {
        switch session.online {
        case true?: session.state?.privacy == true ? "Privacy Mode" : "Online"
        case false?: "Offline"
        case nil: "Connecting…"
        }
    }
}
