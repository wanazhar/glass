import Foundation

enum MarbleMessageTime {
    static func date(_ raw: UInt64) -> Date? {
        let seconds = raw >= 100_000_000_000 ? Double(raw) / 1_000 : Double(raw)
        guard seconds >= 31_536_000 else { return nil }
        return Date(timeIntervalSince1970: seconds)
    }

    static func relativeLabel(_ raw: UInt64, now: Date = .now, locale: Locale = .current) -> String? {
        guard let date = date(raw) else { return nil }
        let formatter = RelativeDateTimeFormatter()
        formatter.locale = locale
        formatter.dateTimeStyle = .named
        return formatter.localizedString(for: min(date, now), relativeTo: now)
    }
}
