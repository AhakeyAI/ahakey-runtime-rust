import XCTest
@testable import RuntimeSpeech

final class SpeechTranscriptSnapshotTests: XCTestCase {
    func testRevisionsPreserveRepetitionsAndIgnoreBlankInterims() {
        let traces = [
            (["长", "常", "长按", "长按测试"], "长按测试"),
            (["甲", "甲乙", "甲丙乙", "甲丙乙丁", "甲丙乙丁戊", "甲丙乙丁戊己",
              "甲丙乙丁戊己庚", "甲丙乙丁戊己庚辛", "甲丙乙丁戊己庚辛"], "甲丙乙丁戊己庚辛"),
            (["今天晴朗天气很好", "今天晴朗"], "今天晴朗"),
            (["对", "对对，就是这样"], "对对，就是这样"),
            (["第一句。", "第一句。第二句"], "第一句。第二句"),
            (["第一句。", "第一句。第二句", "第一句。第二句。"], "第一句。第二句。"),
            (["已有内容", "  "], "已有内容"),
        ]
        for (partials, expected) in traces {
            let actual = partials.reduce("") { SpeechTranscriptSnapshot.applying($1, to: $0) }
            XCTAssertEqual(actual, expected, String(describing: partials))
        }
    }
}
