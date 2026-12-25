import Darwin
import Foundation
import Testing
@testable import SharedSpeech

/// Stands in for `model-service` for one connection, on its own thread.
final class StubService: @unchecked Sendable {
    let folder: URL
    private let listener: Int32

    /// - Parameter answer: gets an open connection, and closes when it returns.
    init(_ answer: @escaping @Sendable (Connection) -> Void) throws {
        // Socket paths must be short, and the usual temporary folder is long.
        folder = URL(fileURLWithPath: "/tmp/lms-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
        listener = socket(AF_UNIX, SOCK_STREAM, 0)
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let path = folder.appendingPathComponent("service.sock").path
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: Array(path.utf8)) }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        try #require(bound == 0 && listen(listener, 4) == 0)
        let listener = listener
        Thread.detachNewThread {
            let descriptor = accept(listener, nil, nil)
            guard descriptor >= 0 else { return }
            answer(Connection(handle: FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)))
        }
    }

    deinit {
        close(listener)
        try? FileManager.default.removeItem(at: folder)
    }

    struct Connection {
        let handle: FileHandle

        func line() -> [String: Any] {
            var data = Data()
            while let byte = try? handle.read(upToCount: 1), byte != Data("\n".utf8) { data += byte }
            return (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
        }
        func say(_ line: String) { try? handle.write(contentsOf: Data((line + "\n").utf8)) }
        /// Reads the greeting and the request, and returns both with the audio.
        func request() -> (hello: [String: Any], request: [String: Any], audio: [Float]) {
            let hello = line()
            say(#"{"type":"welcome","version":1}"#)
            let request = line()
            let count = request["samples"] as? Int ?? 0
            var data = Data()
            while data.count < count * 4, let more = try? handle.read(upToCount: count * 4 - data.count) { data += more }
            return (hello, request, data.withUnsafeBytes { Array($0.bindMemory(to: Float.self)) })
        }
    }
}

final class Box<Value>: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: Value
    init(_ value: Value) { stored = value }
    var value: Value {
        get { lock.withLock { stored } }
        set { lock.withLock { stored = newValue } }
    }
}

@Suite struct ServiceTranscriberTests {
    func client(_ service: StubService, timeout: TimeInterval = 5) -> ServiceTranscriber {
        ServiceTranscriber(folder: service.folder, app: "com.example.App", timeout: timeout)
    }

    @Test func sendsTheAudioAndReturnsTheText() async throws {
        let audio = (0..<200_000).map { Float($0 % 100) / 100 }
        let problem = Box("not called")
        let service = try StubService { connection in
            let (hello, request, heard) = connection.request()
            let right = hello["type"] as? String == "hello" && hello["version"] as? Int == 1
                && hello["app"] as? String == "com.example.app"
                && request["type"] as? String == "transcribe" && request["language"] as? String == "hi"
            problem.value = right && heard == audio ? "" : "\(hello) \(request) \(heard.count)"
            connection.say(#"{"type":"news-from-the-future"}"#)
            connection.say(#"{"type":"transcript","request":1,"text":"नमस्ते","language":"hi","complete":false}"#)
        }
        let result = try await client(service).transcribe(audio, language: "hi")
        #expect(problem.value == "")
        #expect(result == Transcript(text: "नमस्ते", isComplete: false))
    }

    @Test func passesOnWhyItFailed() async throws {
        let service = try StubService { connection in
            _ = connection.request()
            connection.say(#"{"type":"failed","request":1,"reason":"No speech model is chosen yet."}"#)
        }
        await #expect(throws: SharedSpeechError.failed("No speech model is chosen yet.")) {
            try await client(service).transcribe([0.1], language: nil)
        }
    }

    @Test func passesOnWhyTheAppWasRejected() async throws {
        let service = try StubService { connection in
            _ = connection.line()
            connection.say(#"{"type":"rejected","reason":"too old"}"#)
        }
        await #expect(throws: SharedSpeechError.failed("too old")) {
            try await client(service).transcribe([0.1], language: nil)
        }
    }

    @Test func saysWhenNoServiceIsRunning() async throws {
        let nowhere = ServiceTranscriber(folder: URL(fileURLWithPath: "/tmp/lms-nowhere"))
        await #expect(throws: SharedSpeechError.notRunning) {
            try await nowhere.transcribe([0.1], language: nil)
        }
    }

    @Test func aServiceThatDiesIsUnreachable() async throws {
        let service = try StubService { _ = $0.request() }
        await #expect(throws: SharedSpeechError.unreachable) {
            try await client(service).transcribe([0.1], language: nil)
        }
    }

    @Test(.timeLimit(.minutes(1))) func givesUpAfterTheTimeout() async throws {
        let service = try StubService { connection in
            _ = connection.request()
            _ = connection.line()
        }
        let start = ContinuousClock.now
        await #expect(throws: SharedSpeechError.unreachable) {
            try await client(service, timeout: 0.3).transcribe([0.1], language: nil)
        }
        #expect(ContinuousClock.now - start < .seconds(2))
    }

    @Test(.timeLimit(.minutes(1))) func cancellingClosesTheConnectionSoon() async throws {
        let (started, closed) = (Box(false), Box(false))
        let service = try StubService { connection in
            _ = connection.request()
            started.value = true
            _ = connection.line()  // Returns when the client closes.
            closed.value = true
        }
        let client = client(service, timeout: 60)
        let task = Task { try await client.transcribe([0.1], language: nil) }
        while !started.value { try await Task.sleep(for: .milliseconds(5)) }
        let start = ContinuousClock.now
        task.cancel()
        await #expect(throws: CancellationError.self) { try await task.value }
        while !closed.value { try await Task.sleep(for: .milliseconds(5)) }
        #expect(ContinuousClock.now - start < .seconds(2))
    }

    @Test func appNamesFitTheServicesRules() {
        #expect(ServiceTranscriber.appName("com.Example.My_App") == "com.example.my-app")
        #expect(ServiceTranscriber.appName("speech-probe") == "local.speech-probe")
    }
}
