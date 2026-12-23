// Ported from macOS Studio e25e23f; adapted for the Runtime-owned speech helper.
import AppKit
import ApplicationServices

/// A confirmed input in the foreground app. Keep the element so that a
/// delayed transcript cannot be pasted into a different field or app.
@MainActor
struct VoicePasteTarget {
    private let pid: pid_t
    private let element: AXUIElement
    private let window: AXUIElement?

    static func prepareForRecording() -> ElectronPastePreparation? {
        guard AXIsProcessTrusted(), let frontmost = NSWorkspace.shared.frontmostApplication,
              let url = frontmost.bundleURL, let bundle = Bundle(url: url),
              bundle.object(forInfoDictionaryKey: "ElectronAsarIntegrity") != nil ||
                FileManager.default.fileExists(atPath: url.appendingPathComponent("Contents/Frameworks/Electron Framework.framework").path)
        else { return nil }

        let app = AXUIElementCreateApplication(frontmost.processIdentifier)
        AXUIElementSetMessagingTimeout(app, 0.15)
        let window = element(kAXFocusedWindowAttribute, of: app)
        let preparation = ElectronPastePreparation(
            needsFocus: {
                guard !frontmost.isTerminated, frontmost.isActive, AXIsProcessTrusted(),
                      window.map({ same($0, element(kAXFocusedWindowAttribute, of: app)) }) ?? true else { return false }
                guard let input = element(kAXFocusedUIElementAttribute, of: app) else { return true }
                AXUIElementSetMessagingTimeout(input, 0.15)
                guard attribute(kAXSubroleAttribute, of: input) as? String != kAXSecureTextFieldSubrole,
                      attribute(kAXEnabledAttribute, of: input) as? Bool != false else { return false }
                return current() == nil
            },
            read: { attribute($0, of: app) as? Bool },
            write: { key, enabled in
                guard !frontmost.isTerminated else { return false }
                let result = AXUIElementSetAttributeValue(app, key as CFString,
                                                          enabled ? kCFBooleanTrue : kCFBooleanFalse)
                // Never log the application, field or transcript.
                let event = "Voice AX: \(key) enabled=\(enabled) status=\(result.rawValue)\n"
                FileHandle.standardError.write(Data(event.utf8))
                return result == .success
            })
        preparation.begin()
        return preparation
    }

    private static func element(_ name: String, of app: AXUIElement) -> AXUIElement? {
        guard let value = attribute(name, of: app), CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return unsafeBitCast(value, to: AXUIElement.self)
    }

    private static func same(_ a: AXUIElement?, _ b: AXUIElement?) -> Bool {
        if let a, let b { return CFEqual(a, b) }
        return a == nil && b == nil
    }

    static func current() -> Self? {
        guard AXIsProcessTrusted(), let frontmost = NSWorkspace.shared.frontmostApplication else { return nil }
        let pid = frontmost.processIdentifier
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, 0.15)
        guard let focused = element(kAXFocusedUIElementAttribute, of: app) else { return nil }
        AXUIElementSetMessagingTimeout(focused, 0.15)
        guard attribute(kAXEnabledAttribute, of: focused) as? Bool != false,
              attribute(kAXSubroleAttribute, of: focused) as? String != kAXSecureTextFieldSubrole,
              let role = attribute(kAXRoleAttribute, of: focused) as? String else { return nil }

        let target = Self(pid: pid, element: focused, window: element(kAXFocusedWindowAttribute, of: app))
        // Terminal emulators accept paste into a focused terminal buffer even
        // when their accessibility text has no writable value.
        let terminals = ["com.apple.Terminal", "com.googlecode.iterm2"]
        if role == kAXTextAreaRole, let identifier = frontmost.bundleIdentifier, terminals.contains(identifier) {
            return target
        }
        if let editable = attribute("AXEditable", of: focused) as? Bool {
            return editable ? target : nil
        }
        guard [kAXTextFieldRole, kAXTextAreaRole, kAXComboBoxRole].contains(role),
              isSettable(kAXValueAttribute, of: focused) || isSettable(kAXSelectedTextAttribute, of: focused) else { return nil }
        return target
    }

    func isStillFocused() -> Bool {
        guard let current = Self.current() else { return false }
        return current.pid == pid && Self.same(current.window, window) && CFEqual(current.element, element)
    }

    private static func attribute(_ name: String, of element: AXUIElement) -> CFTypeRef? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else { return nil }
        return value
    }

    private static func isSettable(_ name: String, of element: AXUIElement) -> Bool {
        var settable = DarwinBoolean(false)
        return AXUIElementIsAttributeSettable(element, name as CFString, &settable) == .success && settable.boolValue
    }
}

/// Enable Electron's accessibility tree *while recording*. Once recording
/// stops only the captured element can receive output. Never search for a
/// replacement input while the recognizer or cloud processor is finishing.
@MainActor
final class ElectronPastePreparation {
    static let manual = "AXManualAccessibility"
    static let enhanced = "AXEnhancedUserInterface"

    private let needsFocus: () -> Bool
    private let read: (String) -> Bool?
    private let write: (String, Bool) -> Bool
    private var owned = [String]()
    private var pending: Task<Void, Never>?

    init(needsFocus: @escaping () -> Bool, read: @escaping (String) -> Bool?,
         write: @escaping (String, Bool) -> Bool) {
        self.needsFocus = needsFocus
        self.read = read
        self.write = write
    }

    func begin() {
        guard needsFocus() else { return }
        enable(Self.manual)
        // Electron may populate its tree asynchronously. Do not block audio
        // startup or call a second AX setter if focus has become available.
        pending = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(180)) } catch { return }
            guard let self, self.needsFocus() else { return }
            self.enable(Self.enhanced)
        }
    }

    private func enable(_ key: String) {
        let original = read(key)
        // Some Electron builds expose AXManualAccessibility as write-only.
        guard original == false || (original == nil && key == Self.manual) else { return }
        let reportedSuccess = write(key, true)
        // AXEnhancedUserInterface can return notImplemented yet read back true.
        if reportedSuccess || read(key) == true { owned.append(key) }
    }

    func captured() {
        pending?.cancel()
        // Keep the tree alive across finalization. Also release it if the
        // helper never receives an insert (review, cancelled cloud work, etc.).
        pending = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(30)) } catch { return }
            self?.finish()
        }
    }

    func finish() {
        pending?.cancel()
        pending = nil
        for key in owned.reversed() where read(key) != false {
            _ = write(key, false)
        }
        owned.removeAll()
    }
}
