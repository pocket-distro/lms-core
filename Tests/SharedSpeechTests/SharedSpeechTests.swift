import Foundation
import Testing
@testable import SharedSpeech

/// Answers requests in place of Hex. The handler is shared, so tests that use
/// it run one at a time.
final class StubHex: URLProtocol {
    nonisolated(unsafe) static var handler: (URLRequest) throws -> (Int, String) = { _ in (500, "") }
    nonisolated(unsafe) static var requests: [URLRequest] = []

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.requests.append(request)
        do {
            let (status, body) = try Self.handler(request)
            let response = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: nil, headerFields: nil)!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: Data(body.utf8))
            client?.urlProtocolDidFinishLoading(self)
        } catch { client?.urlProtocol(self, didFailWithError: error) }
    }
    override func stopLoading() {}
}

func discoveryFile(
    version: String = "2", pid: Int32 = getpid(), mode: Int = 0o600
) throws -> URL {
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("lms-\(UUID().uuidString).json")
    try Data(#"{"port":4321,"token":"t0ken","apiVersion":"\#(version)","pid":\#(pid)}"#.utf8).write(to: file)
    try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: file.path)
    return file
}

func client(_ file: URL, timeout: TimeInterval = 5) -> HexTranscriber {
    let configuration = URLSessionConfiguration.ephemeral
    configuration.protocolClasses = [StubHex.self]
    return HexTranscriber(discoveryFile: file, configuration: configuration, timeout: timeout)
}

let held = #"{"code":"model-mismatch","language":"en","model":"cohere_transcribe_2"}"#

@Suite(.serialized) struct HexTranscriberTests {
    init() { StubHex.requests = [] }

    @Test func usesTheModelTheUserChose() async throws {
        StubHex.handler = { $0.url!.path == "/streams" ? (409, held) : (200, #"{"transcript":"hello","durationMs":10}"#) }
        let result = try await client(discoveryFile()).transcribe([0.1, 0.2], language: nil)
        #expect(result == Transcript(text: "hello", model: "cohere_transcribe_2"))
        #expect(StubHex.requests.allSatisfy {
            $0.url!.host == "127.0.0.1" && $0.url!.port == 4321
                && $0.value(forHTTPHeaderField: "Authorization") == "Bearer t0ken"
        })
        #expect(StubHex.requests.last?.url?.query == "language=en&model=cohere_transcribe_2")
    }

    @Test func passesTheRequestedLanguage() async throws {
        StubHex.handler = { $0.url!.path == "/streams" ? (409, held) : (200, #"{"transcript":"","durationMs":1}"#) }
        _ = try await client(discoveryFile()).transcribe([0], language: "hi")
        #expect(StubHex.requests.last?.url?.query == "language=hi&model=cohere_transcribe_2")
    }

    @Test func sendsNothingForEmptyAudio() async throws {
        #expect(try await client(discoveryFile()).transcribe([]).text == "")
        #expect(StubHex.requests.isEmpty)
    }

    @Test func reportsRefusalsAndBadReplies() async throws {
        StubHex.handler = { _ in (503, #"{"code":"model-not-loaded"}"#) }
        await #expect(throws: SharedSpeechError.refused(status: 503, code: "model-not-loaded")) {
            try await client(discoveryFile()).transcribe([0])
        }
        StubHex.handler = { $0.url!.path == "/streams" ? (409, held) : (200, "not json") }
        await #expect(throws: SharedSpeechError.invalidResponse) {
            try await client(discoveryFile()).transcribe([0])
        }
        StubHex.handler = { _ in throw URLError(.cannotConnectToHost) }
        await #expect(throws: SharedSpeechError.unreachable) {
            try await client(discoveryFile()).transcribe([0])
        }
        StubHex.handler = { _ in throw URLError(.cancelled) }
        await #expect(throws: CancellationError.self) {
            try await client(discoveryFile()).transcribe([0])
        }
    }

    @Test func noticesAFailedWarmUp() async throws {
        // Replies copied from Hex's own format.
        let loading = "data: {\"type\":\"loading\"}\n\n"
        StubHex.handler = { $0.url!.path == "/streams" ? (409, held) : (200, loading + "data: {\"type\":\"ok\"}\n\n") }
        try await client(discoveryFile()).warmUp()
        StubHex.handler = {
            $0.url!.path == "/streams" ? (409, held)
                : (200, loading + "data: {\"code\":\"load-failed\",\"message\":\"m\",\"type\":\"error\"}\n\n")
        }
        await #expect(throws: SharedSpeechError.refused(status: 200, code: "load-failed")) {
            try await client(discoveryFile()).warmUp()
        }
        StubHex.handler = { $0.url!.path == "/streams" ? (409, held) : (200, loading) }
        await #expect(throws: SharedSpeechError.invalidResponse) {
            try await client(discoveryFile()).warmUp()
        }
    }

    @Test func waitsItsTurnWhenAnotherAppIsTranscribing() async throws {
        let refusals = Counter()
        StubHex.handler = {
            if $0.url!.path == "/streams" { return (409, held) }
            if refusals.value < 3 { refusals.add(); return (429, #"{"code":"queue-full"}"#) }
            return (200, #"{"transcript":"my turn","durationMs":1}"#)
        }
        #expect(try await client(discoveryFile()).transcribe([0]).text == "my turn")

        let drops = Counter()
        StubHex.handler = {
            if $0.url!.path == "/streams" { return (409, held) }
            if drops.value < 2 { drops.add(); throw URLError(.networkConnectionLost) }
            return (200, #"{"transcript":"after a drop","durationMs":1}"#)
        }
        #expect(try await client(discoveryFile()).transcribe([0]).text == "after a drop")

        let busy = Counter()
        StubHex.handler = {
            if $0.url!.path == "/streams" { return (409, held) }
            if busy.value < 2 { busy.add(); return (409, #"{"code":"prepare-busy"}"#) }
            return (200, "data: {\"type\":\"ok\"}\n\n")
        }
        try await client(discoveryFile()).warmUp()
    }

    @Test func stopsWaitingAtTheTimeout() async throws {
        StubHex.handler = { $0.url!.path == "/streams" ? (409, held) : (429, #"{"code":"queue-full"}"#) }
        await #expect(throws: SharedSpeechError.refused(status: 429, code: "queue-full")) {
            try await client(discoveryFile(), timeout: 0.3).transcribe([0])
        }
    }
}

@Suite struct DiscoveryTests {
    @Test func acceptsAPrivateFile() throws {
        #expect(try HexDiscovery.load(from: discoveryFile()).port == 4321)
    }

    @Test func rejectsWhatItCannotTrust() throws {
        let missing = URL(fileURLWithPath: "/nonexistent/local-api.json")
        #expect(throws: SharedSpeechError.notRunning) { try HexDiscovery.load(from: missing) }
        #expect(throws: SharedSpeechError.untrustedDiscovery) { try HexDiscovery.load(from: discoveryFile(mode: 0o644)) }
        #expect(throws: SharedSpeechError.unsupportedVersion("3")) { try HexDiscovery.load(from: discoveryFile(version: "3")) }
        #expect(throws: SharedSpeechError.notRunning) { try HexDiscovery.load(from: discoveryFile(pid: 99_999_999)) }
        let link = FileManager.default.temporaryDirectory.appendingPathComponent("lms-\(UUID().uuidString)")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: discoveryFile())
        #expect(throws: SharedSpeechError.untrustedDiscovery) { try HexDiscovery.load(from: link) }
    }
}

@Suite struct WAVTests {
    @Test func writesAValidFloatFile() {
        let data = WAV.encode([0, 2, -2, .nan])
        #expect(data.count == 44 + 16)
        #expect(String(decoding: data[0..<4], as: UTF8.self) == "RIFF")
        #expect(data[20] == 3 && data[22] == 1 && data[34] == 32)
        let values = data[44...].withUnsafeBytes { raw in (0..<4).map { raw.loadUnaligned(fromByteOffset: $0 * 4, as: Float.self) } }
        #expect(values == [0, 1, -1, 0])
    }
}

struct Fixed: SpeechTranscriber {
    var result: Result<String, any Error>
    func transcribe(_ samples: [Float], language: String?) async throws -> Transcript {
        try Transcript(text: result.get())
    }
}

final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    var value: Int { lock.withLock { count } }
    func add() { lock.withLock { count += 1 } }
}

@Suite struct FallbackTests {
    @Test func leavesTheAppsEngineUnloadedWhileTheSharedOneWorks() async throws {
        let loads = Counter()
        let speech = FallbackTranscriber(primary: Fixed(result: .success("shared"))) {
            loads.add(); return Fixed(result: .success("own"))
        }
        #expect(try await speech.transcribe([0], language: nil).text == "shared")
        #expect(loads.value == 0)
    }

    @Test func loadsTheAppsEngineOnceWhenTheSharedOneFails() async throws {
        let loads = Counter()
        let speech = FallbackTranscriber(primary: Fixed(result: .failure(SharedSpeechError.notRunning))) {
            loads.add(); return Fixed(result: .success("own"))
        }
        for _ in 0..<3 { #expect(try await speech.transcribe([0], language: nil).text == "own") }
        #expect(loads.value == 1)
        #expect(await speech.lastFallbackReason as? SharedSpeechError == .notRunning)
    }

    @Test func doesNotLoadAnythingAfterACancel() async {
        let loads = Counter()
        let speech = FallbackTranscriber(primary: Fixed(result: .failure(CancellationError()))) {
            loads.add(); return Fixed(result: .success("own"))
        }
        await #expect(throws: CancellationError.self) { try await speech.transcribe([0], language: nil) }
        #expect(loads.value == 0)
    }
}
