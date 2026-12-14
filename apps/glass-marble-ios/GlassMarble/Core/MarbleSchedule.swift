import Foundation

/// The tagged routine schedule shape defined by the Marble parity contract.
/// Legacy host strings decode into the tagged form when they have an exact
/// equivalent. An unrecognized legacy string is preserved for display so the
/// editor can require deliberate migration instead of silently rewriting it.
enum MarbleRoutineSchedule: Equatable, Sendable {
    case interval(everySeconds: Int, startAt: UInt64, endAt: UInt64)
    case cron(expression: String, timezone: String)
    case once(runAt: UInt64, expiresAt: UInt64)
    case legacy(String)

    private enum CodingKeys: String, CodingKey {
        case kind, everySeconds, startAt, endAt, expression, timezone, runAt, expiresAt, spec
    }

    init(from decoder: Decoder) throws {
        if let legacy = try? decoder.singleValueContainer().decode(String.self) {
            self = Self.fromLegacySpec(legacy)
            return
        }
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(String.self, forKey: .kind) {
        case "interval":
            self = .interval(
                everySeconds: try container.decode(Int.self, forKey: .everySeconds),
                startAt: try container.decodeIfPresent(UInt64.self, forKey: .startAt) ?? 0,
                endAt: try container.decodeIfPresent(UInt64.self, forKey: .endAt) ?? 0
            )
        case "cron":
            self = .cron(
                expression: try container.decode(String.self, forKey: .expression),
                timezone: try container.decodeIfPresent(String.self, forKey: .timezone) ?? "local"
            )
        case "once":
            self = .once(
                runAt: try container.decode(UInt64.self, forKey: .runAt),
                expiresAt: try container.decodeIfPresent(UInt64.self, forKey: .expiresAt) ?? 0
            )
        case "legacy":
            guard let spec = try container.decodeIfPresent(String.self, forKey: .spec) else {
                throw DecodingError.dataCorruptedError(
                    forKey: .spec,
                    in: container,
                    debugDescription: "Legacy routine schedule is missing its spec"
                )
            }
            self = Self.fromLegacySpec(spec)
        case let kind:
            throw DecodingError.dataCorruptedError(
                forKey: .kind,
                in: container,
                debugDescription: "Unknown routine schedule kind \(kind)"
            )
        }
    }

    func encode(to encoder: Encoder) throws {
        if case .legacy(let spec) = self {
            throw EncodingError.invalidValue(
                spec,
                EncodingError.Context(
                    codingPath: encoder.codingPath,
                    debugDescription: "Unknown legacy routine schedules must be migrated before saving"
                )
            )
        }
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .interval(let everySeconds, let startAt, let endAt):
            try container.encode("interval", forKey: .kind)
            try container.encode(everySeconds, forKey: .everySeconds)
            try container.encode(startAt, forKey: .startAt)
            try container.encode(endAt, forKey: .endAt)
        case .cron(let expression, let timezone):
            try container.encode("cron", forKey: .kind)
            try container.encode(expression, forKey: .expression)
            try container.encode(timezone, forKey: .timezone)
        case .once(let runAt, let expiresAt):
            try container.encode("once", forKey: .kind)
            try container.encode(runAt, forKey: .runAt)
            try container.encode(expiresAt, forKey: .expiresAt)
        case .legacy:
            preconditionFailure("handled above")
        }
    }

    static func fromLegacySpec(_ spec: String) -> MarbleRoutineSchedule {
        let spec = spec.trimmingCharacters(in: .whitespacesAndNewlines)
        if spec.hasPrefix("every:") {
            let rest = String(spec.dropFirst(6))
            let legacyInterval = { (suffix: Character, multiplier: Int) -> MarbleRoutineSchedule? in
                guard rest.last == suffix, let value = Int(rest.dropLast()) else { return nil }
                let product = value.multipliedReportingOverflow(by: multiplier)
                return product.partialValue >= 60 && !product.overflow
                    ? .interval(everySeconds: product.partialValue, startAt: 0, endAt: 0)
                    : nil
            }
            if let schedule = legacyInterval("m", 60)
                ?? legacyInterval("h", 3_600)
                ?? legacyInterval("d", 86_400) {
                return schedule
            }
        }
        if spec.hasPrefix("daily:") {
            let parts = spec.dropFirst(6).split(separator: ":")
            if parts.count == 2,
               let hour = Int(parts[0]), let minute = Int(parts[1]),
               (0..<24).contains(hour), (0..<60).contains(minute) {
                return .cron(expression: "\(minute) \(hour) * * *", timezone: "local")
            }
        }
        return .legacy(spec)
    }

    /// Exactly five cron fields is the client-side contract check. The host
    /// remains responsible for validating each field's cron syntax.
    static func isValidCronExpression(_ expression: String) -> Bool {
        expression.split(whereSeparator: \.isWhitespace).count == 5
    }

    static func isValidCronTimezone(_ timezone: String) -> Bool {
        timezone == "local" || TimeZone(identifier: timezone) != nil
    }

    static func milliseconds(_ date: Date) -> UInt64 {
        UInt64(max(0, date.timeIntervalSince1970) * 1000)
    }

    static func dateTimeLabel(_ milliseconds: UInt64) -> String {
        Date(timeIntervalSince1970: Double(milliseconds) / 1000)
            .formatted(date: .abbreviated, time: .shortened)
    }

    /// What the person reads in the Scheduled list.
    var summary: String {
        switch self {
        case .interval(let everySeconds, let startAt, let endAt):
            var label = Self.intervalSummary(everySeconds)
            if startAt > 0 { label += " from \(Self.dateTimeLabel(startAt))" }
            if endAt > 0 { label += " until \(Self.dateTimeLabel(endAt))" }
            return label
        case .cron(let expression, let timezone):
            var label = Self.cronSummary(expression)
            if timezone != "local" { label += " · \(timezone)" }
            return label
        case .once(let runAt, let expiresAt):
            var label = "Once at \(Self.dateTimeLabel(runAt))"
            if expiresAt > 0 { label += " · expires \(Self.dateTimeLabel(expiresAt))" }
            return label
        case .legacy(let spec):
            return MarbleSchedule(spec: spec)?.summary ?? spec
        }
    }

    private static func intervalSummary(_ seconds: Int) -> String {
        if seconds % 86_400 == 0 {
            let days = seconds / 86_400
            return days == 1 ? "Every day" : "Every \(days) days"
        }
        if seconds % 3_600 == 0 {
            let hours = seconds / 3_600
            return hours == 1 ? "Every hour" : "Every \(hours) hours"
        }
        if seconds % 60 == 0 {
            let minutes = seconds / 60
            return minutes == 1 ? "Every minute" : "Every \(minutes) minutes"
        }
        return seconds == 1 ? "Every second" : "Every \(seconds) seconds"
    }

    private static func cronSummary(_ expression: String) -> String {
        let fields = expression.split(whereSeparator: \.isWhitespace).map(String.init)
        guard fields.count == 5 else { return "Custom cron schedule" }
        let minute = fields[0]
        let hour = fields[1]
        let dayOfMonth = fields[2]
        let month = fields[3]
        let dayOfWeek = fields[4]
        if minute.hasPrefix("*/"), minute.dropFirst(2).allSatisfy(\.isNumber),
           hour == "*", dayOfMonth == "*", month == "*", dayOfWeek == "*",
           let everyMinute = Int(minute.dropFirst(2)) {
            let seconds = everyMinute.multipliedReportingOverflow(by: 60)
            if !seconds.overflow { return intervalSummary(seconds.partialValue) }
        }
        if let minuteValue = Int(minute), let hourValue = Int(hour),
           (0..<60).contains(minuteValue), (0..<24).contains(hourValue),
           dayOfMonth == "*", month == "*" {
            let time = String(format: "%d:%02d", hourValue, minuteValue)
            switch dayOfWeek {
            case "*": return "Every day at \(time)"
            case "1-5": return "Weekdays at \(time)"
            case "0-4": return "Sunday to Thursday at \(time)"
            case "0", "7": return "Sundays at \(time)"
            case "1": return "Mondays at \(time)"
            case "2": return "Tuesdays at \(time)"
            case "3": return "Wednesdays at \(time)"
            case "4": return "Thursdays at \(time)"
            case "5": return "Fridays at \(time)"
            case "6": return "Saturdays at \(time)"
            default: break
            }
        }
        return "Custom cron: \(expression)"
    }
}

extension MarbleRoutineSchedule: Codable {}

/// Plain-language rendering and parsing of the host's original routine specs
/// (`every:<N>m`, `every:<N>h`, `daily:HH:MM`). Kept for compatibility with
/// older state documents and cached transcripts.
public enum MarbleSchedule: Equatable, Sendable {
    case everyMinutes(Int)
    case everyHours(Int)
    case daily(hour: Int, minute: Int)

    /// Parse a host spec; nil when it is some other valid-but-unmapped form.
    public init?(spec: String) {
        let spec = spec.trimmingCharacters(in: .whitespacesAndNewlines)
        if spec.hasPrefix("every:") {
            let rest = String(spec.dropFirst(6))
            if rest.hasSuffix("m"), let n = Int(rest.dropLast()) {
                self = .everyMinutes(n); return
            }
            if rest.hasSuffix("h"), let n = Int(rest.dropLast()) {
                self = .everyHours(n); return
            }
            return nil
        }
        if spec.hasPrefix("daily:") {
            let parts = spec.dropFirst(6).split(separator: ":")
            guard parts.count == 2,
                  let hour = Int(parts[0]), let minute = Int(parts[1]),
                  (0..<24).contains(hour), (0..<60).contains(minute) else { return nil }
            self = .daily(hour: hour, minute: minute); return
        }
        return nil
    }

    /// The wire spec the host understands.
    public var spec: String {
        switch self {
        case .everyMinutes(let n): return "every:\(n)m"
        case .everyHours(let n): return "every:\(n)h"
        case .daily(let hour, let minute):
            return String(format: "daily:%02d:%02d", hour, minute)
        }
    }

    /// What the person reads in the Scheduled list.
    public var summary: String {
        switch self {
        case .everyMinutes(let n):
            return n == 1 ? "Every minute" : "Every \(n) minutes"
        case .everyHours(let n):
            return n == 1 ? "Every hour" : "Every \(n) hours"
        case .daily(let hour, let minute):
            return String(format: "Every day at %d:%02d", hour, minute)
        }
    }
}
