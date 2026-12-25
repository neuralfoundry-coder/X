// swift-tools-version:6.0
// macOS 셸 (ADR-002). 코어는 UniFFI 정적 라이브러리로 링크한다 (ADR-004).
import PackageDescription
import Foundation

let here = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let rustLibDir = ProcessInfo.processInfo.environment["X_RUST_LIB_DIR"]
    ?? here.appendingPathComponent("../../target/release").standardized.path

let package = Package(
    name: "XShell",
    platforms: [.macOS("26.0")],
    targets: [
        .target(
            name: "x_ffiFFI",
            path: "Sources/XCoreFFI",
            publicHeadersPath: "include"
        ),
        .executableTarget(
            name: "XShell",
            dependencies: ["x_ffiFFI"],
            path: "Sources/XShell",
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [
                .unsafeFlags([rustLibDir + "/libx_ffi.a"]),
                .linkedFramework("AppKit"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("Carbon"),
                .linkedFramework("IOKit"),
                .linkedFramework("Security"),
                .linkedFramework("ServiceManagement"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("CoreServices"),
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("Vision"),
                .linkedFramework("AVFoundation"),
                .linkedFramework("AVKit"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("CoreText"),
                .linkedFramework("ImageIO"),
                .linkedFramework("CoreAudio"),
                .linkedFramework("CoreLocation"),
                .linkedFramework("CoreWLAN"),
                .linkedLibrary("resolv"),
            ]
        ),
    ]
)
