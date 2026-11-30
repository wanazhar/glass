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
    @Published private(set) var transcript = ""
    @Published private(set) var levels: [CGFloat] = []
    @Published var errorMessage: String?

    private let recognizer = SFSpeechRecognizer(locale: Locale.current)
    private let engine = AVAudioEngine()
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var recordingID: UUID?
    private var tapInstalled = false

    func begin() {
        guard recordingID == nil else { return }
        let id = UUID()
        recordingID = id
        transcript = ""
        levels = []
        errorMessage = nil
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
                errorMessage = "No microphone input is available."
                stop()
                return
            }
            input.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak self] buffer, _ in
                request.append(buffer)
                guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
                let count = Int(buffer.frameLength)
                let meanSquare = (0..<count).reduce(Float.zero) { $0 + samples[$1] * samples[$1] } / Float(count)
                let decibels = 10 * log10(max(meanSquare, 0.000_000_01))
                let level = CGFloat(min(1, max(0, (decibels + 55) / 45)))
                Task { @MainActor [weak self] in
                    guard let self, self.recordingID == id else { return }
                    self.levels = Array(self.levels.suffix(22)) + [level]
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
                        self.stop()
                    }
                }
            }
        } catch {
            errorMessage = MarbleErrorPresenter.message(for: error, fallback: "Couldn’t start dictation. Try again.")
            stop()
        }
    }

    func stop() {
        guard recordingID != nil else { return }
        recordingID = nil
        engine.stop()
        if tapInstalled {
            engine.inputNode.removeTap(onBus: 0)
            tapInstalled = false
        }
        request?.endAudio()
        task?.cancel()
        request = nil
        task = nil
        isRecording = false
        try? AVAudioSession.sharedInstance().setActive(
            false,
            options: .notifyOthersOnDeactivation
        )
    }
}
