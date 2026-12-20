import AppKit
import XCTest
@testable import RuntimeSpeech

private final class Capture: NativeSpeechCapturing {
    var callback: ((NativeSpeechRecognitionUpdate) -> Void)?
    var cancellations = 0
    var blocked = false
    var continuation: CheckedContinuation<String, Error>?
    var finalizationTimeout: TimeInterval = 10
    var requiresConfirmedEnd = false
    func start(onRecognition: @escaping (NativeSpeechRecognitionUpdate) -> Void) async throws -> String {
        callback = onRecognition
        if blocked { return try await withCheckedThrowingContinuation { continuation = $0 } }
        return "zh-CN"
    }
    func finish() async {}
    func cancel() { cancellations += 1 }
}
@MainActor private final class Target: SpeechPasteTarget {
    var focused = true
    func isStillFocused() -> Bool { focused }
}
@MainActor private final class Fixture {
    var events: [(String, String, [String: Any])] = []
    var states: [VoiceStatusHUDState] = []
    var currentTarget: Target? = Target()
    var pasted: [String] = []
    var copied: [String] = []
    var onFinal: ((String) -> Void)?
    lazy var controller = SpeechSessionController(emit: { event, id, payload in
        self.events.append((event, id, payload))
        if event == "final" { self.onFinal?(id) }
    },
        show: { state, _, _ in self.states.append(state) }, hide: {}, target: { self.currentTarget },
        paste: { text, _ in self.pasted.append(text); return "pasteSent" },
        copy: { self.copied.append($0); return true })
    func drain() async { for _ in 0..<50 { await Task.yield() } }
    func start(_ id: String, _ capture: Capture) async { controller.start(id: id, capture: capture); await drain() }
    func update(_ capture: Capture, _ update: NativeSpeechRecognitionUpdate) async { capture.callback?(update); await drain() }
}

@MainActor final class SpeechSessionControllerTests: XCTestCase {
    func testCloudResultReplacesOriginalAndPastesOnlyOnce() async {
        let f = Fixture(), capture = Capture(); await f.start("cloud", capture)
        f.controller.stop(id: "cloud"); await f.update(capture, .init(text: "original", isFinal: true))
        f.controller.processing(id: "cloud")
        XCTAssertFalse(f.controller.copyResult(id: "cloud"))
        f.controller.resolve(id: "cloud", text: "processed", autoInsert: true, failure: nil)
        f.controller.resolve(id: "cloud", text: "late", autoInsert: true, failure: nil)
        f.controller.insert(id: "cloud")
        XCTAssertEqual(f.pasted, ["processed"])
    }
    func testCloudTimeoutWritesOriginalAndExplainsFallback() async {
        let f = Fixture(), capture = Capture(); await f.start("cloud", capture)
        f.controller.stop(id: "cloud"); await f.update(capture, .init(text: "original", isFinal: true))
        f.controller.processing(id: "cloud")
        f.controller.resolve(id: "cloud", text: "original", autoInsert: true, failure: "AHATYPE_TIMEOUT")
        XCTAssertEqual(f.pasted, ["original"])
        XCTAssertEqual(f.states.last, .rawWritten(reason: "云端整理超时，使用本地原文"))
    }
    func testCloudCompletionRechecksTargetAndOffersProcessedCopy() async {
        let f = Fixture(), capture = Capture(); await f.start("cloud", capture)
        f.controller.stop(id: "cloud"); await f.update(capture, .init(text: "original", isFinal: true))
        f.controller.processing(id: "cloud"); f.currentTarget?.focused = false
        f.controller.resolve(id: "cloud", text: "processed", autoInsert: true, failure: nil)
        XCTAssertTrue(f.pasted.isEmpty)
        XCTAssertTrue(f.controller.copyResult(id: "cloud")); XCTAssertEqual(f.copied, ["processed"])
    }
    func testOldCloudCompletionDoesNotReplaceNewRecording() async {
        let f = Fixture(), capture = Capture(); await f.start("old", capture)
        f.controller.stop(id: "old"); await f.update(capture, .init(text: "original", isFinal: true))
        f.controller.processing(id: "old"); await f.start("new", Capture())
        let count = f.states.count
        f.controller.resolve(id: "old", text: "late", autoInsert: true, failure: nil)
        XCTAssertTrue(f.pasted.isEmpty); XCTAssertEqual(f.states.count, count)
        XCTAssertEqual(f.controller.currentID, "new"); f.controller.shutdown()
    }
    func testCloudWithoutAutoInsertKeepsResultForCopy() async {
        let f = Fixture(), capture = Capture(); await f.start("cloud", capture)
        f.controller.stop(id: "cloud"); await f.update(capture, .init(text: "original", isFinal: true))
        f.controller.processing(id: "cloud")
        f.controller.resolve(id: "cloud", text: "processed", autoInsert: false, failure: nil)
        XCTAssertTrue(f.pasted.isEmpty); XCTAssertEqual(f.states.last?.kind, .copyable)
        XCTAssertTrue(f.controller.copyResult(id: "cloud")); XCTAssertEqual(f.copied, ["processed"])
    }
    func testHoldGestureUsesReleaseInstruction() async {
        let f = Fixture(), capture = Capture()
        f.controller.start(id: "hold", capture: capture, holdToRecord: true); await f.drain()
        XCTAssertEqual(f.states.last?.subtitle, "松开语音键结束")
        f.controller.shutdown()
    }
    func testColdStartupCancellationCannotReviveAndShowsFeedbackImmediately() async {
        let f = Fixture(), capture = Capture(); capture.blocked = true
        await f.start("a", capture)
        XCTAssertEqual(f.states.first, .starting)
        XCTAssertNotNil(capture.continuation)
        f.controller.stop(id: "a")
        capture.continuation?.resume(returning: "zh-CN"); await f.drain()
        XCTAssertNil(f.controller.currentID)
        XCTAssertFalse(f.events.contains { $0.0 == "started" })
        XCTAssertGreaterThan(capture.cancellations, 0)
    }
    func testDisjointPhrasesAndRepeatedWordsArePreserved() async {
        let f = Fixture(), capture = Capture(); await f.start("a", capture)
        await f.update(capture, .init(text: "Yes", isFinal: false, completion: .init(audio: .init(start: 0, duration: 1)!)))
        await f.update(capture, .init(text: "Yes", isFinal: true, completion: .init(audio: .init(start: 4, duration: 1)!)))
        XCTAssertEqual(f.events.last { $0.0 == "final" }?.2["text"] as? String, "Yes Yes")
    }
    func testTargetIsCapturedAtStopAndOutputIsSentOnlyOnce() async {
        let f = Fixture(), capture = Capture(); await f.start("a", capture)
        let stopTarget = Target(); f.currentTarget = stopTarget
        f.controller.stop(id: "a"); await f.drain()
        await f.update(capture, .init(text: "hello", isFinal: true))
        f.controller.insert(id: "a"); f.controller.insert(id: "a")
        XCTAssertEqual(f.pasted, ["hello"])
    }
    func testChangedOrMissingEditableTargetRetainsCopyableResult() async {
        let f = Fixture(), capture = Capture(); await f.start("a", capture)
        f.controller.stop(id: "a"); f.currentTarget?.focused = false
        await f.update(capture, .init(text: "retained", isFinal: true))
        f.controller.insert(id: "a")
        XCTAssertTrue(f.pasted.isEmpty)
        XCTAssertEqual(f.events.last?.2["result"] as? String, "targetChanged")
        XCTAssertEqual(f.states.last?.kind, .copyable)
        XCTAssertTrue(f.controller.copyResult(id: "a"))
        XCTAssertEqual(f.copied, ["retained"])
    }
    func testOldFinishingSessionNeverReplacesNewHUDOrPastes() async {
        let f = Fixture(), old = Capture(), next = Capture(); await f.start("old", old)
        f.controller.stop(id: "old"); await f.drain()
        await f.start("next", next)
        let count = f.states.count
        await f.update(old, .init(text: "old result", isFinal: true))
        f.controller.insert(id: "old")
        XCTAssertEqual(f.controller.currentID, "next")
        XCTAssertEqual(f.states.count, count)
        XCTAssertTrue(f.pasted.isEmpty)
        XCTAssertEqual(f.events.last?.1, "old")
        XCTAssertEqual(f.events.last?.0, "final")
        f.controller.shutdown()
    }
    func testAmbiguousRevisionKeepsBothTextsAndRequiresExplicitReview() async {
        let f = Fixture(), capture = Capture(); await f.start("a", capture)
        await f.update(capture, .init(text: "first", isFinal: false, completion: .init(audio: .init(start: 0, duration: 2)!)))
        await f.update(capture, .init(text: "revision", isFinal: true))
        let final = f.events.last { $0.0 == "final" }
        XCTAssertEqual(final?.2["previousText"] as? String, "first")
        XCTAssertEqual(final?.2["text"] as? String, "revision")
        XCTAssertEqual(final?.2["requiresReview"] as? Bool, true)
        f.controller.insert(id: "a")
        XCTAssertFalse(f.controller.copyResult(id: "a"))
        XCTAssertTrue(f.pasted.isEmpty)
    }
    func testReviewedCopyUpdatesCurrentCopyWithoutAuthorizingAutomaticPaste() async {
        let f = Fixture(), capture = Capture(); await f.start("a", capture)
        await f.update(capture, .init(text: "uncertain", isFinal: true, requiresReview: true))
        f.controller.copiedRetained(id: "a", text: "reviewed words")
        XCTAssertTrue(f.controller.copyResult(id: "a"))
        XCTAssertEqual(f.copied, ["reviewed words"])
        f.controller.insert(id: "a"); XCTAssertTrue(f.pasted.isEmpty)
    }
    func testUnconfirmedAnalyzerEndPreservesTextForReview() async throws {
        let f = Fixture(), capture = Capture(); capture.requiresConfirmedEnd = true; capture.finalizationTimeout = 0.01
        await f.start("a", capture)
        await f.update(capture, .init(text: "usable words", isFinal: false))
        let final = expectation(description: "Session a retains its unconfirmed transcript")
        f.onFinal = { id in
            if id == "a" { final.fulfill() }
        }
        f.controller.stop(id: "a")
        await fulfillment(of: [final], timeout: 2)
        let payload = try XCTUnwrap(f.events.last { $0.0 == "final" && $0.1 == "a" }?.2)
        XCTAssertEqual(payload["text"] as? String, "usable words")
        XCTAssertEqual(payload["requiresReview"] as? Bool, true)
    }
    func testDuplicateFinalAndCallbacksAfterCancelAreIgnored() async {
        let f = Fixture(), capture = Capture(); await f.start("a", capture)
        await f.update(capture, .init(text: "first", isFinal: true))
        await f.update(capture, .init(text: "duplicate", isFinal: true))
        XCTAssertEqual(f.events.filter { $0.0 == "final" }.count, 1)
        f.controller.cancel(id: "a")
        let count = f.events.count
        await f.update(capture, .init(text: "late", isFinal: true))
        XCTAssertEqual(f.events.count, count)
    }
    func testCapsuleMatchesNativeWidthAndThreeLineLimitWithoutActivation() {
        _ = NSApplication.shared
        let panel = NonActivatingVoiceHUDPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        let hud = VoiceStatusHUDController(makePanel: { panel })
        hud.prepare()
        XCTAssertFalse(panel.isVisible)
        XCTAssertFalse(panel.canBecomeKey); XCTAssertFalse(panel.canBecomeMain)
        XCTAssertEqual(VoiceStatusHUDState.starting.contentSize, NSSize(width: 360, height: 58))
        let long = VoiceStatusHUDState.recording.showingTranscript(String(repeating: "长停顿后仍然保留文字 ", count: 100))
        XCTAssertEqual(long.contentSize.width, 360)
        XCTAssertLessThanOrEqual(long.contentSize.height, 120)
        XCTAssertGreaterThan(long.contentSize.height, 58)
    }
}
