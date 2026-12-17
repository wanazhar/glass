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

/// Authenticated owner-only WebSocket transport for one live PTY. Terminal
/// output is passed only to SwiftTerm and input is sent only as base64
/// WebSocket payloads; neither is written to diagnostics or persisted here.
@MainActor
final class MarbleTerminalController: ObservableObject {
    @Published private(set) var phase: MarbleTerminalConnectionPhase = .idle
    @Published private(set) var terminal: MarbleTerminalSession?
    @Published private(set) var safeErrorMessage: String?
    @Published private(set) var exitCode: Int?

    private struct Envelope: Decodable { var type: String }
    private struct HelloMessage: Decodable {
        var terminal: MarbleTerminalSession?
        var scrollbackBase64: String?
    }
    private struct OutputMessage: Decodable {
        var seq: UInt64?
        var dataBase64: String
    }
    private struct ExitMessage: Decodable {
        var code: Int?
        var at: UInt64?
    }
    private struct ErrorMessage: Decodable { var message: String? }

    private weak var terminalView: TerminalView?
    private var socket: URLSessionWebSocketTask?
    private var receiveTask: Task<Void, Never>?
    private var sendTask: Task<Void, Never>?
    private var pingTask: Task<Void, Never>?
    private var outgoingContinuation: AsyncStream<String>.Continuation?
    private var pendingOutput = Data()
    private var pendingInput = Data()
    private var generation = 0
    private var lastResize: (cols: Int, rows: Int)?
    private var lastOutputSequence: UInt64?
    private var hasFedTerminalContent = false

    deinit {
        receiveTask?.cancel()
        sendTask?.cancel()
        pingTask?.cancel()
        outgoingContinuation?.finish()
        socket?.cancel(with: .normalClosure, reason: nil)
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
        flushPendingOutput()
    }

    func connect(api: MarbleClient, terminalId: String? = nil, cliSessionId: String? = nil) {
        disconnect()
        phase = .connecting
        safeErrorMessage = nil
        exitCode = nil
        terminal = nil
        lastOutputSequence = nil
        pendingOutput.removeAll(keepingCapacity: false)
        pendingInput.removeAll(keepingCapacity: false)
        do {
            let socket = try api.terminalWebSocket(terminalId: terminalId, cliSessionId: cliSessionId)
            generation += 1
            let currentGeneration = generation
            self.socket = socket
            startSendLoop(socket, generation: currentGeneration)
            startReceiveLoop(socket, generation: currentGeneration)
            startPingLoop(socket, generation: currentGeneration)
            socket.resume()
        } catch {
            phase = .failed
            safeErrorMessage = "Terminal connection is unavailable."
        }
    }

    func disconnect() {
        generation += 1
        receiveTask?.cancel()
        receiveTask = nil
        sendTask?.cancel()
        sendTask = nil
        pingTask?.cancel()
        pingTask = nil
        outgoingContinuation?.finish()
        outgoingContinuation = nil
        socket?.cancel(with: .normalClosure, reason: nil)
        socket = nil
        pendingInput.removeAll(keepingCapacity: false)
        if phase != .exited { phase = .idle }
    }

    func sendInput(_ bytes: ArraySlice<UInt8>) {
        guard !bytes.isEmpty else { return }
        if phase == .connecting {
            if pendingInput.count < 64 * 1024 {
                pendingInput.append(contentsOf: bytes)
            }
            return
        }
        guard phase == .connected else { return }
        let encoded = Data(Array(bytes)).base64EncodedString()
        enqueue(["type": "input", "dataBase64": encoded])
    }

    func sendResize(cols: Int, rows: Int) {
        guard cols > 0, rows > 0 else { return }
        lastResize = (cols, rows)
        guard phase == .connected else { return }
        enqueue(["type": "resize", "cols": cols, "rows": rows])
    }

    private func startReceiveLoop(_ socket: URLSessionWebSocketTask, generation currentGeneration: Int) {
        receiveTask = Task { @MainActor [weak self] in
            do {
                while !Task.isCancelled {
                    let message = try await socket.receive()
                    guard let self, self.generation == currentGeneration else { return }
                    self.handle(message)
                }
                self?.connectionEnded(generation: currentGeneration)
            } catch {
                guard let self, self.generation == currentGeneration, !Task.isCancelled else { return }
                self.connectionEnded(generation: currentGeneration)
            }
        }
    }

    private func startSendLoop(_ socket: URLSessionWebSocketTask, generation currentGeneration: Int) {
        let (stream, continuation) = AsyncStream<String>.makeStream()
        outgoingContinuation = continuation
        sendTask = Task { @MainActor [weak self] in
            do {
                for await text in stream {
                    if Task.isCancelled { return }
                    try await socket.send(.string(text))
                }
            } catch {
                guard let self, self.generation == currentGeneration, !Task.isCancelled else { return }
                self.phase = .failed
                self.safeErrorMessage = "Terminal input could not be sent."
            }
        }
    }

    private func startPingLoop(_ socket: URLSessionWebSocketTask, generation currentGeneration: Int) {
        pingTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(15))
                guard let self, self.generation == currentGeneration, !Task.isCancelled, self.phase == .connected else { return }
                let at = UInt64(Date().timeIntervalSince1970 * 1000)
                self.enqueue(["type": "ping", "at": at])
            }
        }
    }

    private func handle(_ message: URLSessionWebSocketTask.Message) {
        let data: Data
        switch message {
        case .string(let text): data = Data(text.utf8)
        case .data(let raw): data = raw
        @unknown default: return
        }
        let decoder = JSONDecoder()
        guard let envelope = try? decoder.decode(Envelope.self, from: data) else { return }
        switch envelope.type {
        case "hello":
            guard let hello = try? decoder.decode(HelloMessage.self, from: data) else { return }
            terminal = hello.terminal
            phase = .connected
            safeErrorMessage = nil
            if hasFedTerminalContent {
                terminalView?.getTerminal().resetToInitialState()
                hasFedTerminalContent = false
            }
            if let base64 = hello.scrollbackBase64,
               let scrollback = Data(base64Encoded: base64) {
                appendOutput(scrollback)
            }
            if let resize = lastResize {
                enqueue(["type": "resize", "cols": resize.cols, "rows": resize.rows])
            }
            if !pendingInput.isEmpty {
                let encoded = pendingInput.base64EncodedString()
                pendingInput.removeAll(keepingCapacity: false)
                enqueue(["type": "input", "dataBase64": encoded])
            }
        case "output":
            guard let output = try? decoder.decode(OutputMessage.self, from: data),
                  let bytes = Data(base64Encoded: output.dataBase64) else { return }
            if let sequence = output.seq {
                if let last = lastOutputSequence, sequence <= last { return }
                lastOutputSequence = sequence
            }
            appendOutput(bytes)
        case "exit":
            let exit = try? decoder.decode(ExitMessage.self, from: data)
            exitCode = exit?.code
            phase = .exited
        case "error":
            let error = try? decoder.decode(ErrorMessage.self, from: data)
            safeErrorMessage = error?.message ?? "Terminal error."
            if phase == .connecting { phase = .failed }
        default:
            break
        }
    }

    private func appendOutput(_ data: Data) {
        guard !data.isEmpty else { return }
        hasFedTerminalContent = true
        if let terminalView {
            let bytes = [UInt8](data)
            terminalView.feed(byteArray: bytes[...])
        } else {
            pendingOutput.append(data)
        }
    }

    private func flushPendingOutput() {
        guard let terminalView, !pendingOutput.isEmpty else { return }
        let bytes = [UInt8](pendingOutput)
        pendingOutput.removeAll(keepingCapacity: false)
        terminalView.feed(byteArray: bytes[...])
    }

    private func enqueue(_ object: [String: Any]) {
        guard JSONSerialization.isValidJSONObject(object),
              let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        outgoingContinuation?.yield(String(decoding: data, as: UTF8.self))
    }

    private func connectionEnded(generation currentGeneration: Int) {
        guard generation == currentGeneration else { return }
        if phase != .exited {
            phase = .failed
            safeErrorMessage = safeErrorMessage ?? "Terminal connection ended."
        }
    }
}
