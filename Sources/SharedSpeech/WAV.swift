import Foundation

enum WAV {
    static let sampleRate = 16_000

    /// 32-bit float, mono, 16 kHz. Values are clamped; NaN becomes silence.
    static func encode(_ samples: [Float]) -> Data {
        let byteCount = samples.count * 4
        var data = Data(capacity: 44 + byteCount)
        func text(_ value: String) { data.append(contentsOf: value.utf8) }
        func u16(_ value: UInt16) { withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) } }
        func u32(_ value: UInt32) { withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) } }

        text("RIFF"); u32(UInt32(36 + byteCount)); text("WAVE")
        text("fmt "); u32(16)
        u16(3) // IEEE float
        u16(1) // mono
        u32(UInt32(sampleRate)); u32(UInt32(sampleRate * 4))
        u16(4); u16(32)
        text("data"); u32(UInt32(byteCount))

        let clean = samples.map { sample -> UInt32 in
            let value = sample.isNaN ? 0 : min(1, max(-1, sample))
            return value.bitPattern.littleEndian
        }
        clean.withUnsafeBytes { data.append(contentsOf: $0) }
        return data
    }
}
