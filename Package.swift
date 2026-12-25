// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "lms-core",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "SharedSpeech", targets: ["SharedSpeech"]),
        .executable(name: "speech-probe", targets: ["speech-probe"]),
    ],
    targets: [
        .target(name: "SharedSpeech"),
        .executableTarget(name: "speech-probe", dependencies: ["SharedSpeech"]),
        .testTarget(name: "SharedSpeechTests", dependencies: ["SharedSpeech"]),
    ]
)
