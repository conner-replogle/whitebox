import SwiftUI
import UIKit
import WhiteboxKit

struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @Environment(\.dismiss) private var dismiss
    @State private var renaming: PairedCamera?
    @State private var removing: PairedCamera?
    @State private var showFeedback = false
    @AppStorage(Prefs.motionTagging) private var tagging = true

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
                Section {
                    Toggle("Motion Tagging", isOn: $tagging)
                } footer: {
                    Text("Draw a box around anything moving in the live picture. Motion tracking, which turns the camera to follow, is in each camera's settings.")
                }
                AlertsSection()
                HomeSection()
                Section("Cameras") {
                    ForEach(model.cameras) { c in
                        LabeledContent(c.camera.name, value: c.role == .owner ? "Owner" : "Member")
                            .swipeActions {
                                Button("Remove", role: .destructive) { removing = c }
                                if c.role == .owner {
                                    Button("Rename") { renaming = c }.tint(.blue)
                                }
                            }
                    }
                }
                Section("Support & Diagnostics") {
                    Button {
                        showFeedback = true
                    } label: {
                        Label("Send Feedback & Debug Logs", systemImage: "ladybug")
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
            .cameraManagement(renaming: $renaming, removing: $removing)
            .sheet(isPresented: $showFeedback) { FeedbackView() }
        }
    }
}

extension NotifyMode {
    var label: String {
        switch self {
        case .always: "Always"
        case .away: "When I'm Away"
        case .everyoneAway: "When Everyone's Away"
        case .off, .unknown: "Off"
        }
    }

    static let choices: [NotifyMode] = [.everyoneAway, .away, .always, .off]
}

/// Motion alerts: permission, then when each camera alerts this iPhone.
struct AlertsSection: View {
    @Environment(AppModel.self) private var model
    @Environment(Alerts.self) private var alerts
    @Environment(\.openURL) private var openURL

    var body: some View {
        Section {
            switch alerts.permission {
            case .notDetermined:
                Button("Turn On Motion Alerts") { Task { await alerts.requestPermission() } }
            case .denied:
                LabeledContent("Notifications", value: "Off")
                Button("Open Settings") {
                    if let url = URL(string: UIApplication.openNotificationSettingsURLString) { openURL(url) }
                }
            default:
                ForEach(model.cameras) { c in
                    Picker(c.camera.name, selection: Binding(get: { alerts.mode(c.id) }, set: { alerts.setMode($0, for: c.id) })) {
                        ForEach(NotifyMode.choices) { Text($0.label).tag($0) }
                    }
                }
                Toggle("Include a Picture", isOn: Binding(get: { alerts.images }, set: { alerts.images = $0 }))
                if alerts.home == nil && model.cameras.contains(where: { let m = alerts.mode($0.id); return m == .away || m == .everyoneAway }) {
                    Label("Set your Home location below so \"Away\" modes stay quiet while you're home.", systemImage: "house.slash")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }
            }
        } header: {
            Text("Motion Alerts")
        } footer: {
            Text(alerts.permission == .denied
                ? "Allow notifications for Whitebox in Settings to get motion alerts."
                : "\"When Everyone's Away\" stays quiet while any iPhone paired with that camera is home. Alerts are end-to-end encrypted: Apple and the relay can't read them, or their pictures. Whether pictures show on the Lock Screen follows Show Previews in Settings › Notifications.")
        }
    }
}

/// The home location that keeps alerts quiet.
struct HomeSection: View {
    @Environment(Alerts.self) private var alerts
    @Environment(\.openURL) private var openURL
    @State private var confirmRemove = false

    var body: some View {
        Section {
            if alerts.home == nil {
                Button {
                    Task { await alerts.setHomeHere() }
                } label: {
                    HStack {
                        Label("Set Home to Current Location", systemImage: "house")
                        if alerts.locating { Spacer(); ProgressView() }
                    }
                }
                .disabled(alerts.locating)
            } else {
                LabeledContent("This iPhone", value: alerts.isHome == true ? "Home" : alerts.isHome == false ? "Away" : "Checking…")
                if !alerts.hasAlwaysLocation {
                    VStack(alignment: .leading, spacing: 8) {
                        Label("Set location access to Always so Whitebox notices when you leave or come home.", systemImage: "location.slash")
                            .font(.footnote)
                            .foregroundStyle(.orange)
                        Button("Open Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                        }
                        .font(.footnote)
                    }
                } else if !alerts.hasPreciseLocation {
                    VStack(alignment: .leading, spacing: 8) {
                        Label("Turn on Precise Location in Settings so Whitebox can detect when you're home.", systemImage: "location.slash")
                            .font(.footnote)
                            .foregroundStyle(.orange)
                        Button("Open Settings") {
                            if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                        }
                        .font(.footnote)
                    }
                }
                if let err = alerts.lastPresenceError {
                    Text("Couldn't update presence: \(err)").font(.footnote).foregroundStyle(.red)
                }
                Button {
                    Task { await alerts.setHomeHere() }
                } label: {
                    HStack {
                        Text("Move Home Here")
                        if alerts.locating { Spacer(); ProgressView() }
                    }
                }
                .disabled(alerts.locating)
                Button("Remove Home", role: .destructive) { confirmRemove = true }
            }
            if let error = alerts.error {
                Text(error).font(.footnote).foregroundStyle(.red)
            }
        } header: {
            Text("Home")
        } footer: {
            Text("Within about \(Int(Alerts.homeRadius)) m of home counts as home. Your location stays on this iPhone: cameras only learn whether you're home, and the relay can't read even that.")
        }
        .onAppear { alerts.reconcilePresence() }
        .confirmationDialog("Remove home?", isPresented: $confirmRemove, titleVisibility: .visible) {
            Button("Remove Home", role: .destructive) { alerts.clearHome() }
        } message: {
            Text("Alerts set to \"away\" will treat this iPhone as away.")
        }
    }
}
