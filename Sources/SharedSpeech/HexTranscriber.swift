import Foundation

/// Transcribes with the model the user already has loaded in Hex, so this app
/// doesn't load one of its own. Audio only goes to 127.0.0.1.
public struct HexTranscriber: SpeechTranscriber {
    /// The model and language the user chose in Hex.
    public struct Selection: Sendable, Equatable, Decodable {
        public var model: String
        public var language: String
    }

    private let discoveryFile: URL
    private let session: URLSession
    private let timeout: TimeInterval

    /// - Parameter timeout: how long to wait before giving up, for example when
    ///   Hex is busy with the user's own dictation.
    public init(timeout: TimeInterval = 10) {
        self.init(discoveryFile: HexDiscovery.defaultFile, configuration: .ephemeral, timeout: timeout)
    }

    init(discoveryFile: URL, configuration: URLSessionConfiguration, timeout: TimeInterval) {
        self.discoveryFile = discoveryFile
        self.timeout = timeout
        // Never send audio or the token through a proxy, or on to a redirect.
        configuration.connectionProxyDictionary = [:]
        configuration.urlCache = nil
        configuration.timeoutIntervalForResource = timeout
        session = URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
    }

    public func transcribe(_ samples: [Float], language: String? = nil) async throws -> Transcript {
        guard !samples.isEmpty else { return Transcript(text: "") }
        // Read every time: Hex picks a new port and token whenever it restarts.
        let hex = try HexDiscovery.load(from: discoveryFile)
        let selection = try await selection(of: hex)
        let (status, body) = try await sendInTurn(
            hex, "/transcriptions",
            query: ["model": selection.model, "language": language ?? selection.language],
            contentType: "audio/wav", body: WAV.encode(samples)
        )
        guard status == 200 else { throw refusal(status, body) }
        struct Reply: Decodable { var transcript: String }
        guard let reply = try? JSONDecoder().decode(Reply.self, from: body) else {
            throw SharedSpeechError.invalidResponse
        }
        return Transcript(text: reply.transcript, model: selection.model)
    }

    /// The model Hex has loaded. Asking never loads or switches a model.
    public func selection() async throws -> Selection {
        try await selection(of: HexDiscovery.load(from: discoveryFile))
    }

    /// Gets Hex's model ready, for example as the user starts speaking.
    public func warmUp() async throws {
        let hex = try HexDiscovery.load(from: discoveryFile)
        let selection = try await selection(of: hex)
        let (status, body) = try await sendInTurn(
            hex, "/models/\(selection.model)/prepare",
            query: ["language": selection.language], contentType: nil, body: Data()
        )
        guard status == 200 else { throw refusal(status, body) }
        // The reply is an event stream: 200 only means it started. The last
        // event says how it went.
        struct Event: Decodable { var type: String; var code: String? }
        let last = String(decoding: body, as: UTF8.self)
            .split(separator: "\n")
            .filter { $0.hasPrefix("data: ") }
            .last
            .flatMap { try? JSONDecoder().decode(Event.self, from: Data($0.dropFirst(6).utf8)) }
        switch last?.type {
        case "ok": return
        case "error": throw SharedSpeechError.refused(status: status, code: last?.code ?? "unknown")
        default: throw SharedSpeechError.invalidResponse
        }
    }

    /// Hex takes one clip and one warm-up at a time and refuses the rest, so
    /// two apps speaking together would fail. Wait for a turn instead, until
    /// the timeout.
    private func sendInTurn(
        _ hex: HexDiscovery, _ path: String, query: [String: String], contentType: String?, body: Data
    ) async throws -> (Int, Data) {
        let deadline = ContinuousClock.now + .seconds(timeout)
        while true {
            do {
                let (status, reply) = try await send(hex, "POST", path, query: query, contentType: contentType, body: body)
                let busy = status != 200 && ["queue-full", "prepare-busy"].contains(code(in: reply))
                guard busy, ContinuousClock.now < deadline else { return (status, reply) }
            } catch is ConnectionDropped {
                // Hex refuses without reading the audio, so its refusal can be
                // lost and the connection just drops. If Hex has quit instead,
                // the next attempt can't connect and fails at once.
                guard ContinuousClock.now < deadline else { throw SharedSpeechError.unreachable }
            }
            // Random, so waiting apps don't keep colliding.
            try await Task.sleep(for: .milliseconds(Int.random(in: 20...60)))
        }
    }

    /// Hex has no route that only reports the loaded model. Asking for a live
    /// stream in a language that doesn't exist is refused with the model and
    /// language it does have, and no stream starts.
    private func selection(of hex: HexDiscovery) async throws -> Selection {
        let request = Data(#"{"sampleFormat":"f32le","sampleRate":16000,"language":"zz"}"#.utf8)
        let (status, body): (Int, Data)
        do {
            (status, body) = try await send(
                hex, "POST", "/streams", contentType: "application/json", body: request
            )
        } catch is ConnectionDropped { throw SharedSpeechError.unreachable }
        guard status == 409, code(in: body) == "model-mismatch" else { throw refusal(status, body) }
        guard let selection = try? JSONDecoder().decode(Selection.self, from: body) else {
            throw SharedSpeechError.invalidResponse
        }
        return selection
    }

    private func send(
        _ hex: HexDiscovery, _ method: String, _ path: String,
        query: [String: String] = [:], contentType: String?, body: Data
    ) async throws -> (Int, Data) {
        var parts = URLComponents()
        parts.scheme = "http"
        parts.host = "127.0.0.1"
        parts.port = Int(hex.port)
        parts.path = path
        if !query.isEmpty {
            parts.queryItems = query.sorted { $0.key < $1.key }.map { URLQueryItem(name: $0.key, value: $0.value) }
        }
        guard let url = parts.url else { throw SharedSpeechError.invalidResponse }
        var request = URLRequest(url: url, timeoutInterval: timeout)
        request.httpMethod = method
        request.httpBody = body
        request.setValue("Bearer \(hex.token)", forHTTPHeaderField: "Authorization")
        request.setValue(String(body.count), forHTTPHeaderField: "Content-Length")
        if let contentType { request.setValue(contentType, forHTTPHeaderField: "Content-Type") }
        do {
            let (data, response) = try await session.data(for: request)
            guard let http = response as? HTTPURLResponse else { throw SharedSpeechError.invalidResponse }
            return (http.statusCode, data)
        } catch let error as URLError {
            if error.code == .cancelled { throw CancellationError() }
            if error.code == .networkConnectionLost { throw ConnectionDropped() }
            throw SharedSpeechError.unreachable
        }
    }

    private func code(in body: Data) -> String? {
        struct Failure: Decodable { var code: String }
        return (try? JSONDecoder().decode(Failure.self, from: body))?.code
    }

    private func refusal(_ status: Int, _ body: Data) -> SharedSpeechError {
        .refused(status: status, code: code(in: body) ?? "unknown")
    }
}

private struct ConnectionDropped: Error {}

private final class NoRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession, task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest
    ) async -> URLRequest? { nil }
}
