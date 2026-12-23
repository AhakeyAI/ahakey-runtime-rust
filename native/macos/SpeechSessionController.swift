import Foundation

@MainActor
protocol SpeechPasteTarget { func isStillFocused() -> Bool }
extension VoicePasteTarget: SpeechPasteTarget {}

/// Session identity, recognition accumulation and final output live on one actor.
/// Audio startup/teardown is delegated to the capture backend; stale completions
/// are delivered to Runtime for retention, never to another session's HUD/input.
@MainActor
final class SpeechSessionController {
    final class Recording {
        let id: String
        let capture: NativeSpeechCapturing
        var accumulator = SpeechTranscriptAccumulator()
        var starting = true
        var finishing = false
        var closed = false
        var requiresReview = false
        var result = ""
        var target: (any SpeechPasteTarget)?
        var outputAttempted = false
        var processing = false
        var cloudResolved = false
        var failureReason: String?
        let holdToRecord: Bool
        var recordingState: VoiceStatusHUDState {
            .init(kind: .recording, title: "录音中", subtitle: holdToRecord ? "松开语音键结束" : "再次按语音键结束")
        }
        var deadline: Task<Void, Never>?
        init(id: String, capture: NativeSpeechCapturing, holdToRecord: Bool) { self.id = id; self.capture = capture; self.holdToRecord = holdToRecord }
    }
    private var sessions: [String: Recording] = [:]
    private(set) var currentID: String?
    private var pastePreparation: ElectronPastePreparation?
    private let emit: (String, String, [String: Any]) -> Void
    private let show: (VoiceStatusHUDState, TimeInterval?, (() -> Bool)?) -> Void
    private let hide: () -> Void
    private let target: () -> (any SpeechPasteTarget)?
    private let paste: (String, any SpeechPasteTarget) -> String
    private let copy: (String) -> Bool

    init(emit: @escaping (String, String, [String: Any]) -> Void,
         show: @escaping (VoiceStatusHUDState, TimeInterval?, (() -> Bool)?) -> Void,
         hide: @escaping () -> Void,
         target: @escaping () -> (any SpeechPasteTarget)?,
         paste: @escaping (String, any SpeechPasteTarget) -> String,
         copy: @escaping (String) -> Bool) {
        self.emit = emit; self.show = show; self.hide = hide
        self.target = target; self.paste = paste; self.copy = copy
    }

    func start(id: String, capture: NativeSpeechCapturing, holdToRecord: Bool = false,
               preparePaste: Bool = false) {
        guard sessions[id] == nil else { return }
        if let currentID, let old = sessions[currentID] {
            if !old.finishing && !old.closed { cancel(id: currentID) }
            if old.closed { sessions.removeValue(forKey: currentID) }
        }
        pastePreparation?.finish()
        pastePreparation = preparePaste ? VoicePasteTarget.prepareForRecording() : nil
        let recording = Recording(id: id, capture: capture, holdToRecord: holdToRecord)
        sessions[id] = recording; currentID = id
        emit("starting", id, [:])
        show(holdToRecord ? .init(kind: .processing, title: "正在启动麦克风", subtitle: "就绪后说话，松开可取消") : .starting, nil, nil)
        Task { [self, recording] in
            do {
                let locale = try await capture.start { [weak self, weak recording] update in
                    Task { @MainActor in
                        guard let recording else { return }
                        self?.recognition(update, for: recording)
                    }
                }
                guard !recording.closed, self.currentID == id else { capture.cancel(); return }
                recording.starting = false
                self.emit("started", id, ["locale": locale])
                self.show(recording.recordingState, nil, nil)
                recording.deadline = Task { [weak self] in
                    do { try await Task.sleep(nanoseconds: 120_000_000_000) } catch { return }
                    self?.stop(id: id)
                }
            } catch {
                guard !recording.closed else { return }
                let code: String
                switch error {
                case NativeSpeechCaptureSession.StartError.offlineUnavailable: code = "VOICE_OFFLINE_UNAVAILABLE"
                case NativeSpeechCaptureSession.StartError.recognizerUnavailable: code = "VOICE_RECOGNIZER_UNAVAILABLE"
                case NativeSpeechCaptureSession.StartError.microphoneUnavailable: code = "VOICE_MICROPHONE_UNAVAILABLE"
                default: code = "VOICE_RECORDING_FAILED"
                }
                self.fail(recording, code: code)
            }
        }
    }

    func stop(id: String) {
        guard let recording = sessions[id], !recording.closed, !recording.finishing else { return }
        if recording.starting { cancel(id: id); return }
        recording.finishing = true
        captureTarget(recording)
        recording.deadline?.cancel()
        emit("finalizing", id, [:])
        if currentID == id { show(.recognizing.showingTranscript(recording.accumulator.transcript), nil, nil) }
        Task { [self, recording] in
            await recording.capture.finish()
            guard !recording.closed else { return }
            recording.deadline = Task { [weak self] in
                do { try await Task.sleep(nanoseconds: UInt64(recording.capture.finalizationTimeout * 1_000_000_000)) } catch { return }
                guard !recording.closed else { return }
                recording.requiresReview = recording.requiresReview || recording.capture.requiresConfirmedEnd
                self?.complete(recording)
            }
        }
    }

    private func recognition(_ update: NativeSpeechRecognitionUpdate, for recording: Recording) {
        guard !recording.closed else { return }
        recording.requiresReview = recording.requiresReview || update.requiresReview
        if let text = update.text, !text.isEmpty {
            let preview = recording.accumulator.apply(text, completion: update.completion)
            emit("partial", recording.id, ["text": preview])
            if currentID == recording.id {
                let state = recording.finishing ? VoiceStatusHUDState.recognizing : recording.recordingState
                show(state.showingTranscript(preview), nil, nil)
            }
        }
        if update.isFinal { complete(recording) }
        else if update.errorDescription != nil {
            if recording.accumulator.transcript.isEmpty { fail(recording, code: "VOICE_RECOGNITION_FAILED") }
            else { complete(recording) }
        }
    }

    private func captureTarget(_ recording: Recording) {
        guard currentID == recording.id else { return }
        recording.target = target()
        if recording.target != nil { pastePreparation?.captured() }
        else { pastePreparation?.finish() }
    }

    private func complete(_ recording: Recording) {
        guard !recording.closed else { return }
        if !recording.finishing { captureTarget(recording) }
        close(recording)
        var result = recording.accumulator.finalization
        if recording.requiresReview, case .ready(let text) = result { result = .review(previous: text, latest: text) }
        switch result {
        case .empty:
            if currentID == recording.id { pastePreparation?.finish() }
            emit("error", recording.id, ["code": "VOICE_NO_SPEECH"])
            if currentID == recording.id { show(.empty, 3, nil) }
        case .review(let previous, let latest):
            if currentID == recording.id { pastePreparation?.finish() }
            recording.requiresReview = true; recording.result = latest
            emit("final", recording.id, ["text": latest, "previousText": previous, "requiresReview": true])
            if currentID == recording.id {
                show(.init(kind: .warning, title: "转写需要核对", subtitle: "已保留前后内容，请在 Studio 中核对", transcript: latest), 5, nil)
            }
        case .ready(let text):
            recording.result = text
            emit("final", recording.id, ["text": text, "requiresReview": false])
            if currentID == recording.id { showCopyable(recording, note: nil) }
        }
        if currentID != recording.id { sessions.removeValue(forKey: recording.id) }
    }

    private func close(_ recording: Recording) {
        recording.closed = true; recording.deadline?.cancel(); recording.deadline = nil
        recording.capture.cancel()
    }
    private func fail(_ recording: Recording, code: String) {
        if currentID == recording.id { pastePreparation?.finish() }
        close(recording)
        emit("error", recording.id, ["code": code])
        if currentID == recording.id {
            show(.init(kind: .warning, title: "语音输入未完成", subtitle: "请在 Studio 查看详情"), 5, nil)
        } else { sessions.removeValue(forKey: recording.id) }
    }
    func cancel(id: String) {
        guard let recording = sessions.removeValue(forKey: id) else { return }
        close(recording); emit("cancelled", id, [:])
        if currentID == id { pastePreparation?.finish(); currentID = nil; hide() }
    }
    func shutdown() {
        pastePreparation?.finish()
        for recording in sessions.values { close(recording) }
        sessions.removeAll(); currentID = nil; hide()
    }
    func insert(id: String) {
        guard currentID == id, let recording = sessions[id], recording.closed,
              !recording.result.isEmpty, !recording.requiresReview, !recording.outputAttempted else { return }
        recording.outputAttempted = true
        defer { pastePreparation?.finish() }
        let result: String
        if let target = recording.target, target.isStillFocused() {
            result = paste(recording.result, target)
        } else { result = "targetChanged" }
        emit("output", id, ["result": result])
        if result == "pasteSent" { show(recording.failureReason.map { .rawWritten(reason: $0) } ?? .done, 3, nil) }
        else { showCopyable(recording, note: "未自动回填，请复制结果") }
    }
    @discardableResult func copyResult(id: String) -> Bool {
        guard currentID == id, let recording = sessions[id], recording.closed,
              !recording.result.isEmpty, !recording.requiresReview, !recording.processing else { return false }
        let copied = copy(recording.result)
        if copied { recording.outputAttempted = true; pastePreparation?.finish() }
        emit("output", id, ["result": copied ? "copied" : "copyFailed"])
        return copied
    }
    func processing(id: String) {
        guard currentID == id, let recording = sessions[id], recording.closed,
              !recording.requiresReview, !recording.outputAttempted, !recording.cloudResolved else { return }
        recording.processing = true
        show(.ahaType, nil, nil)
    }
    func resolve(id: String, text: String, autoInsert: Bool, failure: String?) {
        guard currentID == id, let recording = sessions[id], recording.closed, recording.processing,
              !recording.outputAttempted, !recording.cloudResolved, !text.isEmpty else { return }
        recording.processing = false; recording.cloudResolved = true; recording.result = text
        let messages = ["AHATYPE_TIMEOUT": "云端整理超时，使用本地原文", "AHATYPE_LOGIN_REQUIRED": "请重新登录 AhaType，使用本地原文",
            "AHATYPE_MEMBERSHIP_EXPIRED": "AhaType 服务已到期，使用本地原文", "AHATYPE_QUOTA_EXCEEDED": "AhaType 额度不足，使用本地原文",
            "AHATYPE_ACCOUNT_CHANGED": "账户已变化，使用本地原文", "AHATYPE_MEMBERSHIP_UNKNOWN": "请刷新账户权益，使用本地原文"]
        recording.failureReason = failure.map { messages[$0] ?? "云端整理未完成，使用本地原文" }
        if autoInsert { insert(id: id) } else { showCopyable(recording, note: recording.failureReason) }
    }
    func copiedRetained(id: String, text: String) {
        guard currentID == id, let recording = sessions[id], recording.closed else { return }
        recording.result = text; recording.requiresReview = false; recording.outputAttempted = true
        hide()
    }
    private func showCopyable(_ recording: Recording, note: String?) {
        show(.copyable(recording.result, note: note), nil, { [weak self] in self?.copyResult(id: recording.id) ?? false })
    }
}
