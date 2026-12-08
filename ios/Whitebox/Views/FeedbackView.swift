import SwiftUI
import WhiteboxKit

/// Sheet for submitting bug reports / feedback with automatic app & WebRTC debug diagnostics.
struct FeedbackView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var preselectedCameraID: String? = nil

    @State private var category: FeedbackCategory = .bug
    @State private var selectedCameraID: String = ""
    @State private var message: String = ""
    @State private var includeDiagnostics = true
    @State private var sending = false
    @State private var errorText: String?
    @State private var submittedID: String?

    var body: some View {
        NavigationStack {
            Form {
                if let id = submittedID {
                    Section {
                        VStack(spacing: 12) {
                            Image(systemName: "checkmark.circle.fill")
                                .font(.system(size: 44))
                                .foregroundStyle(.green)
                            Text("Feedback Sent")
                                .font(.headline)
                            Text("Thanks! Your report and debug logs were saved so we can investigate.")
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                            Text(id)
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                                .textSelection(.enabled)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 16)
                    }
                } else {
                    Section("Details") {
                        Picker("Category", selection: $category) {
                            ForEach(FeedbackCategory.allCases) { cat in
                                Text(cat.label).tag(cat)
                            }
                        }
                        if !model.cameras.isEmpty {
                            Picker("Camera", selection: $selectedCameraID) {
                                Text("General / All").tag("")
                                ForEach(model.cameras) { cam in
                                    Text(cam.camera.name).tag(cam.id)
                                }
                            }
                        }
                    }

                    Section {
                        TextEditor(text: $message)
                            .frame(minHeight: 120)
                            .overlay(alignment: .topLeading) {
                                if message.isEmpty {
                                    Text("Describe what happened, what you tapped, and what you expected…")
                                        .foregroundStyle(.tertiary)
                                        .padding(.top, 8)
                                        .padding(.leading, 4)
                                        .allowsHitTesting(false)
                                }
                            }
                    } header: {
                        Text("What Happened?")
                    }

                    Section {
                        Toggle("Include Debug Diagnostics", isOn: $includeDiagnostics)
                        if includeDiagnostics {
                            LabeledContent("Buffered Logs", value: "\(DebugLog.shared.count) lines")
                            LabeledContent("Cameras", value: "\(model.cameras.count) snapshots")
                            LabeledContent("Network", value: model.networkType)
                        }
                    } header: {
                        Text("Diagnostics")
                    } footer: {
                        Text("Includes recent app, WebRTC, hub signaling, cloud & playback logs, connection stats, and device/iOS version. Video frames and encryption keys are never included.")
                    }

                    if let errorText {
                        Section {
                            Text(errorText)
                                .font(.footnote)
                                .foregroundStyle(.red)
                        }
                    }
                }
            }
            .navigationTitle("Send Feedback")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(submittedID == nil ? "Cancel" : "Done") { dismiss() }
                }
                if submittedID == nil {
                    ToolbarItem(placement: .confirmationAction) {
                        Button {
                            send()
                        } label: {
                            if sending {
                                ProgressView()
                            } else {
                                Text("Send").bold()
                            }
                        }
                        .disabled(sending || message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            .onAppear {
                if let pre = preselectedCameraID {
                    selectedCameraID = pre
                } else if model.cameras.count == 1 {
                    selectedCameraID = model.cameras[0].id
                }
            }
        }
    }

    private func send() {
        sending = true
        errorText = nil
        let cam = model.cameras.first { $0.id == selectedCameraID }
        Task {
            do {
                let res = try await FeedbackClient.submit(
                    model: model,
                    camera: cam,
                    category: category,
                    message: message,
                    includeDiagnostics: includeDiagnostics
                )
                submittedID = res.id
                DebugLog.info("app", "Submitted feedback report \(res.id)")
            } catch {
                errorText = error.localizedDescription
            }
            sending = false
        }
    }
}
