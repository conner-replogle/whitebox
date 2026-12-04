import SwiftUI
import WhiteboxKit

/// Rename and remove a camera, from wherever cameras are listed or shown.
/// Set `renaming` or `removing` to start; the dialogs, Face ID and the
/// "camera couldn't be told" fallback are handled here.
struct CameraManagement: ViewModifier {
    @Environment(AppModel.self) private var model
    @Binding var renaming: PairedCamera?
    @Binding var removing: PairedCamera?
    /// After a camera is removed (e.g. leave its screen).
    var onRemoved: () -> Void = {}

    @State private var newName = ""
    @State private var failed: (camera: PairedCamera, message: String)?
    @State private var renameError: String?

    func body(content: Content) -> some View {
        content
            .alert("Rename Camera", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
                TextField("Name", text: $newName)
                    .textInputAutocapitalization(.words)
                Button("Cancel", role: .cancel) {}
                Button("Rename") {
                    if let c = renaming { Task { await rename(c, to: newName) } }
                }
                .disabled(CameraName.clean(newName) == nil)
            } message: {
                Text("Every iPhone that uses this camera sees the new name.")
            }
            .onChange(of: renaming) { _, c in if let c { newName = c.camera.name } }
            .alert("Couldn't Rename", isPresented: Binding(get: { renameError != nil }, set: { if !$0 { renameError = nil } })) {
                Button("OK", role: .cancel) {}
            } message: {
                Text(renameError ?? "")
            }
            .confirmationDialog(removeTitle, isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), titleVisibility: .visible, presenting: removing) { c in
                Button("Remove Camera", role: .destructive) { Task { await remove(c) } }
            } message: { c in
                Text(removeMessage(c))
            }
            .alert("Couldn't Reach \(failed?.camera.camera.name ?? "the Camera")", isPresented: Binding(get: { failed != nil }, set: { if !$0 { failed = nil } })) {
                Button("Remove from This iPhone", role: .destructive) {
                    if let c = failed?.camera {
                        model.forget(c.id)
                        onRemoved()
                    }
                }
                Button("Cancel", role: .cancel) {}
            } message: {
                Text("\(failed?.message ?? "") It can be removed from this iPhone only; the camera will still list this iPhone until an owner removes it there.")
            }
    }

    private var removeTitle: String { "Remove \(removing?.camera.name ?? "Camera")?" }

    private func removeMessage(_ c: PairedCamera) -> String {
        c.role == .owner
            ? "This iPhone stops being able to watch or control it. If no other iPhone uses it, it goes back to setup mode, ready to be set up again."
            : "This iPhone stops being able to watch it. An owner can invite it again."
    }

    private func rename(_ c: PairedCamera, to name: String) async {
        guard let s = model.session(c.id) else { return }
        do {
            try await s.rename(name)
        } catch {
            renameError = error.localizedDescription
        }
    }

    private func remove(_ c: PairedCamera) async {
        guard await AppLock.authenticate("Remove \(c.camera.name)") else { return }
        do {
            try await model.remove(c.id)
            onRemoved()
        } catch {
            failed = (c, error.localizedDescription)
        }
    }
}

extension View {
    func cameraManagement(renaming: Binding<PairedCamera?>, removing: Binding<PairedCamera?>, onRemoved: @escaping () -> Void = {}) -> some View {
        modifier(CameraManagement(renaming: renaming, removing: removing, onRemoved: onRemoved))
    }
}
