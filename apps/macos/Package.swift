// swift-tools-version: 6.0
import Foundation
import PackageDescription

let packageDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let ghosttyVtLocalPath = packageDir.appendingPathComponent("Vendor/ghostty-vt.xcframework").path
let ghosttyVtTarget: Target = {
    if FileManager.default.fileExists(atPath: ghosttyVtLocalPath) {
        return .binaryTarget(
            name: "GhosttyVt",
            path: "Vendor/ghostty-vt.xcframework"
        )
    }
    return .binaryTarget(
        name: "GhosttyVt",
        url: "https://release.files.ghostty.org/libghostty-vt/1.0.2/ghostty-vt-1.0.2.xcframework.zip",
        checksum: "15477209ce86ad1c944f217e925c84acf796ecc51aba7a935aaa1a7769890bd6"
    )
}()
let ffiLibDir = ProcessInfo.processInfo.environment["REMOTERS_FFI_LIB_DIR"]
let ffiLinkSettings: [LinkerSetting] = {
    guard let dir = ffiLibDir, !dir.isEmpty else {
        return []
    }
    return [
        .unsafeFlags([
            "-L\(dir)",
            "-lremoters_desktop_ffi",
            "-Xlinker", "-rpath", "-Xlinker", dir,
            "-Xlinker", "-rpath", "-Xlinker", "@executable_path/../Frameworks",
        ]),
    ]
}()

let ffiDefineSettings: [CSetting] = {
    if let dir = ffiLibDir, !dir.isEmpty {
        return [.define("REMOTERS_LINKED_RUST_FFI", to: "1")]
    }
    return []
}()

let cltTestingPluginPath = "/Library/Developer/CommandLineTools/usr/lib/swift/host/plugins/testing"
let testSwiftSettings: [SwiftSetting] = {
    if FileManager.default.fileExists(atPath: cltTestingPluginPath) {
        return [.unsafeFlags(["-plugin-path", cltTestingPluginPath])]
    }
    return []
}()

let package = Package(
    name: "RemotersMacOS",
    platforms: [
        .macOS(.v14),
    ],
    products: [
        .executable(name: "RemotersApp", targets: ["RemotersApp"]),
    ],
    targets: [
        ghosttyVtTarget,
        .target(
            name: "CRemotersDesktop",
            path: "Sources/CRemotersDesktop",
            publicHeadersPath: "include",
            cSettings: ffiDefineSettings
        ),
        .executableTarget(
            name: "RemotersApp",
            dependencies: ["CRemotersDesktop", "GhosttyVt"],
            path: "Sources/RemotersApp",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreText"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("IOSurface"),
                .linkedFramework("QuartzCore"),
                .linkedFramework("SwiftUI"),
            ] + ffiLinkSettings
        ),
        .testTarget(
            name: "RemotersAppTests",
            dependencies: ["RemotersApp", "CRemotersDesktop", "GhosttyVt"],
            path: "Tests/RemotersAppTests",
            swiftSettings: testSwiftSettings
        ),
    ]
)
