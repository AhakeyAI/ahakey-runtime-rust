import Foundation
import IOKit.hidsystem
import Darwin

/// Adds only the selected keyboard's F19→Fn entry. User-owned source mappings
/// are never replaced. The durable intent precedes the OS write.
final class HIDFunctionKeyBridge {
    typealias Map = [[String: UInt64]]
    struct Device {
        let id: UInt64
        let inputIDs: Set<String>
        let read: () -> Map?
        let write: (Map) -> Bool
    }
    struct Ownership: Codable { let boot: String; let id: UInt64 }
    static let source = "HIDKeyboardModifierMappingSrc"
    static let destination = "HIDKeyboardModifierMappingDst"
    static let f19: UInt64 = 0x000000070000006E
    static let fn: UInt64 = 0x000000FF00000003
    static let entry = [source: f19, destination: fn]
    private let devices: () -> [Device]
    private let persist: (Ownership?) throws -> Void
    private let boot: String?
    private var owned: UInt64?
    private var invalidJournal = false

    init(devices: @escaping () -> [Device], boot: String?, ownership: Ownership?,
         persist: @escaping (Ownership?) throws -> Void) {
        self.devices = devices; self.boot = boot; self.persist = persist
        if let boot, ownership?.boot == boot { owned = ownership?.id }
    }
    convenience init(journal: URL?) {
        var previous: Ownership?
        var invalid = journal == nil
        if let journal, FileManager.default.fileExists(atPath: journal.path) {
            do { previous = try JSONDecoder().decode(Ownership.self, from: Data(contentsOf: journal)) }
            catch { invalid = true }
        }
        self.init(devices: Self.keyboards, boot: Self.bootSession(), ownership: previous) { ownership in
            guard let journal else { throw NSError(domain: "FnMapping", code: 1) }
            if let ownership {
                try JSONEncoder().encode(ownership).write(to: journal, options: .atomic)
            } else if FileManager.default.fileExists(atPath: journal.path) {
                try FileManager.default.removeItem(at: journal)
            }
        }
        invalidJournal = invalid
    }
    private func save(_ id: UInt64?) -> Bool {
        guard let boot else { return false }
        do { try persist(id.map { Ownership(boot: boot, id: $0) }); owned = id; return true }
        catch { return false }
    }
    /// Serialized on the helper main run loop. Unknown and ambiguous identities
    /// restore the previous lease before returning unavailable.
    func reconcile(target: String?) -> String {
        guard !invalidJournal, boot != nil else { return "storageError" }
        let connected = devices()
        let candidates = target.map { id in connected.filter { $0.inputIDs.contains(id) } } ?? []
        let selected = candidates.count == 1 ? candidates[0] : nil
        if let owned, owned != selected?.id {
            if let device = connected.first(where: { $0.id == owned }) {
                guard let mappings = device.read() else { return "readError" }
                if mappings.contains(Self.entry) {
                    guard device.write(mappings.filter { $0 != Self.entry }),
                          let actual = device.read(), !actual.contains(Self.entry) else { return "restoreError" }
                }
            }
            guard save(nil) else { return "storageError" }
        }
        guard let target else { return "disabled" }
        guard !target.isEmpty, let selected else { return "deviceUnavailable" }
        guard let mappings = selected.read() else { return "readError" }
        if owned == selected.id, mappings.contains(Self.entry) { return "active" }
        if owned == selected.id, !save(nil) { return "storageError" }
        guard !mappings.contains(where: { $0[Self.source] == Self.f19 }) else { return "conflict" }
        guard save(selected.id) else { return "storageError" }
        guard selected.write(mappings + [Self.entry]), let actual = selected.read(), actual.contains(Self.entry) else {
            // Retain ownership when the outcome is unknown, so next launch can restore.
            if let actual = selected.read(), !actual.contains(Self.entry) { _ = save(nil) }
            return "writeError"
        }
        return "active"
    }
    private static func bootSession() -> String? {
        var bytes = [CChar](repeating: 0, count: 64); var count = bytes.count
        guard sysctlbyname("kern.bootsessionuuid", &bytes, &count, nil, 0) == 0,
              count > 1, count <= bytes.count else { return nil }
        return bytes.withUnsafeBufferPointer { $0.baseAddress.map(String.init(cString:)) }
    }
    private static func keyboards() -> [Device] {
        let system = IOHIDEventSystemClientCreateSimpleClient(kCFAllocatorDefault)
        let services = IOHIDEventSystemClientCopyServices(system) as? [IOHIDServiceClient] ?? []
        return services.compactMap { service in
            func property(_ key: String) -> CFTypeRef? { IOHIDServiceClientCopyProperty(service, key as CFString) }
            func number(_ key: String) -> Int? { (property(key) as? NSNumber)?.intValue }
            guard number("VendorID") == 0x07D7, number("ProductID") == 0,
                  number("PrimaryUsagePage") == 1, number("PrimaryUsage") == 6,
                  property("Transport") as? String == "Bluetooth Low Energy",
                  let name = property("Product") as? String,
                  name.lowercased().hasPrefix("ahakey") || name.lowercased().hasPrefix("vibe code"),
                  let id = (IOHIDServiceClientGetRegistryID(service) as? NSNumber)?.uint64Value else { return nil }
            // IOHIDManager and the event-system service can expose different
            // registry nodes for one keyboard. Only an exact ancestor match is accepted.
            var ids: Set<String> = ["hid-\(id)"]
            var entry = IOServiceGetMatchingService(kIOMainPortDefault, IORegistryEntryIDMatching(id))
            for _ in 0..<16 {
                if entry == 0 { break }
                var ancestorID: UInt64 = 0
                if IORegistryEntryGetRegistryEntryID(entry, &ancestorID) == KERN_SUCCESS { ids.insert("hid-\(ancestorID)") }
                var parent: io_registry_entry_t = 0
                let result = IORegistryEntryGetParentEntry(entry, kIOServicePlane, &parent)
                IOObjectRelease(entry); entry = result == KERN_SUCCESS ? parent : 0
            }
            if entry != 0 { IOObjectRelease(entry) }
            return Device(id: id, inputIDs: ids, read: {
                withExtendedLifetime(system) {
                    guard let value = property("UserKeyMapping"), !(value is NSNull) else { return [] }
                    return value as? Map
                }
            }, write: { value in
                withExtendedLifetime(system) { IOHIDServiceClientSetProperty(service, "UserKeyMapping" as CFString, value as CFArray) }
            })
        }
    }
}
