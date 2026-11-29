// swift-tools-version: 6.0
import Foundation
import PackageDescription

let packageDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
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
        .target(
            name: "CRemotersDesktop",
            path: "Sources/CRemotersDesktop",
            publicHeadersPath: "include",
            cSettings: ffiDefineSettings
        ),
        .executableTarget(
            name: "RemotersApp",
            dependencies: ["CRemotersDesktop"],
            path: "Sources/RemotersApp",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("IOSurface"),
                .linkedFramework("QuartzCore"),
                .linkedFramework("SwiftUI"),
            ] + ffiLinkSettings
        ),
        .testTarget(
            name: "RemotersAppTests",
            dependencies: ["RemotersApp", "CRemotersDesktop"],
            path: "Tests/RemotersAppTests",
            swiftSettings: testSwiftSettings
        ),
    ]
)
