import Foundation
import Observation
import UIKit

/// Photos taken from the stream. They stay in the app's container, encrypted
/// by iOS while the phone is locked (complete file protection), until the
/// user shares one.
@Observable
final class PhotoStore {
    struct Photo: Identifiable, Hashable {
        let url: URL
        let date: Date
        let camera: String
        var id: URL { url }
    }

    private(set) var photos: [Photo] = []
    private let dir: URL

    init() {
        dir = URL.applicationSupportDirectory.appending(path: "Photos", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.protectionKey: FileProtectionType.complete])
        reload()
    }

    func reload() {
        let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.creationDateKey])) ?? []
        photos = files.filter { $0.pathExtension == "jpg" }.map { url in
            let date = (try? url.resourceValues(forKeys: [.creationDateKey]).creationDate) ?? .distantPast
            let camera = url.deletingPathExtension().lastPathComponent.components(separatedBy: "__").first?.removingPercentEncoding ?? ""
            return Photo(url: url, date: date, camera: camera)
        }.sorted { $0.date > $1.date }
    }

    /// Encode and write a photo off the main thread so taking a picture never
    /// stutters live video, then prepend it without rescanning the directory.
    func saveAsync(_ image: UIImage, camera: String) async -> Photo? {
        let dir = self.dir
        let date = Date()
        let url: URL? = await Task.detached(priority: .userInitiated) {
            guard let data = image.jpegData(compressionQuality: 0.92) else { return nil }
            let name = (camera.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? "camera") + "__" + UUID().uuidString + ".jpg"
            let url = dir.appending(path: name)
            guard (try? data.write(to: url, options: [.atomic, .completeFileProtection])) != nil else { return nil }
            return url
        }.value
        guard let url else { return nil }
        let photo = Photo(url: url, date: date, camera: camera)
        photos.insert(photo, at: 0)
        return photo
    }

    func delete(_ p: Photo) {
        photos.removeAll { $0.url == p.url }
        let url = p.url
        Task.detached(priority: .utility) {
            try? FileManager.default.removeItem(at: url)
        }
    }
}
