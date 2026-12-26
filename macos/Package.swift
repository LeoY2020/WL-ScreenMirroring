// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "WLMirroring",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "WLMirroring", targets: ["WLMirroring"])
    ],
    targets: [
        .executableTarget(
            name: "WLMirroring",
            path: "Sources/WLMirroring",
            // ScreenCaptureKit / VideoToolbox 的回调都是 C 风格，工程内保持 Swift 5 语言模式，
            // 代码本身已按 Swift 6 并发规则组织（UI 只在主线程，网络只在自建队列）。
            swiftSettings: [.swiftLanguageMode(.v5)]
        )
    ]
)
