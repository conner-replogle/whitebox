import SwiftUI
import WhiteboxKit

/// Keys of this iPhone's own display preferences (UserDefaults).
enum Prefs {
    /// Draw boxes around motion in the live picture.
    static let motionTagging = "motionTagging"
}

/// Motion tagging: a box around each moving thing, drawn over the live
/// picture. The camera finds the boxes (in fractions of its full 16:9
/// frame); this maps them onto the picture as it is shown, letterboxed
/// (fit) or cropped (fill).
struct MotionTags: View {
    let boxes: [MotionBox]
    let fill: Bool
    /// The camera's picture, 1920x1080.
    var aspect: CGFloat = 16 / 9

    static func color(for label: DetectClass?) -> Color {
        switch label {
        case .person: Color(red: 0.2, green: 0.95, blue: 0.4)
        case .pet: .orange
        case .vehicle: Color(red: 0.3, green: 0.75, blue: 1.0)
        case .unknown, nil: Color(red: 0.2, green: 0.95, blue: 0.4)
        }
    }

    var body: some View {
        GeometryReader { g in
            let video = Self.videoRect(in: g.size, aspect: aspect, fill: fill)
            ZStack(alignment: .topLeading) {
                // By index, so a box that moves glides instead of blinking.
                ForEach(Array(boxes.prefix(4).enumerated()), id: \.offset) { _, b in
                    let r = Self.rect(b, in: video)
                    let tint = Self.color(for: b.label)
                    ZStack(alignment: .topLeading) {
                        RoundedRectangle(cornerRadius: 4, style: .continuous)
                            .stroke(tint, lineWidth: 2)
                            .shadow(color: .black.opacity(0.5), radius: 1.5)
                        if let label = b.label, label != .unknown {
                            let pct = b.score.map { " \(Int(($0 * 100).rounded()))%" } ?? ""
                            Text("\(label.title)\(pct)")
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(.black)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background(tint, in: .rect(cornerRadius: 3))
                                .offset(x: 2, y: 2)
                        }
                    }
                    .frame(width: r.width, height: r.height)
                    .position(x: r.midX, y: r.midY)
                    .transition(.opacity)
                }
            }
            .frame(width: g.size.width, height: g.size.height, alignment: .topLeading)
            .clipped()
        }
        .animation(.linear(duration: 0.2), value: boxes)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    /// Where a picture of `aspect` lands in `size`: centred, fitted or filling.
    static func videoRect(in size: CGSize, aspect: CGFloat, fill: Bool) -> CGRect {
        guard size.width > 0, size.height > 0 else { return .zero }
        let wider = size.width / size.height > aspect
        // Fit: the limiting side is the shorter one; fill: the other.
        let byHeight = wider != fill
        let w = byHeight ? size.height * aspect : size.width
        let h = byHeight ? size.height : size.width / aspect
        return CGRect(x: (size.width - w) / 2, y: (size.height - h) / 2, width: w, height: h)
    }

    /// A box in view points, a little larger than the detector's 8-pixel
    /// blocks so the line sits around the subject, not on it.
    static func rect(_ b: MotionBox, in video: CGRect) -> CGRect {
        let r = CGRect(x: video.minX + b.x * video.width, y: video.minY + b.y * video.height,
                       width: b.w * video.width, height: b.h * video.height)
        let pad = 4.0
        return r.insetBy(dx: -pad, dy: -pad)
    }
}

#Preview {
    MotionTags(boxes: [MotionBox(x: 0.12, y: 0.25, w: 0.2, h: 0.5), MotionBox(x: 0.7, y: 0.55, w: 0.08, h: 0.15)], fill: false)
        .aspectRatio(16 / 9, contentMode: .fit)
        .background(.black)
}
