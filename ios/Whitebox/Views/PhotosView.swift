import SwiftUI

/// Photos taken from the stream. They stay in Whitebox until you share one.
struct PhotosView: View {
    @Environment(PhotoStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var selected: PhotoStore.Photo?

    private let columns = [GridItem(.adaptive(minimum: 110), spacing: 2)]

    var body: some View {
        NavigationStack {
            Group {
                if store.photos.isEmpty {
                    ContentUnavailableView("No Photos", systemImage: "photo", description: Text("Take one from a camera's live view."))
                } else {
                    ScrollView {
                        LazyVGrid(columns: columns, spacing: 2) {
                            ForEach(store.photos) { p in
                                Button { selected = p } label: {
                                    Thumbnail(url: p.url)
                                        .aspectRatio(16 / 9, contentMode: .fill)
                                        .clipped()
                                }
                                .accessibilityLabel("Photo from \(p.camera), \(p.date.formatted())")
                            }
                        }
                    }
                }
            }
            .navigationTitle("Photos")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .fullScreenCover(item: $selected) { p in PhotoDetail(photo: p) }
            .onAppear { store.reload() }
        }
    }
}

struct Thumbnail: View {
    let url: URL
    @State private var image: UIImage?

    var body: some View {
        Color.white.opacity(0.06)
            .overlay {
                if let image { Image(uiImage: image).resizable().scaledToFill() }
            }
            .task(id: url) {
                image = await Task.detached { UIImage(contentsOfFile: url.path)?.preparingThumbnail(of: CGSize(width: 360, height: 202)) }.value
            }
    }
}

struct PhotoDetail: View {
    let photo: PhotoStore.Photo
    @Environment(PhotoStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var confirmDelete = false
    @State private var image: UIImage?

    var body: some View {
        NavigationStack {
            ZStack {
                Color.black.ignoresSafeArea()
                if let image {
                    Image(uiImage: image).resizable().scaledToFit()
                } else {
                    ProgressView().tint(.white)
                }
            }
            .navigationTitle(photo.date.formatted(date: .abbreviated, time: .shortened))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } }
                ToolbarItemGroup(placement: .bottomBar) {
                    if let image {
                        ShareLink(item: Image(uiImage: image), preview: SharePreview(photo.camera, image: Image(uiImage: image)))
                    }
                    Spacer()
                    Button(role: .destructive) { confirmDelete = true } label: { Image(systemName: "trash") }
                        .accessibilityLabel("Delete")
                }
            }
            .task(id: photo.url) {
                let path = photo.url.path
                image = await Task.detached(priority: .userInitiated) {
                    UIImage(contentsOfFile: path)?.preparingForDisplay()
                }.value
            }
            .confirmationDialog("Delete this photo?", isPresented: $confirmDelete, titleVisibility: .visible) {
                Button("Delete Photo", role: .destructive) {
                    store.delete(photo)
                    dismiss()
                }
            }
        }
    }
}
