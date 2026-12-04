import SwiftUI
import WhiteboxKit

/// Software Update: check GitHub Releases for a signed firmware image and
/// install it on the camera (owner only, behind Face ID).
struct UpdateView: View {
    let session: CameraSession
    @Environment(\.dismiss) private var dismiss
    @State private var checking = false
    @State private var starting = false
    @State private var info: CameraSession.UpdateCheck?
    @State private var error: String?
    @State private var waitingForReboot = false
    @State private var sawOffline = false
    @State private var installedVersion: String?
    @State private var done = 0

    private var currentVersion: String {
        info?.current ?? session.state?.firmware ?? session.state?.version ?? "Unknown"
    }

    private var isUpdating: Bool {
        if waitingForReboot { return true }
        switch session.otaStatus {
        case .checking, .downloading, .verifying, .flashing, .rebooting: return true
        default: return false
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("Camera") {
                    LabeledContent("Installed", value: currentVersion)
                    if let repo = session.state?.otaRepo {
                        LabeledContent("Releases") {
                            Text(repo).font(.footnote.monospaced()).foregroundStyle(.secondary)
                        }
                    }
                }

                if let installedVersion {
                    Section {
                        Label("Updated to \(installedVersion)", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                    }
                }

                if isUpdating {
                    Section {
                        progressContent
                    } header: {
                        Text("Installing Update")
                    } footer: {
                        Text("Do not unplug \(session.name) while firmware is being written. The camera will reboot automatically and reconnect.")
                    }
                } else if let check = info {
                    if let release = check.available, !check.upToDate {
                        Section {
                            LabeledContent("New Version", value: release.version)
                            LabeledContent("Download", value: ByteCountFormatter.string(fromByteCount: Int64(release.size), countStyle: .file))
                            if let notes = release.notes, !notes.isEmpty {
                                Text(notes).font(.footnote).foregroundStyle(.secondary)
                            }
                            Button {
                                Task { await install(release) }
                            } label: {
                                HStack {
                                    Text("Install \(release.version)")
                                    if starting { Spacer(); ProgressView() }
                                }
                            }
                            .disabled(starting || !session.controlReady)
                        } header: {
                            Text("Update Available")
                        } footer: {
                            Text(release.layoutMigration
                                ? "This update also upgrades the camera's partition layout. Your Wi-Fi, pairing and settings are backed up and restored automatically."
                                : "Updates are verified with the release signing key before flashing. Your Wi-Fi, pairing and settings stay intact.")
                        }
                    } else {
                        Section {
                            Label(check.available == nil ? "No releases published yet." : "\(session.name) is up to date.", systemImage: "checkmark.circle")
                                .foregroundStyle(.secondary)
                            if let release = check.available {
                                Button("Reinstall \(release.version)") {
                                    Task { await install(release) }
                                }
                                .disabled(starting || !session.controlReady)
                            }
                        }
                    }
                } else if checking {
                    Section {
                        HStack {
                            ProgressView()
                            Text("Checking GitHub Releases…").foregroundStyle(.secondary)
                        }
                    }
                } else if session.state?.otaRepo == nil {
                    Section {
                        Text("This camera's firmware doesn't support in-app updates yet.")
                            .foregroundStyle(.secondary)
                    }
                }

                if case .failed(let msg) = session.otaStatus {
                    Section {
                        Text(msg).foregroundStyle(.red)
                    }
                } else if let error {
                    Section {
                        Text(error).foregroundStyle(.red)
                    }
                }

                if !isUpdating {
                    Section {
                        Button("Check for Updates") { Task { await check() } }
                            .disabled(checking || !session.controlReady)
                    }
                }
            }
            .navigationTitle("Software Update")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
                if checking || starting { ToolbarItem(placement: .principal) { ProgressView() } }
            }
            .sensoryFeedback(.success, trigger: done)
            .task {
                if !isUpdating, session.controlReady {
                    await check()
                }
            }
            .onChange(of: session.otaStatus) { _, status in
                switch status {
                case .flashing, .rebooting:
                    waitingForReboot = true
                case .failed:
                    waitingForReboot = false
                    sawOffline = false
                default:
                    break
                }
            }
            .onChange(of: session.controlReady) { _, ready in
                guard waitingForReboot else { return }
                if !ready {
                    sawOffline = true
                } else if sawOffline {
                    waitingForReboot = false
                    sawOffline = false
                    Task {
                        await session.refreshState()
                        installedVersion = session.state?.firmware ?? session.state?.version
                        done += 1
                        await check()
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var progressContent: some View {
        switch session.otaStatus {
        case .checking:
            HStack {
                ProgressView()
                Text("Verifying release signature…")
            }
        case .downloading(let tag, let pct):
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("Downloading \(tag)…")
                    Spacer()
                    Text("\(pct)%").monospacedDigit().foregroundStyle(.secondary)
                }
                ProgressView(value: Double(pct), total: 100)
            }
        case .verifying(let tag):
            HStack {
                ProgressView()
                Text("Verifying \(tag) checksum…")
            }
        case .flashing(let tag):
            HStack {
                ProgressView()
                Text("Flashing \(tag)…")
            }
        case .rebooting(let tag):
            HStack {
                ProgressView()
                Text(sawOffline ? "Waiting for \(session.name) to reconnect…" : "Rebooting into \(tag)…")
            }
        default:
            HStack {
                ProgressView()
                Text("Waiting for \(session.name) to finish updating…")
            }
        }
    }

    private func check() async {
        checking = true
        error = nil
        defer { checking = false }
        do {
            info = try await session.checkUpdate()
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func install(_ release: OtaRelease) async {
        guard await AppLock.authenticate("Install \(release.version) on \(session.name)") else { return }
        starting = true
        error = nil
        installedVersion = nil
        sawOffline = false
        defer { starting = false }
        do {
            try await session.startUpdate(tag: release.tag)
        } catch {
            self.error = error.localizedDescription
        }
    }
}
