// speech-probe FILE [RUNS]: transcribes an audio file with the shared model and
// prints the text, the time taken and this process's memory use.
import AVFoundation
import Foundation
import SharedSpeech

func samples(from file: URL) throws -> [Float] {
    let input = try AVAudioFile(forReading: file)
    let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 16_000, channels: 1, interleaved: false)!
    guard let converter = AVAudioConverter(from: input.processingFormat, to: format) else {
        throw CocoaError(.fileReadCorruptFile)
    }
    var output: [Float] = []
    var ended = false
    while true {
        let chunk = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 16_000)!
        var failure: NSError?
        let status = converter.convert(to: chunk, error: &failure) { _, state in
            let buffer = AVAudioPCMBuffer(pcmFormat: input.processingFormat, frameCapacity: 16_384)!
            if ended || (try? input.read(into: buffer)) == nil || buffer.frameLength == 0 {
                ended = true
                state.pointee = .endOfStream
                return nil
            }
            state.pointee = .haveData
            return buffer
        }
        if let failure { throw failure }
        output += UnsafeBufferPointer(start: chunk.floatChannelData![0], count: Int(chunk.frameLength))
        if status == .endOfStream || chunk.frameLength == 0 { return output }
    }
}

func footprintMB() -> Double {
    var info = rusage_info_v4()
    let result = withUnsafeMutablePointer(to: &info) {
        $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, $0) }
    }
    return result == 0 ? Double(info.ri_phys_footprint) / 1_048_576 : 0
}

let arguments = CommandLine.arguments
guard arguments.count >= 2 else {
    print("usage: speech-probe FILE [RUNS]")
    exit(2)
}
do {
    let audio = try samples(from: URL(fileURLWithPath: arguments[1]))
    let speech = HexTranscriber()
    let selection = try await speech.selection()
    print("model \(selection.model), language \(selection.language), audio \(audio.count / 16) ms")
    let warming = ContinuousClock.now
    try await speech.warmUp()
    print("warm-up: \(Int((ContinuousClock.now - warming) / .milliseconds(1))) ms")
    for run in 1...max(1, arguments.count > 2 ? Int(arguments[2]) ?? 1 : 1) {
        let start = ContinuousClock.now
        let result = try await speech.transcribe(audio)
        let took = (ContinuousClock.now - start) / .milliseconds(1)
        print("run \(run): \(Int(took)) ms: \(result.text)")
    }
    print(String(format: "this process: %.1f MB", footprintMB()))
} catch {
    print("failed: \(error)")
    exit(1)
}
