import Foundation

/// The narrow upload surface the diagnostics journal needs from the app-level
/// host client. Keeping this as a protocol lets the host-test Core package
/// compile without pulling SwiftUI-era client code into the Core target.
protocol MarbleDiagnosticsUploading: AnyObject {
    var endpoint: MarbleEndpoint { get }
    func uploadDiagnostics(deviceId: String, records: [[String: Any]]) async throws -> Int
}

/// Redacted on-device diagnostic journal uploaded to the Marble host.
///
/// The journal is local debugging data, not analytics. Every value passes
/// through the redactor before it touches disk; upload cursors advance only
/// after the host accepts a batch, so a dead network does not silently drop
/// the records needed to debug the phone side.
protocol MarbleDiagnosticsUploading {
    var endpoint: MarbleEndpoint { get }
    func uploadDiagnostics(deviceId: String, records: [[String: Any]]) async throws -> Int
}

final class MarbleDiagnostics: @unchecked Sendable {
    static let shared = MarbleDiagnostics()

    private let queue = DispatchQueue(label: "marble.diagnostics", qos: .utility)
    private let fileURL: URL
    private let offsetKey = "marble.diagnostics.uploadOffset"
    private let deviceKey = "marble.diagnostics.deviceId"
    private let hostKey = "marble.diagnostics.hostKey"
    private let maxBytes = 16 * 1024 * 1024
    private var uploadInFlight = false
    private var lastUploadAttempt = Date.distantPast
    /// Incremented every time compaction rewrites the outbox, so an upload
    /// measured against the old file cannot advance the cursor of the new
    /// one and silently skip the records compaction retained.
    private var generation = 0

    private init() {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let directory = base.appendingPathComponent("MarbleDiagnostics", isDirectory: true)
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        fileURL = directory.appendingPathComponent("diagnostics.jsonl")
        queue.async { self.scrubExistingOutbox() }
    }

    var deviceId: String {
        if let existing = UserDefaults.standard.string(forKey: deviceKey), !existing.isEmpty {
            return existing
        }
        let created = UUID().uuidString.lowercased()
        UserDefaults.standard.set(created, forKey: deviceKey)
        return created
    }

    func log(_ kind: String, fields: [String: Any] = [:]) {
        let record = redactedRecord(kind: kind, fields: fields)
        queue.async { self.append(record) }
    }

    private func redactedRecord(kind: String, fields: [String: Any]) -> [String: Any] {
        [
            "kind": kind,
            "timestampUnixMs": UInt64(Date().timeIntervalSince1970 * 1000),
            "component": "ios",
            "fields": Self.redactedDiagnosticFields(fields),
        ]
    }

    /// Flush pending records when the host connection is live. Calls are
    /// throttled and coalesced; failure leaves the byte cursor unchanged.
    func flush(using client: any MarbleDiagnosticsUploading, force: Bool = false) {
        queue.async {
            // Records in the outbox describe the host they were written for —
            // reply previews, approvals, conversations. After the user pairs
            // with a different host those bytes belong to the old one, so the
            // outbox starts empty rather than leaking one host's diagnostics
            // into another.
            let host = client.endpoint.baseURL.absoluteString
            let storedHost = UserDefaults.standard.string(forKey: self.hostKey)
            if storedHost != host {
                if storedHost != nil {
                    try? FileManager.default.removeItem(at: self.fileURL)
                    UserDefaults.standard.set(0, forKey: self.offsetKey)
                    self.generation += 1
                }
                UserDefaults.standard.set(host, forKey: self.hostKey)
            }
            guard !self.uploadInFlight else { return }
            guard force || Date().timeIntervalSince(self.lastUploadAttempt) >= 10 else { return }
            self.lastUploadAttempt = Date()
            guard let batch = self.pendingBatch() else {
                self.uploadInFlight = false
                return
            }
            guard !batch.records.isEmpty else {
                if batch.endOffset > UserDefaults.standard.integer(forKey: self.offsetKey) {
                    self.markUploadedThrough(batch.endOffset)
                }
                self.uploadInFlight = false
                return
            }
            self.uploadInFlight = true
            let deviceId = self.deviceId
            Task {
                var uploadError: String?
                let accepted: Int?
                do {
                    accepted = try await client.uploadDiagnostics(deviceId: deviceId, records: batch.records)
                } catch {
                    accepted = nil
                    uploadError = String(describing: error)
                }
                self.queue.async {
                    self.uploadInFlight = false
                    self.append(self.redactedRecord(
                        kind: "diagnostics_upload",
                        fields: [
                            "status": accepted != nil ? "accepted" : "failed",
                            "accepted": accepted ?? 0,
                            "records": batch.records.count,
                            "endOffset": batch.endOffset,
                            "error": uploadError ?? "",
                        ]
                    ))
                    if accepted == batch.records.count, batch.generation == self.generation {
                        self.markUploadedThrough(batch.endOffset)
                    }
                }
            }
        }
    }

    private struct Batch {
        var records: [[String: Any]]
        var endOffset: Int
        var generation: Int
    }

    /// The file is an append-only outbox. Bytes before the cursor were already
    /// accepted by the host; bytes after it are candidates for the next batch.
    private func pendingBatch() -> Batch? {
        guard let data = try? Data(contentsOf: fileURL) else { return nil }
        var offset = UserDefaults.standard.integer(forKey: offsetKey)
        if offset < 0 || offset > data.count {
            offset = 0
            UserDefaults.standard.set(0, forKey: offsetKey)
        }
        guard offset < data.count else { return Batch(records: [], endOffset: offset, generation: generation) }
        let pending = data.subdata(in: offset..<data.count)
        var records: [[String: Any]] = []
        var consumed = 0
        let maxBatchBytes = 128 * 1024
        for line in pending.split(separator: UInt8(ascii: "\n"), omittingEmptySubsequences: false) {
            if !records.isEmpty && consumed + line.count + 1 > maxBatchBytes { break }
            consumed = min(pending.count, consumed + line.count + 1)
            // A pathological oversize line must not poison the outbox forever;
            // ordinary diagnostic rows are orders of magnitude smaller.
            if line.count <= maxBatchBytes / 2,
               let object = try? JSONSerialization.jsonObject(with: line),
               let record = object as? [String: Any] {
                records.append(record)
            }
            if records.count >= 256 { break }
        }
        return Batch(records: records, endOffset: offset + consumed, generation: generation)
    }

    private func markUploadedThrough(_ endOffset: Int) {
        UserDefaults.standard.set(endOffset, forKey: offsetKey)
        guard let size = try? fileURL.resourceValues(forKeys: [.fileSizeKey]).fileSize, size == endOffset else { return }
        try? FileManager.default.removeItem(at: fileURL)
        UserDefaults.standard.set(0, forKey: offsetKey)
    }

    private func append(_ record: [String: Any]) {
        if let size = try? fileURL.resourceValues(forKeys: [.fileSizeKey]).fileSize,
           size >= maxBytes {
            // The outbox compacts away once uploaded. Reaching the cap means
            // the phone has been offline for a long time; keep the newest half
            // rather than letting diagnostics consume unbounded storage.
            if let data = try? Data(contentsOf: fileURL), data.count > maxBytes / 2 {
                let keep = Data(data.suffix(maxBytes / 2))
                try? keep.write(to: fileURL, options: .atomic)
                UserDefaults.standard.set(0, forKey: offsetKey)
                generation += 1
            }
        }
        guard JSONSerialization.isValidJSONObject(record),
              var bytes = try? JSONSerialization.data(withJSONObject: record, options: [.sortedKeys]) else { return }
        bytes.append(UInt8(ascii: "\n"))
        if !FileManager.default.fileExists(atPath: fileURL.path) {
            FileManager.default.createFile(atPath: fileURL.path, contents: nil)
            try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: fileURL.path)
        }
        guard let handle = try? FileHandle(forWritingTo: fileURL) else { return }
        defer { try? handle.close() }
        do {
            try handle.seekToEnd()
            try handle.write(contentsOf: bytes)
        } catch {
            // Diagnostics must never break the product path they describe.
        }
    }

    struct ScrubbedOutbox {
        var data: Data
        var uploadedOffset: Int
    }

    /// Scrub rows and translate the byte cursor through the rewrite. Redaction
    /// changes row lengths, but upload acknowledgements are always line ends;
    /// carrying each old line end to its rewritten line end keeps accepted rows
    /// from becoming pending duplicates while still uploading rows the host has
    /// not accepted.
    static func scrubbedOutbox(data: Data, uploadedOffset: Int) -> ScrubbedOutbox {
        let newline = UInt8(ascii: "\n")
        var lines: [(line: Data, endOffset: Int)] = []
        var lineStart = 0
        for (index, byte) in data.enumerated() where byte == newline {
            lines.append((data.subdata(in: lineStart..<index), index + 1))
            lineStart = index + 1
        }
        if lineStart < data.count {
            lines.append((data.subdata(in: lineStart..<data.count), data.count))
        }

        var scrubbed = Data()
        var rewrittenLineEnds: [Int: Int] = [:]
        for entry in lines {
            let line = entry.line
            if line.isEmpty {
                scrubbed.append(newline)
            } else if let object = try? JSONSerialization.jsonObject(with: line) as? [String: Any],
                      JSONSerialization.isValidJSONObject(object),
                      var bytes = try? JSONSerialization.data(
                          withJSONObject: redactValue(object),
                          options: [.sortedKeys]
                      ) {
                bytes.append(newline)
                scrubbed.append(bytes)
            } else {
                let row: [String: Any] = [
                    "kind": "unreadable_diagnostic",
                    "redacted": true,
                    "lengthBytes": line.count,
                ]
                if var bytes = try? JSONSerialization.data(withJSONObject: row, options: [.sortedKeys]) {
                    bytes.append(newline)
                    scrubbed.append(bytes)
                }
            }
            rewrittenLineEnds[entry.endOffset] = scrubbed.count
        }

        // A cursor beyond EOF came from an interrupted compaction of a file
        // these retained rows no longer correspond to. It is not evidence the
        // host accepted them, so retry from the start just as pendingBatch
        // does when it encounters the invalid cursor.
        let oldOffset = uploadedOffset > data.count ? 0 : max(0, uploadedOffset)
        let mappedOffset: Int
        if oldOffset == 0 {
            mappedOffset = 0
        } else if let exact = rewrittenLineEnds[oldOffset] {
            mappedOffset = exact
        } else if let nextLineEnd = rewrittenLineEnds.keys.filter({ $0 > oldOffset }).min(),
                  let next = rewrittenLineEnds[nextLineEnd] {
            // A cursor inside a row is not a complete acknowledgement. Move to
            // the next row boundary rather than replaying rows the host may
            // already have accepted.
            mappedOffset = next
        } else {
            mappedOffset = scrubbed.count
        }
        return ScrubbedOutbox(data: scrubbed, uploadedOffset: mappedOffset)
    }

    /// Rewrite an outbox written by an older build with the current privacy
    /// rules before any new upload can copy it forward. Rows that cannot be
    /// parsed become size metadata rather than remaining searchable text.
    private func scrubExistingOutbox() {
        guard let data = try? Data(contentsOf: fileURL), !data.isEmpty else { return }
        if let result = Self.rewrittenOutboxIfPersisted(
            data: data,
            uploadedOffset: UserDefaults.standard.integer(forKey: offsetKey),
            fileURL: fileURL
        ) {
            UserDefaults.standard.set(result.uploadedOffset, forKey: offsetKey)
            generation += 1
        }
    }

    /// Returns the rewritten bytes and translated cursor only after they are
    /// actually persisted. A cursor translated for the rewritten file is not
    /// valid for the old bytes, so a failed write must leave the old cursor in
    /// place and let the next launch retry rather than skipping pending rows.
    static func rewrittenOutboxIfPersisted(
        data: Data,
        uploadedOffset: Int,
        fileURL: URL,
        write: (Data, URL) throws -> Void = { bytes, url in
            try bytes.write(to: url, options: .atomic)
        }
    ) -> ScrubbedOutbox? {
        let result = scrubbedOutbox(data: data, uploadedOffset: uploadedOffset)
        guard result.data != data else { return nil }
        do {
            try write(result.data, fileURL)
        } catch {
            return nil
        }
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: fileURL.path)
        return result
    }

    // MARK: - Redaction

    private static func sensitiveKey(_ key: String) -> Bool {
        let normalized = key.lowercased().filter { character in
            character.isASCII && (character.isLetter || character.isNumber)
        }
        return normalized.contains("apikey")
            || normalized.contains("token")
            || normalized.contains("secret")
            || normalized.contains("password")
            || normalized.contains("passwd")
            || normalized.contains("credential")
            || normalized.contains("authorization")
            || normalized.contains("authheader")
            || normalized.contains("cookie")
            || normalized.contains("pairingcode")
            || normalized.contains("ownercode")
            || normalized.contains("privatekey")
            || normalized == "code"
            || normalized == "sig"
            || normalized == "signature"
    }

    private static func freeformKey(_ key: String) -> Bool {
        [
            "body",
            "instruction",
            "summary",
            "title",
            "needsYouReason",
            "text",
            "prompt",
            "answer",
            "preview",
        ].contains(key)
    }

    private static func freeformMetadata(_ value: Any) -> [String: Any] {
        if let metadata = value as? [String: Any], metadata["redacted"] as? Bool == true {
            return metadata
        }
        if let text = value as? String {
            return [
                "redacted": true,
                "kind": "freeformContent",
                "lengthBytes": text.utf8.count,
                "lengthChars": text.count,
            ]
        }
        return ["redacted": true, "kind": "freeformContent"]
    }

    static func redactedDiagnosticFields(_ fields: [String: Any]) -> [String: Any] {
        redactValue(fields) as? [String: Any] ?? [:]
    }

    private static func redactValue(_ value: Any) -> Any {
        if let object = value as? [String: Any] {
            var redacted: [String: Any] = [:]
            for (key, nested) in object {
                if sensitiveKey(key) {
                    redacted[key] = "[redacted]"
                } else if freeformKey(key) {
                    redacted[key] = freeformMetadata(nested)
                } else {
                    redacted[key] = redactValue(nested)
                }
            }
            return redacted
        }
        if let array = value as? [Any] {
            return array.map { redactValue($0) }
        }
        if let string = value as? String {
            return redactText(string)
        }
        if value is NSNull || value is NSNumber {
            return value
        }
        return String(describing: value)
    }

    private static let textPatterns: [(NSRegularExpression, String)] = [
        (#"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}"#, "$1[redacted]"),
        (#"sk-[A-Za-z0-9_-]{12,}"#, "[redacted]"),
        (#"ghp_[A-Za-z0-9_]{12,}"#, "[redacted]"),
        (#"github_pat_[A-Za-z0-9_]{12,}"#, "[redacted]"),
        (#"xox[baprs]-[A-Za-z0-9-]{10,}"#, "[redacted]"),
        (#"glpat-[A-Za-z0-9_-]{20,}"#, "[redacted]"),
        (#"hf_[A-Za-z0-9]{20,}"#, "[redacted]"),
        (#"AIza[0-9A-Za-z_-]{35}"#, "[redacted]"),
        (#"AKIA[0-9A-Z]{16}"#, "[redacted]"),
        (#"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"#, "[redacted]"),
        (#"(?i)((?:api[-_ ]?key|access[-_ ]?token|auth[-_ ]?token|refresh[-_ ]?token|secret|password|passwd|credential|pairing[-_ ]?code|owner[-_ ]?code|authorization|cookie)[\"']?\s*[:=]\s*[\"']?)[^\s,\"'}]{4,}"#, "$1[redacted]"),
        (#"(?i)((?:pairing|owner)[-_ ]?code[\"']?\s+(?:is\s+)?[\"']?)[A-Za-z0-9-]{4,}"#, "$1[redacted]"),
        (#"(?i)((?:x-amz-signature|x-amz-credential|x-amz-security-token|x-goog-signature|x-goog-credential|x-goog-token|signature|sig|token|access_token|code|password|passwd|secret|key)=)[^&\s]{4,}"#, "$1[redacted]"),
        (#"(?i)\b([a-z][a-z0-9+.-]*://)[^/@\s:]+(?::[^/@\s]*)?@"#, "$1[redacted-auth]@"),
        (#"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----"#, "[redacted-private-key]"),
        (#"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"#, "[redacted-email]"),
        (#"\+[1-9]\d[\d .()-]{6,}\d"#, "[redacted-phone]"),
        (#"\b\(?\d{3}\)?[ .-]\d{3}[ .-]\d{4}\b"#, "[redacted-phone]"),
        (#"\b(?:\d{4}[ -]){3}\d{4}\b"#, "[redacted-card]"),
    ].compactMap { entry in
        guard let expression = try? NSRegularExpression(pattern: entry.0) else { return nil }
        return (expression, entry.1)
    }

    private static func redactText(_ text: String) -> String {
        var redacted = text
        for (expression, replacement) in Self.textPatterns {
            let range = NSRange(redacted.startIndex..<redacted.endIndex, in: redacted)
            redacted = expression.stringByReplacingMatches(
                in: redacted,
                range: range,
                withTemplate: replacement
            )
        }
        return redacted
    }
}
