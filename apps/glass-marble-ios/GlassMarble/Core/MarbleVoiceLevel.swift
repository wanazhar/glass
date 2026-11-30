import Foundation

enum MarbleVoiceLevel {
    static func normalized(samples: UnsafeBufferPointer<Float>) -> CGFloat {
        guard !samples.isEmpty else { return 0 }
        let meanSquare = samples.reduce(Float.zero) { $0 + $1 * $1 } / Float(samples.count)
        let decibels = 10 * log10(max(meanSquare, 0.000_000_01))
        return CGFloat(min(1, max(0, (decibels + 55) / 45)))
    }
}
