import Foundation

/// Where the running Hex app answers. Hex writes this file when it starts;
/// see `docs/streams.md` in https://github.com/anomalyco/hex.
struct HexDiscovery: Decodable, Equatable, Sendable {
    var port: UInt16
    var token: String
    var apiVersion: String
    var pid: Int32

    static let supportedVersion = "2"

    static var defaultFile: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/hex/local-api.json")
    }

    /// Reads the file through one descriptor, so what was checked is what is read.
    static func load(from file: URL) throws -> HexDiscovery {
        let descriptor = open(file.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard descriptor >= 0 else {
            throw errno == ENOENT ? SharedSpeechError.notRunning : SharedSpeechError.untrustedDiscovery
        }
        let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)

        var info = stat()
        guard fstat(descriptor, &info) == 0,
              info.st_mode & S_IFMT == S_IFREG,
              info.st_uid == getuid(),
              info.st_mode & 0o077 == 0
        else { throw SharedSpeechError.untrustedDiscovery }

        guard info.st_size <= 64 * 1024,
              let data = try handle.readToEnd(),
              let found = try? JSONDecoder().decode(HexDiscovery.self, from: data)
        else { throw SharedSpeechError.invalidResponse }

        guard found.apiVersion == supportedVersion else {
            throw SharedSpeechError.unsupportedVersion(found.apiVersion)
        }
        // A crashed Hex can leave its file behind.
        guard found.pid > 0, kill(found.pid, 0) == 0 else { throw SharedSpeechError.notRunning }
        return found
    }
}
