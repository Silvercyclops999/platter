import Foundation

/// One address to try for a server, and how good it is: local first, then
/// the plain local address (for networks whose DNS drops plex.direct
/// names), then Plex remote access, then the relay.
public struct Candidate: Sendable, Equatable {
    public let url: URL
    public let rank: Int

    public static func list(for server: ServerResource) -> [Candidate] {
        var out: [Candidate] = []
        for c in server.connections {
            guard let url = URL(string: c.uri.hasSuffix("/") ? String(c.uri.dropLast()) : c.uri) else { continue }
            if c.relay {
                out.append(Candidate(url: url, rank: 3))
            } else if c.local {
                out.append(Candidate(url: url, rank: 0))
                // A plex.direct name spells the address; the player can't be
                // handed a DNS answer, so the plain address goes in the race.
                if url.host?.hasSuffix(".plex.direct") == true, let ip = c.address, c.IPv6 != true,
                   ip.split(separator: ".").count == 4, let port = c.port,
                   let plain = URL(string: "http://\(ip):\(port)") {
                    out.append(Candidate(url: plain, rank: 1))
                }
            } else {
                out.append(Candidate(url: url, rank: 2))
            }
        }
        var seen = Set<URL>()
        return out.filter { seen.insert($0.url).inserted }
    }
}

/// Races a server's addresses at `/identity` and keeps the best one that
/// answers. Remote can answer before local, so after the first answer it
/// waits a moment for a better kind.
public struct ConnectionRace: Sendable {
    let http: HTTPClient
    let identity: ClientIdentity
    let grace: Duration
    let timeout: TimeInterval

    public init(http: HTTPClient, identity: ClientIdentity, grace: Duration = .milliseconds(300), timeout: TimeInterval = 6) {
        self.http = http
        self.identity = identity
        self.grace = grace
        self.timeout = timeout
    }

    private enum Event: Sendable { case answered(Candidate), failed, graceOver }

    public func best(_ candidates: [Candidate]) async -> Candidate? {
        guard !candidates.isEmpty else { return nil }
        let http = self.http, identity = self.identity, timeout = self.timeout, grace = self.grace
        return await withTaskGroup(of: Event.self) { group in
            for c in candidates {
                group.addTask {
                    var req = URLRequest(c.url.appendingPathComponent("identity"), identity: identity)
                    req.timeoutInterval = timeout
                    guard let (_, resp) = try? await http.send(req), (200..<300).contains(resp.statusCode) else { return .failed }
                    return .answered(c)
                }
            }
            var best: Candidate?
            var waiting = candidates.count
            var graceStarted = false
            for await event in group {
                switch event {
                case .answered(let c):
                    waiting -= 1
                    if best == nil || c.rank < best!.rank { best = c }
                    if best!.rank == 0 { group.cancelAll(); return best }
                    if !graceStarted {
                        graceStarted = true
                        group.addTask { try? await Task.sleep(for: grace); return .graceOver }
                    }
                case .failed:
                    waiting -= 1
                case .graceOver:
                    group.cancelAll()
                    return best
                }
                if waiting == 0 { group.cancelAll(); return best }
            }
            return best
        }
    }
}

/// The server and library the TV plays from.
public struct Connected: Sendable {
    public let server: PlexServer
    public let resource: ServerResource
    public let section: LibrarySection
}

/// What the user picked in Settings (kept on this device).
public struct LibraryChoice: Sendable, Codable, Equatable {
    public var serverID: String
    public var sectionID: String?

    public init(serverID: String, sectionID: String? = nil) {
        self.serverID = serverID
        self.sectionID = sectionID
    }
}

public enum ConnectProblem: Error, Equatable, Sendable {
    /// Signed in, but no server on the account has music.
    case noMusic
    /// The server (named) didn't answer on any address.
    case unreachable(String)
}

/// Finds the server and the music library: the one picked in Settings, or
/// owned servers first and then the library with the most songs.
public struct Connector: Sendable {
    let plexTV: PlexTV
    let race: ConnectionRace
    let http: HTTPClient
    let identity: ClientIdentity

    public init(http: HTTPClient, identity: ClientIdentity, plexTVBase: URL = PlexTV.base, grace: Duration = .milliseconds(300)) {
        self.http = http
        self.identity = identity
        plexTV = PlexTV(http: http, identity: identity, base: plexTVBase)
        race = ConnectionRace(http: http, identity: identity, grace: grace)
    }

    public func servers(token: String) async throws -> [ServerResource] {
        try await plexTV.servers(token: token)
    }

    public func connect(token: String, choice: LibraryChoice?) async throws -> Connected {
        let all = try await plexTV.servers(token: token)
        let ordered = Self.order(all, choice: choice)
        var unreachable: String?
        for resource in ordered {
            guard let best = await race.best(Candidate.list(for: resource)) else {
                if resource.clientIdentifier == choice?.serverID { throw ConnectProblem.unreachable(resource.name) }
                unreachable = unreachable ?? resource.name
                continue
            }
            let server = PlexServer(base: best.url, name: resource.name, token: resource.accessToken ?? token, identity: identity, http: http)
            let sections = try await server.musicSections()
            guard !sections.isEmpty else { continue }
            let section = try await pick(sections, on: server, choice: resource.clientIdentifier == choice?.serverID ? choice : nil)
            return Connected(server: server, resource: resource, section: section)
        }
        if let unreachable { throw ConnectProblem.unreachable(unreachable) }
        throw ConnectProblem.noMusic
    }

    static func order(_ servers: [ServerResource], choice: LibraryChoice?) -> [ServerResource] {
        let picked = servers.filter { $0.clientIdentifier == choice?.serverID }
        let rest = servers.filter { $0.clientIdentifier != choice?.serverID }
        return picked + rest.filter(\.owned) + rest.filter { !$0.owned }
    }

    func pick(_ sections: [LibrarySection], on server: PlexServer, choice: LibraryChoice?) async throws -> LibrarySection {
        if let id = choice?.sectionID, let s = sections.first(where: { $0.id == id }) { return s }
        if sections.count == 1 { return sections[0] }
        var best = sections[0]
        var most = -1
        for s in sections {
            let n = (try? await server.trackCount(s)) ?? 0
            if n > most { most = n; best = s }
        }
        return best
    }
}
