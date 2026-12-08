import SwiftUI
import WhiteboxKit

/// Configurable local SD smart retention and E2E encrypted Cloudflare R2 cloud
/// storage settings, with live per-camera and aggregate account storage tracking.
struct StorageSettingsView: View {
    let session: CameraSession
    @State private var draft: StorageConfig = StorageConfig()
    @State private var loaded = false
    @State private var saving = false

    private var stats: StorageStats? { session.storageStats ?? session.state?.storageStats }
    private var cloudCam: CloudCameraUsage? {
        session.cloudUsage?.cameras.first(where: { $0.camera == session.paired.camera.hubID || $0.camera == session.id })
    }

    private static let hotWindowChoices: [UInt32] = [2, 6, 12, 24, 48]
    private static let cloudCapChoicesMB: [(String, UInt64)] = [
        ("2 GB", 2_048), ("5 GB", 5_120), ("10 GB", 10_240),
        ("25 GB", 25_600), ("50 GB", 51_200), ("100 GB", 102_400), ("250 GB", 256_000),
    ]
    private static let retentionDayChoices: [(String, UInt32)] = [
        ("7 days", 7), ("14 days", 14), ("30 days", 30),
        ("60 days", 60), ("90 days", 90), ("Unlimited", 0),
    ]

    var body: some View {
        Form {
            // MARK: - Local SD Card Usage & Smart Retention
            Section {
                if let stats {
                    if stats.localUsingSpool {
                        let cap = max(stats.localBudgetBytes, 12 * 1024 * 1024)
                        UsageMeter(
                            title: "RAM Spool (No SD Card)",
                            used: stats.localUsedBytes,
                            total: cap,
                            subtitle: "\(stats.localSegments) staged segment\(stats.localSegments == 1 ? "" : "s") · deletes after R2 upload"
                        )
                    } else if let free = stats.localFreeBytes {
                        let budget = stats.localBudgetBytes == UInt64.max
                            ? stats.localUsedBytes + free
                            : stats.localBudgetBytes
                        UsageMeter(
                            title: "SD Card Used",
                            used: stats.localUsedBytes,
                            total: max(budget, 1),
                            subtitle: "\(stats.localSegments) segment\(stats.localSegments == 1 ? "" : "s")"
                        )
                        if stats.localUsedBytes > 0 {
                            LabeledContent("Objects (Person / Pet / Vehicle)", value: formatBytes(stats.localObjectBytes))
                            LabeledContent("Motion", value: formatBytes(stats.localMotionBytes))
                            LabeledContent("Continuous Idle", value: formatBytes(stats.localIdleBytes))
                        }
                        LabeledContent("Card Free Space", value: formatBytes(free))
                    } else {
                        Label("No SD Card Inserted", systemImage: "sdcard")
                            .foregroundStyle(.secondary)
                        Text("Insert an SD card for local storage, or turn on Cloud Backup below to record using the camera's RAM spool.")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                } else if session.controlReady {
                    Label("Firmware Update Required", systemImage: "arrow.down.circle")
                        .foregroundStyle(.orange)
                    Text("Update this camera under Software Update (v0.3.0+) to inspect SD usage and enable Cloud Backup.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    Text("Connect to the camera to inspect local SD usage.")
                        .foregroundStyle(.secondary)
                }

                Toggle(isOn: Binding(
                    get: { draft.smartRetention },
                    set: { draft.smartRetention = $0; save() }
                )) {
                    Label("Smart Local Optimization", systemImage: "sparkles")
                }
                .disabled(!session.isOwner || !session.controlReady || saving)

                if draft.smartRetention {
                    Picker("Continuous Hot Window", selection: Binding(
                        get: { draft.hotWindowHours },
                        set: { draft.hotWindowHours = $0; save() }
                    )) {
                        ForEach(Self.hotWindowChoices, id: \.self) { h in
                            Text("\(h) hours").tag(h)
                        }
                    }
                    .disabled(!session.isOwner || !session.controlReady || saving)
                }
            } header: {
                Text("Local SD Card")
            } footer: {
                Text("Smart optimization keeps recent footage continuous for the hot window, then deletes older idle clips first while preserving person, pet, vehicle, and strong motion events.")
            }

            // MARK: - Cloudflare R2 Cloud Backup (E2E Encrypted)
            Section {
                let camUsed = cloudCam?.usedBytes ?? stats?.cloudUsedBytes ?? 0
                let camQuota = cloudCam?.quotaBytes ?? stats?.cloudQuotaBytes ?? (draft.cloudMaxMb * 1024 * 1024)
                let camSegs = cloudCam?.segmentCount ?? UInt64(stats?.cloudSegments ?? 0)
                UsageMeter(
                    title: "This Camera (Cloud)",
                    used: camUsed,
                    total: max(camQuota, 1),
                    subtitle: "\(camSegs) segments" + ((stats?.cloudPendingUploads ?? 0) > 0 ? " · \(stats!.cloudPendingUploads) pending" : "")
                )

                if let usage = session.cloudUsage {
                    UsageMeter(
                        title: "Your Total Cloud Storage",
                        used: usage.totalUsedBytes,
                        total: max(usage.totalQuotaBytes, 1),
                        subtitle: "\(usage.cameras.count) camera\(usage.cameras.count == 1 ? "" : "s")"
                    )
                }

                if let err = stats?.cloudLastError, !err.isEmpty {
                    Label(err, systemImage: "exclamationmark.triangle")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }

                Toggle(isOn: Binding(
                    get: { draft.cloudEnabled },
                    set: { draft.cloudEnabled = $0; save() }
                )) {
                    Label("Cloud Backup (R2)", systemImage: "icloud.and.arrow.up")
                }
                .disabled(!session.isOwner || !session.controlReady || saving)

                if draft.cloudEnabled {
                    Picker("Backup Mode", selection: Binding(
                        get: { draft.cloudMode },
                        set: { draft.cloudMode = $0; save() }
                    )) {
                        ForEach(CloudMode.choices) { m in
                            Text(m.label).tag(m)
                        }
                    }
                    .disabled(!session.isOwner || !session.controlReady || saving)

                    Picker("Cloud Storage Limit", selection: Binding(
                        get: { draft.cloudMaxMb },
                        set: { draft.cloudMaxMb = $0; save() }
                    )) {
                        ForEach(Self.cloudCapChoicesMB, id: \.1) { item in
                            Text(item.0).tag(item.1)
                        }
                    }
                    .disabled(!session.isOwner || !session.controlReady || saving)

                    Picker("Keep Cloud Footage For", selection: Binding(
                        get: { draft.cloudRetentionDays },
                        set: { draft.cloudRetentionDays = $0; save() }
                    )) {
                        ForEach(Self.retentionDayChoices, id: \.1) { item in
                            Text(item.0).tag(item.1)
                        }
                    }
                    .disabled(!session.isOwner || !session.controlReady || saving)

                    Toggle("Smart Cloud Cleanup", isOn: Binding(
                        get: { draft.cloudSmartRetention },
                        set: { draft.cloudSmartRetention = $0; save() }
                    ))
                    .disabled(!session.isOwner || !session.controlReady || saving)

                    Toggle("Pause Uploads While Viewing Live", isOn: Binding(
                        get: { draft.cloudPauseOnLive },
                        set: { draft.cloudPauseOnLive = $0; save() }
                    ))
                    .disabled(!session.isOwner || !session.controlReady || saving)
                }
            } header: {
                Text("Cloud Storage (End-to-End Encrypted)")
            } footer: {
                Text("Recordings and manifests are encrypted on the camera before upload using rotating epoch keys wrapped with HPKE for your paired devices. Cloudflare R2 and the relay never see your video or motion labels. 24/7 Continuous uploads important events first.")
            }
        }
        .navigationTitle("Storage & Cloud")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            if let cfg = session.state?.storage {
                draft = cfg
                loaded = true
            }
            await session.refreshStorageStats()
            await session.refreshCloudUsage()
            if !loaded, let cfg = session.state?.storage {
                draft = cfg
                loaded = true
            }
        }
        .onChange(of: session.state?.storage) { _, next in
            if let next { draft = next; loaded = true }
        }
    }

    private func save() {
        saving = true
        let updated = draft
        Task {
            _ = await session.setStorageConfig(updated)
            saving = false
        }
    }

    private func formatBytes(_ bytes: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(min(bytes, UInt64(Int64.max))), countStyle: .binary)
    }
}

private struct UsageMeter: View {
    let title: String
    let used: UInt64
    let total: UInt64
    let subtitle: String

    private var fraction: Double {
        guard total > 0 else { return 0 }
        return min(1.0, Double(used) / Double(total))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(title)
                Spacer()
                Text("\(ByteCountFormatter.string(fromByteCount: Int64(min(used, UInt64(Int64.max))), countStyle: .binary)) / \(ByteCountFormatter.string(fromByteCount: Int64(min(total, UInt64(Int64.max))), countStyle: .binary))")
                    .font(.footnote.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            ProgressView(value: fraction)
                .tint(fraction > 0.9 ? .orange : .accentColor)
            Text(subtitle)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .padding(.vertical, 2)
    }
}
