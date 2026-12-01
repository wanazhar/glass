import AVFoundation
import Speech
import SwiftUI

/// Speaks a reply with the on-device synthesizer.
///
/// Marble never sends audio to a provider: the host only shapes the text (no
/// code fences, no markup), and the phone speaks it locally.
@MainActor
final class MarbleSpeaker {
    private let synthesizer = AVSpeechSynthesizer()

    func speak(_ text: String, rate: Float) {
        guard !text.isEmpty else { return }
        synthesizer.stopSpeaking(at: .immediate)
        let utterance = AVSpeechUtterance(string: text)
        // The host stores 0.2–0.8; AVSpeechUtterance wants a fraction of its
        // default rate, so a 0.5 preference speaks at the natural pace.
        let scale = max(0.5, min(1.7, Double(rate) / 0.5))
        utterance.rate = min(
            AVSpeechUtteranceMaximumSpeechRate,
            max(
                AVSpeechUtteranceMinimumSpeechRate,
                AVSpeechUtteranceDefaultSpeechRate * Float(scale)
            )
        )
        utterance.voice = AVSpeechSynthesisVoice(
            language: Locale.current.language.languageCode?.identifier ?? "en-US"
        )
        synthesizer.speak(utterance)
    }

    func stop() {
        synthesizer.stopSpeaking(at: .immediate)
    }
}

/// Turns speech into a message without leaving the device.
///
/// On-device recognition is required: if the device cannot recognize offline,
/// dictation stays off instead of quietly uploading audio.
@MainActor
final class MarbleDictation: ObservableObject {
    @Published private(set) var isRecording = false
    @Published private(set) var isFinishing = false
    @Published private(set) var transcript = ""
    @Published private(set) var levels: [CGFloat] = []
    @Published var errorMessage: String?

    private let recognizer = SFSpeechRecognizer(locale: Locale.current)
    private let engine = AVAudioEngine()
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var recordingID: UUID?
    private var tapInstalled = false
    private var finishTimeout: Task<Void, Never>?
    private var onFinished: ((String) -> Void)?
    #if DEBUG && targetEnvironment(simulator)
    private var fixtureTask: Task<Void, Never>?
    #endif

    func begin() {
        guard recordingID == nil else { return }
        let id = UUID()
        recordingID = id
        transcript = ""
        levels = []
        errorMessage = nil
        #if DEBUG && targetEnvironment(simulator)
        let arguments = ProcessInfo.processInfo.arguments
        if arguments.contains("-MarbleUITestFixture"), arguments.contains("-MarbleUITestVoiceNoInput") {
            failForMissingInput()
            return
        }
        if arguments.contains("-MarbleUITestFixture"), arguments.contains("-MarbleUITestVoiceLevels") {
            isRecording = true
            fixtureTask = Task { [weak self] in
                let amplitudes: [Float] = [0.015, 0.06, 0.24, 0.12, 0.02, 0.08, 0.28, 0.18, 0.04, 0.01]
                var index = 0
                while !Task.isCancelled, self?.recordingID == id {
                    let amplitude = amplitudes[index % amplitudes.count]
                    let level = [amplitude, -amplitude].withUnsafeBufferPointer(MarbleVoiceLevel.normalized)
                    self?.appendLevel(level)
                    if index == amplitudes.count {
                        self?.transcript = "Please summarize"
                    }
                    index += 1
                    try? await Task.sleep(for: .milliseconds(80))
                }
            }
            return
        }
        #endif
        SFSpeechRecognizer.requestAuthorization { [weak self] status in
            Task { @MainActor in
                guard let self, self.recordingID == id else { return }
                guard status == .authorized else {
                    self.errorMessage = "Speech recognition needs permission in Settings."
                    self.stop()
                    return
                }
                guard await AVAudioApplication.requestRecordPermission() else {
                    guard self.recordingID == id else { return }
                    self.errorMessage = "Microphone access needs permission in Settings."
                    self.stop()
                    return
                }
                guard self.recordingID == id else { return }
                self.startEngine(id: id)
            }
        }
    }

    private func startEngine(id: UUID) {
        guard let recognizer, recognizer.isAvailable else {
            errorMessage = "Speech recognition is not available right now."
            stop()
            return
        }
        guard recognizer.supportsOnDeviceRecognition else {
            errorMessage = "This device has no offline recognizer, so dictation stays off."
            stop()
            return
        }
        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.record, mode: .measurement, options: .duckOthers)
            try session.setActive(true, options: .notifyOthersOnDeactivation)

            let request = SFSpeechAudioBufferRecognitionRequest()
            request.shouldReportPartialResults = true
            request.requiresOnDeviceRecognition = true

            let input = engine.inputNode
            let format = input.outputFormat(forBus: 0)
            guard format.channelCount > 0, format.sampleRate > 0 else {
                failForMissingInput()
                return
            }
            input.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak self] buffer, _ in
                request.append(buffer)
                guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
                let level = MarbleVoiceLevel.normalized(
                    samples: UnsafeBufferPointer(start: samples, count: Int(buffer.frameLength))
                )
                Task { @MainActor [weak self] in
                    guard let self, self.recordingID == id else { return }
                    self.appendLevel(level)
                }
            }
            tapInstalled = true
            engine.prepare()
            try engine.start()
            self.request = request
            isRecording = true
            task = recognizer.recognitionTask(with: request) { [weak self] result, error in
                Task { @MainActor in
                    guard let self, self.recordingID == id else { return }
                    if let result {
                        self.transcript = result.bestTranscription.formattedString
                    }
                    if error != nil || (result?.isFinal ?? false) {
                        self.completeRecognition()
                    }
                }
            }
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error, fallback: "Couldn’t start dictation. Try again.")
            stop()
        }
    }

    private func failForMissingInput() {
        errorMessage = "No microphone input is available."
        stop()
    }

    private func appendLevel(_ level: CGFloat) {
        levels = Array(levels.suffix(22)) + [level]
    }

    func finish(_ completion: @escaping (String) -> Void) {
        guard isRecording, !isFinishing, let id = recordingID else { return }
        isFinishing = true
        onFinished = completion
        finishTimeout = Task { [weak self] in
            try? await Task.sleep(for: .seconds(1))
            guard !Task.isCancelled, self?.recordingID == id else { return }
            self?.completeRecognition()
        }
        #if DEBUG && targetEnvironment(simulator)
        if let fixtureTask {
            fixtureTask.cancel()
            self.fixtureTask = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(150))
                guard !Task.isCancelled, let self, self.recordingID == id else { return }
                self.transcript = "Please summarize the workspace results."
                self.completeRecognition()
            }
            return
        }
        #endif
        endAudio()
    }

    private func completeRecognition() {
        let completion = onFinished
        let text = transcript
        stop()
        completion?(text)
    }

    private func endAudio() {
        engine.stop()
        if tapInstalled {
            engine.inputNode.removeTap(onBus: 0)
            tapInstalled = false
        }
        request?.endAudio()
        request = nil
    }

    func stop() {
        guard recordingID != nil else { return }
        recordingID = nil
        finishTimeout?.cancel()
        finishTimeout = nil
        onFinished = nil
        isFinishing = false
        #if DEBUG && targetEnvironment(simulator)
        if let fixtureTask {
            fixtureTask.cancel()
            self.fixtureTask = nil
            isRecording = false
            return
        }
        #endif
        endAudio()
        task?.cancel()
        task = nil
        isRecording = false
        try? AVAudioSession.sharedInstance().setActive(
            false,
            options: .notifyOthersOnDeactivation
        )
    }
}
