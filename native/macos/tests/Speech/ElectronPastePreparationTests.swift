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

    func testExistingInputRequiresNoSwitches() async {
        let app = App()
        app.needsFocus = false
        app.preparation.begin()
        app.preparation.finish()
        XCTAssertTrue(app.writes.isEmpty)
    }

    func testFallbackUsesReadbackAndRestoresOnlyItsOwnFlag() async throws {
        let app = App()
        app.preparation.begin()
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(app.flags[enhanced], true)
        app.preparation.captured()
        app.preparation.finish()
        app.preparation.finish()
        XCTAssertEqual(app.writes, ["\(manual)=true", "\(enhanced)=true", "\(enhanced)=false"])
    }

    func testReadyOrSwitchedAppSkipsDelayedFallback() async throws {
        let app = App()
        app.flags[manual] = false
        app.preparation.begin()
        app.needsFocus = false
        try await Task.sleep(for: .milliseconds(300))
        app.preparation.finish()
        XCTAssertEqual(app.writes, ["\(manual)=true", "\(manual)=false"])
    }

    func testPreexistingAccessibilityAndCancelledSessionAreUntouched() async throws {
        let enabled = App(), cancelled = App()
        enabled.flags[manual] = true
        enabled.flags[enhanced] = true
        enabled.preparation.begin()
        cancelled.preparation.begin()
        cancelled.preparation.finish()
        try await Task.sleep(for: .milliseconds(300))
        enabled.preparation.finish()
        XCTAssertTrue(enabled.writes.isEmpty)
        XCTAssertEqual(cancelled.writes, ["\(manual)=true"])
    }
}
