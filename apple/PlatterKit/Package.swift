// swift-tools-version:5.9
import PackageDescription

// Platter's Plex side for the Apple apps that can't run the desktop core
// (Apple TV first): sign-in, picking a server, the library, search,
// streams and lyrics. Screens call this and never the network themselves.
let package = Package(
    name: "PlatterKit",
    platforms: [.iOS(.v17), .tvOS(.v17), .watchOS(.v10), .macOS(.v14)],
    products: [
        .library(name: "PlatterKit", targets: ["PlatterKit"]),
    ],
    targets: [
        .target(name: "PlatterKit"),
        .testTarget(name: "PlatterKitTests", dependencies: ["PlatterKit"]),
    ]
)
