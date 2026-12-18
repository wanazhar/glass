import Combine
import Foundation
import SwiftTerm

enum MarbleTerminalConnectionPhase: Equatable {
    case idle
    case connecting
    case connected
    case exited
    case failed
}

/// Frame-paced terminal output batcher. The first bytes after an idle period
/// are emitted immediately; bytes arriving inside the same display frame are
/// merged so SwiftTerm is not asked to parse hundreds of tiny bursts.
private actor MarbleTerminalOutputBatcher {
    private static let window: Duration = .milliseconds(10)

    private var bufferedBytes = Data()
    private var lastFlushAt: ContinuousClock.Instant?
    private var flushTask: Task<Void, Never>?
    private var sink: (@Sendable ([UInt8]) -> Void)?

    func reset() {
        flushTask?.cancel()
        flushTask = nil
        bufferedBytes.removeAll(keepingCapacity: false)
        lastFlushAt = nil
    }

    func setSink(_ sink: @escaping @Sendable ([UInt8]) -> Void) {
        self.sink = sink
        flushNow()
    }

    func append(_ data: Data) {
        guard !data.isEmpty else { return }
        bufferedBytes.append(data)
        scheduleFlushIfNeeded()
    }

    private func scheduleFlushIfNeeded() {
        guard sink != nil else { return }
        let now = ContinuousClock().now
        guard let lastFlushAt else {
            flushNow()
            return
        }
        let elapsed = lastFlushAt.duration(to: now)
        if elapsed >= Self.window {
            flushNow()
        } else {
            scheduleFlush(after: Self.window - elapsed)
        }
    }

    private func scheduleFlush(after delay: Duration) {
        guard flushTask == nil else { return }
        flushTask = Task.detached(priority: .userInitiated) { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled else { return }
            await self?.flushScheduled()
        }
    }

    private func flushScheduled() {
        flushTask = nil
        flushNow()
    }

    private func flushNow() {
        flushTask?.cancel()
        flushTask = nil
        guard !bufferedBytes.isEmpty else { return }
        let bytes = [UInt8](bufferedBytes)
        bufferedBytes.removeAll(keepingCapacity: true)
        lastFlushAt = ContinuousClock().now
        sink?(bytes)
    }
}

private enum MarbleTerminalTextFrame {
    case hello(terminal: MarbleTerminalSession?, scrollback: Data?)
    case output(sequence: UInt64?, bytes: Data)
    case exit(code: Int?)
    case error(message: String?)
    case ignore
}

private func parseTerminalTextFrame(_ text: String) -> MarbleTerminalTextFrame? {
    struct Envelope: Decodable { var type: String }
    struct HelloMessage: Decodable {
        var terminal: MarbleTerminalSession?
        var scrollbackBase64: String?
    }
    struct OutputMessage: Decodable {
        var seq: UInt64?
        var dataBase64: String
    }
    struct ExitMessage: Decodable {
        var code: Int?
        var at: UInt64?
    }
    struct ErrorMessage: Decodable { var message: String? }

    let data = Data(text.utf8)
    let decoder = JSONDecoder()
    guard let envelope = try? decoder.decode(Envelope.self, from: data) else { return nil }
    switch envelope.type {
    case "hello":
        guard let hello = try? decoder.decode(HelloMessage.self, from: data) else { return nil }
        let scrollback = hello.scrollbackBase64.flatMap { Data(base64Encoded: $0) }
        return .hello(terminal: hello.terminal, scrollback: scrollback)
    case "output":
        guard let output = try? decoder.decode(OutputMessage.self, from: data),
              let bytes = Data(base64Encoded: output.dataBase64) else { return nil }
        return .output(sequence: output.seq, bytes: bytes)
    case "exit":
        let exit = try? decoder.decode(ExitMessage.self, from: data)
        return .exit(code: exit?.code)
    case "error":
        let error = try? decoder.decode(ErrorMessage.self, from: data)
        return .error(message: error?.message)
    default:
        return .ignore
    }
}

/// Authenticated owner-only WebSocket transport for one live PTY. Terminal
/// output is passed only to SwiftTerm and input is sent only as binary
/// WebSocket payloads; neither is written to diagnostics or persisted here.
@MainActor
final class MarbleTerminalController: ObservableObject {
    private static let outputJournalLimit = 256 * 1024
    private static let inputFrameLimit = 16 * 1024
    private static let pendingInputLimit = 64 * 1024
    private static let failedRetryInterval: TimeInterval = 10

    @Published private(set) var phase: MarbleTerminalConnectionPhase = .idle
    @Published private(set) var terminal: MarbleTerminalSession?
    @Published private(set) var safeErrorMessage: String?
    @Published private(set) var exitCode: Int?
    @Published private(set) var controlModifierArmed = false

    private weak var terminalView: TerminalView?
    private var controlResetObserver: NSObjectProtocol?
    private var socket: URLSessionWebSocketTask?
    private var receiveTask: Task<Void, Never>?
    private var inputSendTask: Task<Void, Never>?
    private var controlSendTask: Task<Void, Never>?
    private var pingTask: Task<Void, Never>?
    private var inputContinuation: AsyncStream<Data>.Continuation?
    private var controlContinuation: AsyncStream<String>.Continuation?
    private var outputBatcher = MarbleTerminalOutputBatcher()
    private var outputJournalChunks: [Data] = []
    private var outputJournalByteCount = 0
    private var pendingInput = Data()
    private var generation = 0
    private var endpointKey: String?
    private var lastConnectAttempt = Date.distantPast
    private var lastResize: (cols: Int, rows: Int)?
    private var lastSentResize: (cols: Int, rows: Int)?
    private var lastOutputSequence: UInt64?

    deinit {
        receiveTask?.cancel()
        inputSendTask?.cancel()
        controlSendTask?.cancel()
        pingTask?.cancel()
        inputContinuation?.finish()
        controlContinuation?.finish()
        socket?.cancel(with: .normalClosure, reason: nil)
        if let controlResetObserver {
            NotificationCenter.default.removeObserver(controlResetObserver)
        }
    }

    var statusText: String? {
        switch phase {
        case .idle: return nil
        case .connecting: return "Connecting terminal…"
        case .connected: return safeErrorMessage
        case .exited:
            if let exitCode { return "Terminal exited with code \(exitCode)." }
            return "Terminal exited."
        case .failed: return safeErrorMessage ?? "Terminal connection ended."
        }
    }

    func attachTerminalView(_ view: TerminalView) {
        terminalView = view
        controlModifierArmed = view.controlModifier
        observeControlModifierReset(for: view)
        let history = outputJournalData()
        guard !history.isEmpty else { return }
        // A replacement inline/full-screen surface starts blank. Replaying the
        // bounded byte journal reconstructs it without dropping the websocket.
        view.resetToInitialState()
        let bytes = [UInt8](history)
        view.feed(byteArray: bytes[...])
    }

    func detachTerminalView(_ view: TerminalView) {
        guard terminalView === view else { return }
        terminalView = nil
        controlModifierArmed = false
        if let controlResetObserver {
            NotificationCenter.default.removeObserver(controlResetObserver)
            controlResetObserver = nil
        }
    }

    func connect(api: MarbleClient, terminalId: String? = nil, cliSessionId: String? = nil) {
        let key: String?
        if let terminalId, !terminalId.isEmpty {
            key = "terminal:\(terminalId)"
        } else if let cliSessionId, !cliSessionId.isEmpty {
            key = "cli:\(cliSessionId)"
        } else {
            key = nil
        }
        guard let key else {
            disconnect()
            return
        }
        if endpointKey == key {
            let retryFailedConnection = phase == .failed
                && Date().timeIntervalSince(lastConnectAttempt) >= Self.failedRetryInterval
            if !retryFailedConnection { return }
        }

        disconnect()
        endpointKey = key
        lastConnectAttempt = Date()
        phase = .connecting
        safeErrorMessage = nil
        exitCode = nil
        terminal = nil
        lastOutputSequence = nil
        lastSentResize = nil
        pendingInput.removeAll(keepingCapacity: false)
        clearOutputJournal()
        outputBatcher = MarbleTerminalOutputBatcher()
        configureOutputSink()
        terminalView?.resetToInitialState()
        do {
            let socket = try api.terminalWebSocket(terminalId: terminalId, cliSessionId: cliSessionId)
            generation += 1
            let currentGeneration = generation
            let batcher = outputBatcher
            self.socket = socket
            startSendLoops(socket, generation: currentGeneration)
            startReceiveLoop(socket, batcher: batcher, generation: currentGeneration)
            startPingLoop(generation: currentGeneration)
            socket.resume()
        } catch {
            phase = .failed
            safeErrorMessage = "Terminal connection is unavailable."
        }
    }

    func disconnect() {
        guard endpointKey != nil || socket != nil || phase != .idle else { return }
        generation += 1
        endpointKey = nil
        receiveTask?.cancel()
        receiveTask = nil
        inputSendTask?.cancel()
        inputSendTask = nil
        controlSendTask?.cancel()
        controlSendTask = nil
        pingTask?.cancel()
        pingTask = nil
        inputContinuation?.finish()
        inputContinuation = nil
        controlContinuation?.finish()
        controlContinuation = nil
        socket?.cancel(with: .normalClosure, reason: nil)
        socket = nil
        pendingInput.removeAll(keepingCapacity: false)
        clearOutputJournal()
        terminal = nil
        exitCode = nil
        safeErrorMessage = nil
        lastSentResize = nil
        let batcher = outputBatcher
        Task.detached(priority: .utility) {
            await batcher.reset()
        }
        phase = .idle
    }

    func sendInput(_ bytes: ArraySlice<UInt8>) {
        guard !bytes.isEmpty else { return }
        let data = Data(bytes)
        if phase == .connecting {
            let remaining = Self.pendingInputLimit - pendingInput.count
            if remaining > 0 {
                pendingInput.append(contentsOf: data.prefix(remaining))
            }
            return
        }
        guard phase == .connected else { return }
        if data.count <= Self.inputFrameLimit {
            inputContinuation?.yield(data)
            return
        }
        var offset = 0
        while offset < data.count {
            let end = min(offset + Self.inputFrameLimit, data.count)
            inputContinuation?.yield(Data(data[offset..<end]))
            offset = end
        }
    }

    func sendResize(cols: Int, rows: Int) {
        guard cols > 0, rows > 0 else { return }
        lastResize = (cols, rows)
        guard phase == .connected else { return }
        if let sent = lastSentResize, sent.cols == cols, sent.rows == rows { return }
        lastSentResize = (cols, rows)
        enqueueControl(["type": "resize", "cols": cols, "rows": rows])
    }

    func focusTerminal() {
        _ = terminalView?.becomeFirstResponder()
    }

    func dismissKeyboard() {
        _ = terminalView?.resignFirstResponder()
    }

    @discardableResult
    func toggleControlModifier() -> Bool {
        guard let terminalView else { return false }
        terminalView.controlModifier.toggle()
        controlModifierArmed = terminalView.controlModifier
        return controlModifierArmed
    }

    func pasteFromClipboard() {
        terminalView?.paste(nil)
    }

    func sendCursorKey(normal: [UInt8], application: [UInt8]) {
        let useApplicationCursor = terminalView?.terminalInputStateSnapshot()?.applicationCursor ?? false
        let bytes = useApplicationCursor ? application : normal
        sendInput(bytes[...])
    }

    private func observeControlModifierReset(for view: TerminalView) {
        if let controlResetObserver {
            NotificationCenter.default.removeObserver(controlResetObserver)
        }
        controlResetObserver = NotificationCenter.default.addObserver(
            forName: .terminalViewControlModifierReset,
            object: view,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.controlModifierArmed = false
            }
        }
    }

    private func configureOutputSink() {
        let batcher = outputBatcher
        Task.detached(priority: .userInitiated) { [weak self] in
            await batcher.setSink { bytes in
                Task { @MainActor [weak self] in
                    self?.feedBatchedOutput(bytes)
                }
            }
        }
    }

    private func startReceiveLoop(
        _ socket: URLSessionWebSocketTask,
        batcher: MarbleTerminalOutputBatcher,
        generation currentGeneration: Int
    ) {
        receiveTask = Task.detached(priority: .userInitiated) { [weak self] in
            do {
                while !Task.isCancelled {
                    let message = try await socket.receive()
                    switch message {
                    case .data(let raw):
                        await batcher.append(raw)
                    case .string(let text):
                        guard let frame = parseTerminalTextFrame(text) else { continue }
                        await self?.handleTextFrame(frame, generation: currentGeneration)
                    @unknown default:
                        continue
                    }
                }
                await self?.connectionEnded(generation: currentGeneration)
            } catch {
                guard !Task.isCancelled else { return }
                await self?.connectionEnded(generation: currentGeneration)
            }
        }
    }

    private func startSendLoops(_ socket: URLSessionWebSocketTask, generation currentGeneration: Int) {
        let (inputStream, inputContinuation) = AsyncStream<Data>.makeStream()
        self.inputContinuation = inputContinuation
        inputSendTask = Task.detached(priority: .userInitiated) { [weak self] in
            do {
                for await data in inputStream {
                    if Task.isCancelled { return }
                    try await socket.send(.data(data))
                }
            } catch {
                guard !Task.isCancelled else { return }
                await self?.sendFailed(generation: currentGeneration)
            }
        }

        let (controlStream, controlContinuation) = AsyncStream<String>.makeStream()
        self.controlContinuation = controlContinuation
        controlSendTask = Task.detached(priority: .userInitiated) { [weak self] in
            do {
                for await text in controlStream {
                    if Task.isCancelled { return }
                    try await socket.send(.string(text))
                }
            } catch {
                guard !Task.isCancelled else { return }
                await self?.sendFailed(generation: currentGeneration)
            }
        }
    }

    private func startPingLoop(generation currentGeneration: Int) {
        pingTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(15))
                guard let self, self.generation == currentGeneration, !Task.isCancelled else { return }
                guard self.phase == .connected else { continue }
                let at = UInt64(Date().timeIntervalSince1970 * 1000)
                self.enqueueControl(["type": "ping", "at": at])
            }
        }
    }

    private func handleTextFrame(_ frame: MarbleTerminalTextFrame, generation currentGeneration: Int) async {
        guard generation == currentGeneration else { return }
        switch frame {
        case .hello(let helloTerminal, let scrollback):
            terminal = helloTerminal
            phase = .connected
            safeErrorMessage = nil
            if let scrollback {
                await outputBatcher.append(scrollback)
            }
            if let resize = lastResize {
                lastSentResize = (resize.cols, resize.rows)
                enqueueControl(["type": "resize", "cols": resize.cols, "rows": resize.rows])
            }
            if !pendingInput.isEmpty {
                inputContinuation?.yield(pendingInput)
                pendingInput.removeAll(keepingCapacity: false)
            }
        case .output(let sequence, let bytes):
            if let sequence {
                if let last = lastOutputSequence, sequence <= last { return }
                lastOutputSequence = sequence
            }
            await outputBatcher.append(bytes)
        case .exit(let code):
            exitCode = code
            phase = .exited
        case .error(let message):
            safeErrorMessage = message ?? "Terminal error."
            if phase == .connecting { phase = .failed }
        case .ignore:
            break
        }
    }

    private func feedBatchedOutput(_ bytes: [UInt8]) {
        guard !bytes.isEmpty else { return }
        appendOutputJournal(bytes)
        terminalView?.feed(byteArray: bytes[...])
    }

    private func appendOutputJournal(_ bytes: [UInt8]) {
        guard !bytes.isEmpty else { return }
        let data = Data(bytes)
        outputJournalByteCount += data.count
        outputJournalChunks.append(data)
        while outputJournalByteCount > Self.outputJournalLimit,
              var first = outputJournalChunks.first {
            let excess = outputJournalByteCount - Self.outputJournalLimit
            if first.count <= excess {
                outputJournalChunks.removeFirst()
                outputJournalByteCount -= first.count
            } else {
                first.removeFirst(excess)
                outputJournalChunks[0] = first
                outputJournalByteCount -= excess
            }
        }
    }

    private func clearOutputJournal() {
        outputJournalChunks.removeAll(keepingCapacity: false)
        outputJournalByteCount = 0
    }

    private func outputJournalData() -> Data {
        guard !outputJournalChunks.isEmpty else { return Data() }
        var result = Data()
        result.reserveCapacity(outputJournalByteCount)
        for chunk in outputJournalChunks {
            result.append(chunk)
        }
        return result
    }

    private func enqueueControl(_ object: [String: Any]) {
        guard JSONSerialization.isValidJSONObject(object),
              let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        controlContinuation?.yield(String(decoding: data, as: UTF8.self))
    }

    private func sendFailed(generation currentGeneration: Int) {
        guard generation == currentGeneration, phase != .exited else { return }
        phase = .failed
        safeErrorMessage = "Terminal input could not be sent."
    }

    private func connectionEnded(generation currentGeneration: Int) {
        guard generation == currentGeneration else { return }
        if phase != .exited {
            phase = .failed
            safeErrorMessage = safeErrorMessage ?? "Terminal connection ended."
        }
    }
}
