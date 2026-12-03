// Opens motion alerts. The relay sends Apple only a generic alert plus the
// camera's sealed note (`c`: camera key id, `p`: payload); this extension
// opens the note with this iPhone's push key for that camera (shared
// keychain item) and writes the real alert. If the note names a picture, it
// fetches it from the relay (sealed; the key is in the note) and attaches it.
// If anything fails, the alert shows without it, or the generic "Motion
// detected" shows. See docs/security.md, "Push alerts".
import Foundation
import UserNotifications
import WhiteboxKit

// Unchecked: `finish` is the only state the fetch touches, and it is locked.
final class NotificationService: UNNotificationServiceExtension, @unchecked Sendable {
    private var handler: ((UNNotificationContent) -> Void)?
    /// What to show if time runs out: the opened alert (no picture), or Apple's generic one.
    private var best: UNNotificationContent?
    private var task: Task<Void, Never>?
    /// The fetch and the system's time-out can race to finish.
    private let lock = NSLock()

    override func didReceive(_ request: UNNotificationRequest, withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void) {
        handler = contentHandler
        best = request.content
        // Touched by the fetch only after this method has handed it over.
        nonisolated(unsafe) let content = (request.content.mutableCopy() as? UNMutableNotificationContent) ?? UNMutableNotificationContent()
        let info = request.content.userInfo
        guard let camera = info["c"] as? String, let payload = info["p"] as? String,
              let key = PushKeys.key(camera: camera),
              let note = try? PushBox.open(key: key, camera: camera, payload: payload)
        else { return finish(content) }
        content.title = note.name
        content.body = note.kind == "motion" ? "Motion detected" : "Something happened"
        content.threadIdentifier = camera
        best = content.copy() as? UNNotificationContent
        guard let img = note.img, let relay = PushRelays.all()[camera] else { return finish(content) }
        task = Task {
            do {
                let jpeg = try await AlertImage.fetch(img, relay: relay, camera: camera, atMs: note.atMs)
                // Attachments must be files; the system moves it into its own store.
                let url = FileManager.default.temporaryDirectory.appending(path: "\(UUID().uuidString).jpg")
                try jpeg.write(to: url, options: .completeFileProtectionUntilFirstUserAuthentication)
                content.attachments = [try UNNotificationAttachment(identifier: "picture", url: url)]
            } catch {
                print("whitebox: alert picture: \(error)")
            }
            finish(content)
        }
    }

    private func finish(_ content: UNNotificationContent) {
        lock.lock()
        let h = handler
        handler = nil
        lock.unlock()
        h?(content)
    }

    override func serviceExtensionTimeWillExpire() {
        task?.cancel()
        if let best { finish(best) }
    }
}
