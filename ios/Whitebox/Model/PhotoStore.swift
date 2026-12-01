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

    @discardableResult
    func save(_ image: UIImage, camera: String) -> Photo? {
        guard let data = image.jpegData(compressionQuality: 0.92) else { return nil }
        let name = (camera.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? "camera") + "__" + UUID().uuidString + ".jpg"
        let url = dir.appending(path: name)
        guard (try? data.write(to: url, options: [.atomic, .completeFileProtection])) != nil else { return nil }
        reload()
        return photos.first { $0.url == url }
    }

    func delete(_ p: Photo) {
        try? FileManager.default.removeItem(at: p.url)
        reload()
    }
}
