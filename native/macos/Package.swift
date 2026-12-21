// swift-tools-version: 5.9
import PackageDescription
let package = Package(name: "RuntimeSpeech", platforms: [.macOS(.v13)], targets: [
    .target(name: "RuntimeSpeech", path: ".", exclude: ["tests", "SpeechHelper.swift", "InputMonitor.swift", "HIDFunctionKeyBridge.swift", "Pairing.m", "SpeechInfo.plist", "Speech.entitlements"], sources: [
        "SpeechSessionController.swift", "SpeechTranscriptSnapshot.swift", "NativeSpeechRecognitionUpdate.swift", "NativeSpeechCaptureSession.swift", "AdaptiveNativeSpeechCaptureSession.swift", "VoicePasteTarget.swift", "VoiceStatusHUDController.swift"]),
    .testTarget(name: "RuntimeSpeechTests", dependencies: ["RuntimeSpeech"], path: "tests/Speech")
])
