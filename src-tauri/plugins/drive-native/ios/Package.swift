// swift-tools-version: 5.7

import PackageDescription

let package = Package(
    name: "tauri-plugin-drive-native",
    platforms: [.iOS(.v15)],
    products: [
        .library(name: "tauri-plugin-drive-native", type: .static, targets: ["tauri-plugin-drive-native"]),
    ],
    dependencies: [
        .package(name: "Tauri", path: "../.tauri/tauri-api"),
    ],
    targets: [
        .target(name: "tauri-plugin-drive-native", dependencies: [.byName(name: "Tauri")], path: "Sources"),
    ]
)
