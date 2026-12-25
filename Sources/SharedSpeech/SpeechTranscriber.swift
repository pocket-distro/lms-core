/// Turns speech into text. An app calls this and doesn't need to know which
/// model answers, or which process that model is loaded in.
public protocol SpeechTranscriber: Sendable {
    /// - Parameters:
    ///   - samples: mono audio at 16 kHz, each value in -1...1.
    ///   - language: a code such as `en`, or nil for the user's own setting.
    func transcribe(_ samples: [Float], language: String?) async throws -> Transcript
}

public struct Transcript: Sendable, Equatable {
    public var text: String
    /// The model that produced the text, when known.
    public var model: String?
    /// False if the model stopped before the end of the audio.
    public var isComplete: Bool

    public init(text: String, model: String? = nil, isComplete: Bool = true) {
        self.text = text
        self.model = model
        self.isComplete = isComplete
    }
}

public enum SharedSpeechError: Error, Equatable, Sendable {
    /// No shared speech provider is running.
    case notRunning
    /// The provider speaks an API version this client doesn't know.
    case unsupportedVersion(String)
    /// The provider's discovery file isn't private to this user, so its
    /// contents can't be trusted.
    case untrustedDiscovery
    /// The provider refused the request, with its own error code.
    case refused(status: Int, code: String)
    /// The provider couldn't do it. The reason is written for the user.
    case failed(String)
    /// The provider's reply couldn't be understood.
    case invalidResponse
    /// The provider couldn't be reached, or didn't answer in time.
    case unreachable
}

/// Tries the shared model first and uses the app's own engine if that fails.
///
/// The app's engine is created only when it is first needed. Creating it early
/// would load a second model and lose the memory saving.
public actor FallbackTranscriber: SpeechTranscriber {
    private let primary: any SpeechTranscriber
    private let makeFallback: @Sendable () throws -> any SpeechTranscriber
    private var fallback: (any SpeechTranscriber)?

    /// Why the last call used the app's own engine; nil if it didn't.
    public private(set) var lastFallbackReason: (any Error)?

    public init(
        primary: any SpeechTranscriber,
        fallback: @escaping @Sendable () throws -> any SpeechTranscriber
    ) {
        self.primary = primary
        makeFallback = fallback
    }

    public func transcribe(_ samples: [Float], language: String?) async throws -> Transcript {
        do {
            let result = try await primary.transcribe(samples, language: language)
            lastFallbackReason = nil
            return result
        } catch {
            // A cancelled request must not start loading another model.
            if error is CancellationError { throw error }
            try Task.checkCancellation()
            lastFallbackReason = error
            let engine = try fallback ?? makeFallback()
            fallback = engine
            return try await engine.transcribe(samples, language: language)
        }
    }

    /// Frees the app's own engine, for example once the shared one is back.
    public func unloadFallback() { fallback = nil }
}
