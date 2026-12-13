import Foundation

@main enum HIDFunctionKeyBridgeTests {
    final class Keyboard {
        var map: HIDFunctionKeyBridge.Map = []
        var writes = 0
        var readable = true
        var writeSucceeds = true
        func device(_ id: UInt64, _ input: String) -> HIDFunctionKeyBridge.Device {
            .init(id: id, inputIDs: [input], read: { self.readable ? self.map : nil }, write: {
                self.writes += 1
                if self.writeSucceeds { self.map = $0 }
                return self.writeSucceeds
            })
        }
    }
    static func main() {
        let first = Keyboard(), second = Keyboard()
        let unrelated = [HIDFunctionKeyBridge.source: UInt64(7), HIDFunctionKeyBridge.destination: UInt64(8)]
        first.map = [unrelated]
        var saved: HIDFunctionKeyBridge.Ownership?
        var connected = [first.device(1, "hid-1"), second.device(2, "hid-2")]
        let bridge = HIDFunctionKeyBridge(devices: { connected }, boot: "boot", ownership: nil) {
            // Ownership must be persisted before the corresponding OS write.
            if $0?.id == 1 { precondition(!first.map.contains(HIDFunctionKeyBridge.entry)) }
            saved = $0
        }
        precondition(bridge.reconcile(target: "hid-1") == "active")
        precondition(first.map == [unrelated, HIDFunctionKeyBridge.entry] && second.writes == 0)
        precondition(saved?.id == 1)
        precondition(bridge.reconcile(target: "hid-1") == "active" && first.writes == 1)
        precondition(bridge.reconcile(target: "hid-2") == "active")
        precondition(first.map == [unrelated] && second.map == [HIDFunctionKeyBridge.entry])
        precondition(bridge.reconcile(target: nil) == "disabled" && saved == nil && second.map.isEmpty)

        first.map = [HIDFunctionKeyBridge.entry]
        precondition(bridge.reconcile(target: "hid-1") == "conflict")
        precondition(bridge.reconcile(target: nil) == "disabled" && first.map == [HIDFunctionKeyBridge.entry])
        first.map = [unrelated]
        precondition(bridge.reconcile(target: "hid-1") == "active")
        // A new helper after a Runtime/helper crash restores only its entry.
        let recovered = HIDFunctionKeyBridge(devices: { connected }, boot: "boot", ownership: saved) { saved = $0 }
        first.map.append([HIDFunctionKeyBridge.source: 9, HIDFunctionKeyBridge.destination: 10])
        precondition(recovered.reconcile(target: nil) == "disabled")
        precondition(first.map.count == 2 && first.map[0] == unrelated && saved == nil)

        // Stale boot IDs cannot authorize removal on another boot.
        first.map = [HIDFunctionKeyBridge.entry]
        let stale = HIDFunctionKeyBridge(devices: { connected }, boot: "new", ownership: .init(boot: "old", id: 1)) { _ in }
        precondition(stale.reconcile(target: nil) == "disabled")
        precondition(stale.reconcile(target: "hid-1") == "conflict")

        first.map = []
        let failedStore = HIDFunctionKeyBridge(devices: { connected }, boot: "boot", ownership: nil) { _ in throw NSError(domain: "test", code: 1) }
        let writes = first.writes
        precondition(failedStore.reconcile(target: "hid-1") == "storageError" && first.writes == writes)

        let unknown = HIDFunctionKeyBridge(devices: { connected }, boot: "boot", ownership: nil) { saved = $0 }
        precondition(unknown.reconcile(target: "hid-1") == "active")
        first.readable = false
        precondition(unknown.reconcile(target: "hid-2") == "readError" && saved?.id == 1)
        first.readable = true; first.writeSucceeds = false
        precondition(unknown.reconcile(target: nil) == "restoreError" && saved?.id == 1)
        first.writeSucceeds = true
        precondition(unknown.reconcile(target: nil) == "disabled")

        connected = [first.device(1, "hid-1"), second.device(2, "hid-1")]
        precondition(unknown.reconcile(target: "hid-1") == "deviceUnavailable")
        precondition(first.map.isEmpty && second.map.isEmpty)
        print("8 native Fn lease scenarios passed: scope, preservation, conflict, restart, boot identity, durable intent, failed restore, ambiguity.")
    }
}
