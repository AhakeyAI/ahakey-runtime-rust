import AppKit
import AVFoundation
import Speech
import ApplicationServices

// Runtime owns stdin and all durable state. Audio and transcripts stay in memory.
@MainActor
final class SpeechHelper {
    private let hud = VoiceStatusHUDController()
    private lazy var sessions = SpeechSessionController(
        emit: { [weak self] type, id, fields in self?.emit(type, fields.merging(["sessionId": id]) { _, new in new }) },
        show: { [weak self] state, delay, copy in self?.hud.show(state, autoHideAfter: delay, copyTranscript: copy) },
        hide: { [weak self] in self?.hud.hide() },
        target: { VoicePasteTarget.current() },
        paste: { text, target in Self.insert(text, target: target) },
        copy: Self.copy)
    func prepare() { hud.prepare() }
    private func emit(_ type: String, _ fields: [String: Any] = [:]) {
        var value = fields; value["type"] = type
        guard let data = try? JSONSerialization.data(withJSONObject: value) else { return }
        FileHandle.standardOutput.write(data); FileHandle.standardOutput.write(Data([10]))
    }
    private func microphoneStatus() -> String {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: return "granted"
        case .notDetermined: return "notDetermined"
        default: return "denied"
        }
    }
    private func speechStatus() -> String {
        switch SFSpeechRecognizer.authorizationStatus() {
        case .authorized: return "granted"
        case .notDetermined: return "notDetermined"
        default: return "denied"
        }
    }
    func permissions() {
        emit("permissions", ["microphone": microphoneStatus(), "speech": speechStatus(),
                             "accessibility": AXIsProcessTrusted(), "supportsProcessedText": true])
    }
    private func requestPermissions() {
        AVCaptureDevice.requestAccess(for: .audio) { _ in
            SFSpeechRecognizer.requestAuthorization { _ in
                DispatchQueue.main.async {
                    // Managed Studio asks for Accessibility separately, using
                    // the supervisor's file URL in the system permission list.
                    if ProcessInfo.processInfo.environment["AHAKEY_STUDIO_PERMISSION_GUIDE"] != "1" {
                        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
                        _ = AXIsProcessTrustedWithOptions(options)
                    }
                    self.permissions()
                }
            }
        }
    }
    func command(_ value: [String: Any]) {
        guard let name = value["command"] as? String else { return }
        if name == "permissions" { requestPermissions(); return }
        if name == "refresh" { permissions(); return }
        if name == "copyText", let id = value["requestId"] as? String, let text = value["text"] as? String {
            let copied = Self.copy(text)
            if copied, let session = value["sessionId"] as? String { sessions.copiedRetained(id: session, text: text) }
            emit("copyReceipt", ["requestId": id, "copied": copied]); return
        }
        guard let id = value["sessionId"] as? String else { return }
        switch name {
        case "start":
            guard let locale = value["locale"] as? String else { return }
            permissions()
            guard microphoneStatus() == "granted", speechStatus() == "granted" else {
                emit("error", ["sessionId": id, "code": "VOICE_PERMISSION_REQUIRED"]); return
            }
            sessions.start(id: id, capture: AdaptiveNativeSpeechCaptureSession(localeIdentifier: locale,
                onDeviceOnly: value["onDeviceOnly"] as? Bool ?? false), holdToRecord: value["gesture"] as? String == "longPress",
                preparePaste: value["autoInsert"] as? Bool == true)
        case "stop": sessions.stop(id: id)
        case "cancel": sessions.cancel(id: id)
        case "copy": sessions.copyResult(id: id)
        case "insert": sessions.insert(id: id)
        case "processing": sessions.processing(id: id)
        case "resolve":
            guard let text = value["text"] as? String else { return }
            sessions.resolve(id: id, text: text, autoInsert: value["autoInsert"] as? Bool ?? false, failure: value["failure"] as? String)
        default: break
        }
    }
    func shutdown() { sessions.shutdown() }
    private static func copy(_ text: String) -> Bool {
        guard !text.isEmpty else { return false }
        NSPasteboard.general.clearContents()
        return NSPasteboard.general.setString(text, forType: .string)
    }
    private static func insert(_ transcript: String, target: any SpeechPasteTarget) -> String {
        guard AXIsProcessTrusted() else { return "permissionRequired" }
        guard target.isStillFocused() else { return "targetChanged" }
        guard let down = CGEvent(keyboardEventSource: nil, virtualKey: 9, keyDown: true),
              let up = CGEvent(keyboardEventSource: nil, virtualKey: 9, keyDown: false) else {
            return "insertFailed"
        }
        let pasteboard = NSPasteboard.general
        let oldItems: [[NSPasteboard.PasteboardType: Data]] = (pasteboard.pasteboardItems ?? []).map { item in
            Dictionary(uniqueKeysWithValues: item.types.compactMap { type in item.data(forType: type).map { (type, $0) } })
        }
        func restoreClipboard() {
            let items = oldItems.map { fields -> NSPasteboardItem in
                let item = NSPasteboardItem(); for (type, data) in fields { item.setData(data, forType: type) }; return item
            }
            pasteboard.clearContents(); pasteboard.writeObjects(items)
        }
        pasteboard.clearContents()
        guard pasteboard.setString(transcript, forType: .string) else {
            restoreClipboard()
            return "insertFailed"
        }
        let changeCount = pasteboard.changeCount
        // Taking a pasteboard snapshot can invoke lazy data providers.
        guard target.isStillFocused() else {
            if pasteboard.changeCount == changeCount { restoreClipboard() }
            return "targetChanged"
        }
        down.flags = .maskCommand; up.flags = .maskCommand
        down.post(tap: .cghidEventTap); up.post(tap: .cghidEventTap)
        // Posting the event is observable; acceptance by another app is not.

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
            guard pasteboard.changeCount == changeCount else { return }
            restoreClipboard()
        }
        return "pasteSent"
    }
}

@main
struct SpeechHelperMain {
    @MainActor static func main() {
        let application = NSApplication.shared
        application.setActivationPolicy(.accessory)
        let helper = SpeechHelper()
        helper.permissions()
        if CommandLine.arguments.contains("--status") { return }
        helper.prepare()
        DispatchQueue.global(qos: .userInitiated).async {
            while let line = readLine() {
                guard line.utf8.count <= 262_144, let data = line.data(using: .utf8),
                      let command = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { continue }
                DispatchQueue.main.async { helper.command(command) }
            }
            DispatchQueue.main.async { helper.shutdown(); application.terminate(nil) }
        }
        application.run()
    }
}
