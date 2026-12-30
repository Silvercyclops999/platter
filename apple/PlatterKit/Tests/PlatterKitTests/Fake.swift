import Foundation
@testable import PlatterKit

/// Answers requests from a list of routes, in order for each path, and
/// keeps every request it saw.
final class FakeHTTP: HTTPClient, @unchecked Sendable {
    struct Answer {
        var status: Int
        var body: String
        var delay: Duration = .zero
        var offline = false
    }

    private let lock = NSLock()
    private var routes: [String: [Answer]] = [:]
    private(set) var seen: [URLRequest] = []

    /// `match` is "host/path" or just "/path" (any host).
    func on(_ match: String, _ answers: Answer...) {
        lock.lock(); defer { lock.unlock() }
        routes[match, default: []] += answers
    }

    func on(_ match: String, status: Int = 200, json: String) {
        on(match, Answer(status: status, body: json))
    }

    var paths: [String] {
        lock.lock(); defer { lock.unlock() }
        return seen.map { $0.url!.path }
    }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let url = request.url!
        let answer: Answer? = {
            lock.lock(); defer { lock.unlock() }
            seen.append(request)
            for key in [(url.host ?? "") + url.path, url.path] {
                if var list = routes[key], !list.isEmpty {
                    let a = list.count > 1 ? list.removeFirst() : list[0]
                    routes[key] = list
                    return a
                }
            }
            return nil
        }()
        guard let answer else { throw PlatterError.offline }
        if answer.delay > .zero { try await Task.sleep(for: answer.delay) }
        if answer.offline { throw PlatterError.offline }
        let resp = HTTPURLResponse(url: url, statusCode: answer.status, httpVersion: nil, headerFields: nil)!
        return (Data(answer.body.utf8), resp)
    }
}

final class MemoryTokens: TokenStore, @unchecked Sendable {
    private let lock = NSLock()
    private var token: String?
    init(_ token: String? = nil) { self.token = token }
    func load() -> String? { lock.lock(); defer { lock.unlock() }; return token }
    func save(_ t: String) { lock.lock(); token = t; lock.unlock() }
    func delete() { lock.lock(); token = nil; lock.unlock() }
}

let testIdentity = ClientIdentity(clientID: "test-client", version: "1.0", platform: "tvOS", deviceName: "Living room")

func resources(_ servers: String...) -> String { "[" + servers.joined(separator: ",") + "]" }

func server(_ name: String, id: String, owned: Bool = true, local: String? = "https://10-0-0-5.abc.plex.direct:32400", remote: String? = nil, relay: String? = nil) -> String {
    var conns: [String] = []
    if let local { conns.append(#"{"protocol":"https","address":"10.0.0.5","port":32400,"uri":"\#(local)","local":true,"relay":false,"IPv6":false}"#) }
    if let remote { conns.append(#"{"protocol":"https","address":"203.0.113.9","port":32400,"uri":"\#(remote)","local":false,"relay":false,"IPv6":false}"#) }
    if let relay { conns.append(#"{"protocol":"https","address":"198.51.100.2","port":8443,"uri":"\#(relay)","local":false,"relay":true,"IPv6":false}"#) }
    return #"{"name":"\#(name)","clientIdentifier":"\#(id)","owned":\#(owned),"accessToken":"srv-\#(id)","provides":"server","connections":[\#(conns.joined(separator: ","))]}"#
}

let musicSections = #"{"MediaContainer":{"Directory":[{"key":"3","type":"artist","title":"Music"},{"key":"1","type":"movie","title":"Films"}]}}"#
