import XCTest
@testable import RuntimeSpeech

@MainActor
final class ElectronPastePreparationTests: XCTestCase {
    private let manual = ElectronPastePreparation.manual
    private let enhanced = ElectronPastePreparation.enhanced

    @MainActor
    private final class App {
        var needsFocus = true
        var flags = [ElectronPastePreparation.enhanced: false]
        var writes = [String]()
        lazy var preparation = ElectronPastePreparation(
            needsFocus: { [unowned self] in needsFocus },
            read: { [unowned self] in flags[$0] },
            write: { [unowned self] key, enabled in
                writes.append("\(key)=\(enabled)")
                if flags[key] != nil { flags[key] = enabled }
                // Codex may update the flag despite returning an AX error.
                return false
            })
    }

    func testOnlyOwnedAccessibilityFlagsAreRestoredAcrossFocusAndCancellation() async throws {
        let ready = App(), delayed = App(), switched = App(), enabled = App(), cancelled = App()
        ready.needsFocus = false
        switched.flags[manual] = false
        enabled.flags[manual] = true
        enabled.flags[enhanced] = true
        for app in [ready, delayed, switched, enabled, cancelled] {
            app.preparation.begin()
        }
        ready.preparation.finish()
        switched.needsFocus = false
        cancelled.preparation.finish()
        try await Task.sleep(for: .milliseconds(300))

        XCTAssertEqual(delayed.flags[enhanced], true)
        delayed.preparation.captured()
        delayed.preparation.finish()
        delayed.preparation.finish()
        switched.preparation.finish()
        enabled.preparation.finish()
        XCTAssertTrue(ready.writes.isEmpty)
        XCTAssertTrue(enabled.writes.isEmpty)
        XCTAssertEqual(delayed.writes, ["\(manual)=true", "\(enhanced)=true", "\(enhanced)=false"])
        XCTAssertEqual(switched.writes, ["\(manual)=true", "\(manual)=false"])
        XCTAssertEqual(cancelled.writes, ["\(manual)=true"])
    }
}
