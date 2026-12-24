import Foundation
import CryptoKit
import IOKit.hid
import Darwin

// Runtime owns this helper's lifetime and its keyboard-scoped Fn mapping.
// HID reports are observed without logging keystrokes.
final class InputMonitor {
    private var manager: IOHIDManager?
    private let fnBridge: HIDFunctionKeyBridge
    private var fnTarget: String?
    private var fnRequest = ""
    private var lastFnState: Data?

    private var devices: [String: String] = [:]
    private var identities: [String: String] = [:]
    private var pressed: [String: [UInt32: UInt64]] = [:]
    private var lastState: Data?
    // The Studio supervisor supplies its own file-drag guide. Standalone
    // deployments still need the first-use macOS prompt.
    private var shouldRequestAccess = ProcessInfo.processInfo.environment["AHAKEY_STUDIO_PERMISSION_GUIDE"] != "1"
    private var timebase = mach_timebase_info_data_t()
    init(journal: URL?) {
        fnBridge = HIDFunctionKeyBridge(journal: journal)
        mach_timebase_info(&timebase)
        _ = fnBridge.reconcile(target: nil)
    }
    func command(_ data: Data) {
        guard data.count <= 1024,
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              Set(object.keys) == ["command", "requestId", "inputDeviceId"],
              let command = object["command"] as? String, ["fnMapping", "shutdown"].contains(command),
              let request = object["requestId"] as? String, UUID(uuidString: request) != nil,
              object["inputDeviceId"] is NSNull || object["inputDeviceId"] is String else { return }
        let target = object["inputDeviceId"] as? String
        guard target == nil || (target!.hasPrefix("hid-") && target!.count <= 128) else { return }
        guard command != "shutdown" || target == nil else { return }
        fnRequest = request; fnTarget = target; synchronizeFn()
        if command == "shutdown" { close(); exit(0) }
    }
    private func synchronizeFn() {
        guard !fnRequest.isEmpty else { return }
        let target = fnTarget.flatMap { devices[$0] == nil ? nil : $0 }
        var status = fnBridge.reconcile(target: target)
        if fnTarget != nil && target == nil && status == "disabled" { status = "deviceUnavailable" }
        let result: [String: Any] = ["requestId": fnRequest, "inputDeviceId": fnTarget as Any? ?? NSNull(), "status": status]
        let encoded = try? JSONSerialization.data(withJSONObject: result, options: .sortedKeys)
        guard encoded != lastFnState else { return }
        lastFnState = encoded; emit("fnMapping", result)
    }

    private func emit(_ type: String, _ data: [String: Any]) {
        guard let bytes = try? JSONSerialization.data(withJSONObject: ["type": type, "data": data], options: [.sortedKeys]) else { return }
        FileHandle.standardOutput.write(bytes)
        FileHandle.standardOutput.write(Data([10]))
    }

    private func state(_ status: String, _ permission: String) {
        let data: [String: Any] = ["status": status, "permission": permission,
            "devices": devices.keys.sorted().map { id in
                ["inputDeviceId": id, "name": devices[id]!, "stableId": identities[id] as Any? ?? NSNull(), "pressedUsages": (pressed[id] ?? [:]).keys.sorted()] as [String: Any]
            }]
        let encoded = try? JSONSerialization.data(withJSONObject: data, options: [.sortedKeys])
        guard encoded != lastState else { return }
        lastState = encoded
        emit("state", data)
    }

    private func identity(_ device: IOHIDDevice) -> (String, String)? {
        guard let name = IOHIDDeviceGetProperty(device, kIOHIDProductKey as CFString) as? String,
              name.lowercased().hasPrefix("ahakey") || name.lowercased().hasPrefix("vibe code") else { return nil }
        var id: UInt64 = 0
        guard IORegistryEntryGetRegistryEntryID(IOHIDDeviceGetService(device), &id) == KERN_SUCCESS else { return nil }
        return ("hid-\(id)", name)
    }

    func attached(_ device: IOHIDDevice) {
        guard let (id, name) = identity(device) else { return }
        devices[id] = name
        // PhysicalDeviceUniqueID identifies the physical keyboard across HID reconnects.
        // Never fall back to the display name or connection-scoped registry entry ID.
        let unique = (IOHIDDeviceGetProperty(device, "PhysicalDeviceUniqueID" as CFString) as? String)
            ?? (IOHIDDeviceGetProperty(device, kIOHIDSerialNumberKey as CFString) as? String)
        if let unique, !unique.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            let vendor = IOHIDDeviceGetProperty(device, kIOHIDVendorIDKey as CFString) as? NSNumber
            let product = IOHIDDeviceGetProperty(device, kIOHIDProductIDKey as CFString) as? NSNumber
            let material = "\(vendor?.stringValue ?? ""):\(product?.stringValue ?? ""):\(unique)"
            identities[id] = SHA256.hash(data: Data(material.utf8)).map { String(format: "%02x", $0) }.joined()
        }
        publishDevices()
    }
    func removed(_ device: IOHIDDevice) {
        guard let (id, _) = identity(device) else { return }
        devices.removeValue(forKey: id)
        identities.removeValue(forKey: id)
        pressed.removeValue(forKey: id)
        publishDevices()
    }
    private func publishDevices() {
        synchronizeFn()
        state(devices.isEmpty ? "deviceUnavailable" : "listening", "granted")
    }

    func receive(_ value: IOHIDValue) {
        let element = IOHIDValueGetElement(value)
        guard IOHIDElementGetUsagePage(element) == 7,
              let (id, name) = identity(IOHIDElementGetDevice(element)), devices[id] != nil else { return }
        let usage = IOHIDElementGetUsage(element)
        guard (4...255).contains(usage) else { return }
        let down = IOHIDValueGetIntegerValue(value) != 0
        let timestamp = IOHIDValueGetTimeStamp(value)
        let previous = pressed[id]?[usage]
        guard down != (previous != nil) else { return }
        var held: Any = NSNull()
        if down {
            pressed[id, default: [:]][usage] = timestamp
        } else {
            pressed[id]?.removeValue(forKey: usage)
            if let previous, timestamp >= previous { held = milliseconds(timestamp - previous) }
        }
        emit("key", ["inputDeviceId": id, "name": name, "usage": usage, "pressed": down,
            "timestampMs": String(UInt64(milliseconds(timestamp))), "heldMs": held])
    }

    private func milliseconds(_ ticks: UInt64) -> Double {
        Double(ticks) * Double(timebase.numer) / Double(timebase.denom) / 1_000_000
    }

    func refresh() {
        defer { synchronizeFn() }
        let access = IOHIDCheckAccess(kIOHIDRequestTypeListenEvent)
        guard access == kIOHIDAccessTypeGranted else {
            close()
            let unknown = access == kIOHIDAccessTypeUnknown
            state(unknown ? "permissionRequired" : "permissionDenied", unknown ? "notDetermined" : "denied")
            if unknown && shouldRequestAccess {
                shouldRequestAccess = false
                _ = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent)
            }
            return
        }
        guard manager == nil else { return }
        let manager = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
        // X1 vendor ID; also verify the product name in every callback.
        IOHIDManagerSetDeviceMatching(manager, [kIOHIDVendorIDKey: 2007] as CFDictionary)
        let context = Unmanaged.passUnretained(self).toOpaque()
        IOHIDManagerRegisterDeviceMatchingCallback(manager, { context, result, _, device in
            guard let context, result == kIOReturnSuccess else { return }
            Unmanaged<InputMonitor>.fromOpaque(context).takeUnretainedValue().attached(device)
        }, context)
        IOHIDManagerRegisterDeviceRemovalCallback(manager, { context, _, _, device in
            guard let context else { return }
            Unmanaged<InputMonitor>.fromOpaque(context).takeUnretainedValue().removed(device)
        }, context)
        IOHIDManagerRegisterInputValueCallback(manager, { context, result, _, value in
            guard let context, result == kIOReturnSuccess else { return }
            Unmanaged<InputMonitor>.fromOpaque(context).takeUnretainedValue().receive(value)
        }, context)
        IOHIDManagerScheduleWithRunLoop(manager, CFRunLoopGetMain(), CFRunLoopMode.defaultMode.rawValue)
        let result = IOHIDManagerOpen(manager, IOOptionBits(kIOHIDOptionsTypeNone))
        guard result == kIOReturnSuccess else {
            IOHIDManagerUnscheduleFromRunLoop(manager, CFRunLoopGetMain(), CFRunLoopMode.defaultMode.rawValue)
            IOHIDManagerClose(manager, IOOptionBits(kIOHIDOptionsTypeNone))
            state("error", "granted")
            return
        }
        self.manager = manager
        for device in IOHIDManagerCopyDevices(manager) as? Set<IOHIDDevice> ?? [] { attached(device) }
        publishDevices()
    }

    func close() {
        fnTarget = nil
        _ = fnBridge.reconcile(target: nil)
        if let manager {
            IOHIDManagerUnscheduleFromRunLoop(manager, CFRunLoopGetMain(), CFRunLoopMode.defaultMode.rawValue)
            IOHIDManagerClose(manager, IOOptionBits(kIOHIDOptionsTypeNone))
        }
        manager = nil
        devices.removeAll()
        identities.removeAll()
        pressed.removeAll()
    }
}

@main enum InputMonitorMain {
    static func main() {
        let arguments = CommandLine.arguments
        let journal = arguments.count == 3 && arguments[1] == "--fn-journal" ? URL(fileURLWithPath: arguments[2]) : nil
        let monitor = InputMonitor(journal: journal)
        // EOF removes owned mappings even when Runtime exits unexpectedly.
        DispatchQueue.global().async {
            var pending = Data()
            while true {
                let bytes = FileHandle.standardInput.availableData
                if bytes.isEmpty { break }
                pending.append(bytes)
                while let newline = pending.firstIndex(of: 10) {
                    let line = Data(pending[..<newline]); pending.removeSubrange(...newline)
                    DispatchQueue.main.async { monitor.command(line) }
                }
                if pending.count > 1024 { break }
            }
            DispatchQueue.main.async { monitor.close(); exit(0) }
        }
        monitor.refresh()
        let timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in monitor.refresh() }
        withExtendedLifetime(timer) { RunLoop.main.run() }
    }
}
