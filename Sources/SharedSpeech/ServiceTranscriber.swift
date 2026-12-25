import Foundation

/// Uses the speech model in the shared model service, `model-service`.
///
/// The messages are described in `crates/client/src/protocol.rs`.
public struct ServiceTranscriber: SpeechTranscriber {
    private let socket: String
    private let app: String
    private let timeout: TimeInterval

    /// - Parameters:
    ///   - folder: where the service runs, if not the usual place.
    ///   - app: the app's bundle identifier. Apps take turns under this name.
    ///   - timeout: seconds for everything, including loading the model.
    public init(
        folder: URL = .applicationSupportDirectory.appending(path: "LocalModelService"),
        app: String = Bundle.main.bundleIdentifier ?? ProcessInfo.processInfo.processName,
        timeout: TimeInterval = 60
    ) {
        socket = folder.appending(path: "service.sock").path(percentEncoded: false)
        self.app = Self.appName(app)
        self.timeout = timeout
    }

    /// At most ten minutes of audio. Without a language, the user's setting or
    /// the model decides.
    public func transcribe(_ samples: [Float], language: String? = nil) async throws -> Transcript {
        let call = ServiceCall(timeout: timeout)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                // Waiting for the service would block a thread that Swift needs
                // for other tasks.
                Thread.detachNewThread {
                    continuation.resume(with: Result {
                        try call.run(socket: socket, app: app, samples: samples, language: language)
                    })
                }
            }
        } onCancel: {
            call.cancel()
        }
    }

    /// The service allows lowercase letters, digits and hyphens in at least two
    /// parts separated by dots.
    static func appName(_ name: String) -> String {
        let allowed = name.lowercased().map { character in
            character.isASCII && (character.isLetter || character.isNumber || character == ".") ? character : "-"
        }
        return allowed.contains(".") ? String(allowed) : "local." + String(allowed)
    }
}

/// One request on its own connection. Closing the connection cancels it.
private final class ServiceCall: @unchecked Sendable {
    /// How often to look whether the app cancelled, in microseconds.
    private static let look: Int32 = 50_000

    private let deadline: ContinuousClock.Instant
    private let lock = NSLock()
    private var isCancelled = false
    // Only used by the thread that calls `run`.
    private var descriptor: Int32 = -1
    private var received = Data()

    init(timeout: TimeInterval) { deadline = .now + .seconds(timeout) }

    func cancel() { lock.withLock { isCancelled = true } }

    func run(socket path: String, app: String, samples: [Float], language: String?) throws -> Transcript {
        try connect(to: path)
        defer { close(descriptor) }

        try send(Hello(version: 1, app: app))
        let greeting = try receive()
        guard greeting.type == "welcome" else {
            throw greeting.reason.map(SharedSpeechError.failed) ?? SharedSpeechError.invalidResponse
        }
        try send(Request(samples: samples.count, language: language))
        // Every Mac stores numbers in the order the service expects.
        try samples.withUnsafeBytes(send)
        while true {
            let reply = try receive()
            switch reply.type {
            case "transcript":
                guard let text = reply.text else { throw SharedSpeechError.invalidResponse }
                return Transcript(text: text, isComplete: reply.complete ?? true)
            case "failed": throw SharedSpeechError.failed(reply.reason ?? "")
            default: continue  // Something a newer service says.
            }
        }
    }

    private func connect(to path: String) throws {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let fits = withUnsafeMutableBytes(of: &address.sun_path) { space in
            guard path.utf8.count < space.count else { return false }
            space.copyBytes(from: path.utf8)
            return true
        }
        guard fits else { throw SharedSpeechError.notRunning }

        descriptor = socket(AF_UNIX, SOCK_STREAM, 0)
        guard descriptor >= 0 else { throw SharedSpeechError.unreachable }
        _ = fcntl(descriptor, F_SETFD, FD_CLOEXEC)
        var look = timeval(tv_sec: 0, tv_usec: Self.look)
        var yes: Int32 = 1
        setsockopt(descriptor, SOL_SOCKET, SO_RCVTIMEO, &look, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(descriptor, SOL_SOCKET, SO_SNDTIMEO, &look, socklen_t(MemoryLayout<timeval>.size))
        // Without this, writing to a service that went away ends the app.
        setsockopt(descriptor, SOL_SOCKET, SO_NOSIGPIPE, &yes, socklen_t(MemoryLayout<Int32>.size))
        let connected = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(descriptor, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard connected == 0 else {
            close(descriptor)
            throw SharedSpeechError.notRunning
        }
    }

    /// Whether to go on after reading or writing stopped early.
    private func check() throws {
        let reason = errno
        if lock.withLock({ isCancelled }) { throw CancellationError() }
        guard [EAGAIN, EINTR].contains(reason), .now < deadline else { throw SharedSpeechError.unreachable }
    }

    private func send(_ message: some Encodable) throws {
        try (JSONEncoder().encode(message) + Data("\n".utf8)).withUnsafeBytes(send)
    }

    private func send(_ bytes: UnsafeRawBufferPointer) throws {
        var rest = bytes[...]
        while !rest.isEmpty {
            let count = write(descriptor, UnsafeRawBufferPointer(rebasing: rest).baseAddress, rest.count)
            if count > 0 { rest = rest.dropFirst(count) } else { try check() }
        }
    }

    private func receive() throws -> Reply {
        while true {
            if let end = received.firstIndex(of: UInt8(ascii: "\n")) {
                defer { received = Data(received[(end + 1)...]) }
                guard let reply = try? JSONDecoder().decode(Reply.self, from: received[..<end]) else {
                    throw SharedSpeechError.invalidResponse
                }
                return reply
            }
            var piece = [UInt8](repeating: 0, count: 4096)
            let count = read(descriptor, &piece, piece.count)
            if count > 0 {
                received += piece[..<count]
            } else if count == 0 {
                throw SharedSpeechError.unreachable
            } else {
                try check()
            }
        }
    }
}

private struct Hello: Encodable {
    var type = "hello"
    var version: Int
    var app: String
}

private struct Request: Encodable {
    var type = "transcribe"
    var request = 1
    var samples: Int
    var language: String?
}

private struct Reply: Decodable {
    var type: String
    var reason: String?
    var text: String?
    var complete: Bool?
}
