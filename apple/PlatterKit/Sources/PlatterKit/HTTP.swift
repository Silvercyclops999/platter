import Foundation

/// One request and its answer. Tests use a fake; the apps use URLSession.
public protocol HTTPClient: Sendable {
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse)
}

public struct URLSessionClient: HTTPClient {
    let session: URLSession

    public init(timeout: TimeInterval = 15) {
        let config = URLSessionConfiguration.default
        config.timeoutIntervalForRequest = timeout
        config.waitsForConnectivity = false
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        session = URLSession(configuration: config)
    }

    public func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        do {
            let (data, response) = try await session.data(for: request)
            guard let http = response as? HTTPURLResponse else { throw PlatterError.offline }
            return (data, http)
        } catch let error as PlatterError {
            throw error
        } catch is CancellationError {
            throw CancellationError()
        } catch let error as URLError where error.code == .cancelled {
            throw CancellationError()
        } catch {
            throw PlatterError.offline
        }
    }
}

/// What went wrong, in words a listener can read.
public enum PlatterError: Error, Equatable, Sendable {
    /// Nothing answered (no network, the server is off, a timeout).
    case offline
    /// The token was refused.
    case signedOut
    /// The sign-in code ran out.
    case codeExpired
    /// Not there (a deleted album, no lyrics stream).
    case notFound
    /// The server answered with something else.
    case server(Int)
    /// The answer couldn't be read.
    case unreadable

    public var message: String {
        switch self {
        case .offline: return "Can't reach it right now."
        case .signedOut: return "Plex signed this Apple TV out. Sign in again."
        case .codeExpired: return "The code ran out. Here's a new one."
        case .notFound: return "That isn't on the server any more."
        case .server(let code): return "The server had a problem (\(code)). Try again in a moment."
        case .unreadable: return "The server's answer didn't make sense. Try again."
        }
    }
}

extension HTTPClient {
    /// Sends and checks the status: 401 and 403 are "signed out", 404 is
    /// "not found", anything else outside 2xx is a server problem.
    func checked(_ request: URLRequest) async throws -> Data {
        let (data, response) = try await send(request)
        switch response.statusCode {
        case 200..<300: return data
        case 401, 403: throw PlatterError.signedOut
        case 404: throw PlatterError.notFound
        default: throw PlatterError.server(response.statusCode)
        }
    }

    func json<T: Decodable>(_ type: T.Type, _ request: URLRequest) async throws -> T {
        let data = try await checked(request)
        do {
            return try JSONDecoder().decode(T.self, from: data)
        } catch {
            throw PlatterError.unreadable
        }
    }
}
