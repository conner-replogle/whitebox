// swift-tools-version: 6.2
// WhiteboxKit: everything the app needs that isn't UI or WebRTC — keys,
// sealed boxes, the v2 wire protocol, pairing links, the hub connection and
// the keychain. Tested on macOS with `swift test` (see ../README.md).
import PackageDescription

let package = Package(
    name: "WhiteboxKit",
    platforms: [.iOS(.v26), .macOS(.v26)],
    products: [.library(name: "WhiteboxKit", targets: ["WhiteboxKit"])],
    targets: [
        .target(name: "WhiteboxKit"),
        .testTarget(name: "WhiteboxKitTests", dependencies: ["WhiteboxKit"]),
    ]
)
