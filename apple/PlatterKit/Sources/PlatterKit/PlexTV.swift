import Foundation

/// A sign-in code for plex.tv/link.
public struct LinkCode: Sendable, Equatable {
    public let id: Int
    public let code: String
    public let expiresAt: Date

    public init(id: Int, code: String, expiresAt: Date) {
        self.id = id
        self.code = code
        self.expiresAt = expiresAt
    }

    /// The page a phone opens from the QR code, with this code filled in.
    public func approveURL(clientID: String, product: String = "Platter") -> URL {
        let query = [
            ("clientID", clientID),
            ("code", code),
            ("context[device][product]", product),
        ].map { "\(formEncode($0.0))=\(formEncode($0.1))" }.joined(separator: "&")
        return URL(string: "https://app.plex.tv/auth#?" + query)!
    }
}

/// Percent-encodes everything but letters, digits and `-._~`.
func formEncode(_ s: String) -> String {
    var allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789")
    allowed.insert(charactersIn: "-._~")
    return s.addingPercentEncoding(withAllowedCharacters: allowed) ?? s
}

/// A server on the account, as plex.tv lists it.
public struct ServerResource: Sendable, Equatable, Decodable {
    public let name: String
    public let clientIdentifier: String
    public let owned: Bool
    public let accessToken: String?
    public let provides: String
    public let connections: [Connection]

    public struct Connection: Sendable, Equatable, Decodable {
        public let `protocol`: String?
        public let address: String?
        public let port: Int?
        public let uri: String
        public let local: Bool
        public let relay: Bool
        public let IPv6: Bool?

        public init(protocol p: String? = "https", address: String?, port: Int?, uri: String, local: Bool, relay: Bool, IPv6: Bool? = false) {
            self.protocol = p
            self.address = address
            self.port = port
            self.uri = uri
            self.local = local
            self.relay = relay
            self.IPv6 = IPv6
        }

        enum CodingKeys: String, CodingKey { case `protocol`, address, port, uri, local, relay, IPv6 }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            self.protocol = try? c.decode(String.self, forKey: .protocol)
            address = try? c.decode(String.self, forKey: .address)
            port = c.flexInt(.port)
            uri = try c.decode(String.self, forKey: .uri)
            local = c.flexBool(.local)
            relay = c.flexBool(.relay)
            IPv6 = c.flexBool(.IPv6)
        }
    }

    public init(name: String, clientIdentifier: String, owned: Bool, accessToken: String?, provides: String = "server", connections: [Connection]) {
        self.name = name
        self.clientIdentifier = clientIdentifier
        self.owned = owned
        self.accessToken = accessToken
        self.provides = provides
        self.connections = connections
    }

    enum CodingKeys: String, CodingKey { case name, clientIdentifier, owned, accessToken, provides, connections }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = (try? c.decode(String.self, forKey: .name)) ?? "Plex"
        clientIdentifier = (try? c.decode(String.self, forKey: .clientIdentifier)) ?? ""
        owned = c.flexBool(.owned)
        accessToken = try? c.decode(String.self, forKey: .accessToken)
        provides = (try? c.decode(String.self, forKey: .provides)) ?? ""
        connections = (try? c.decode([Connection].self, forKey: .connections)) ?? []
    }

    public var isServer: Bool { provides.split(separator: ",").contains("server") }
}

/// The account's name and picture.
public struct PlexAccount: Sendable, Equatable, Decodable {
    public let title: String
    public let username: String?
    public let thumb: String?

    enum CodingKeys: String, CodingKey { case title, username, thumb, friendlyName }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let friendly = try? c.decode(String.self, forKey: .friendlyName)
        username = try? c.decode(String.self, forKey: .username)
        title = friendly ?? (try? c.decode(String.self, forKey: .title)) ?? username ?? "Plex"
        thumb = try? c.decode(String.self, forKey: .thumb)
    }
}

/// plex.tv: the sign-in code, the account and its servers.
public struct PlexTV: Sendable {
    public static let base = URL(string: "https://plex.tv")!

    let http: HTTPClient
    let identity: ClientIdentity
    let base: URL

    public init(http: HTTPClient, identity: ClientIdentity, base: URL = PlexTV.base) {
        self.http = http
        self.identity = identity
        self.base = base
    }

    struct RawPin: Decodable {
        let id: Int
        let code: String
        let expiresAt: String?
        let expiresIn: Int?
        let authToken: String?
    }

    /// `POST /api/v2/pins`: the short code plex.tv/link takes.
    public func newLinkCode(now: Date = Date()) async throws -> LinkCode {
        let url = base.appendingPathComponent("api/v2/pins")
        let raw = try await http.json(RawPin.self, URLRequest(url, method: "POST", identity: identity))
        return LinkCode(id: raw.id, code: raw.code, expiresAt: Self.expiry(raw, now: now))
    }

    /// `GET /api/v2/pins/{id}` once: the token once the code is approved,
    /// nil while it isn't yet. A 404 means the code ran out.
    public func token(for code: LinkCode) async throws -> String? {
        let url = base.appendingPathComponent("api/v2/pins/\(code.id)")
        do {
            let raw = try await http.json(RawPin.self, URLRequest(url, identity: identity))
            guard let t = raw.authToken, !t.isEmpty else { return nil }
            return t
        } catch PlatterError.notFound {
            throw PlatterError.codeExpired
        }
    }

    /// `GET /api/v2/resources`: every server the account can use.
    public func servers(token: String) async throws -> [ServerResource] {
        var c = URLComponents(url: base.appendingPathComponent("api/v2/resources"), resolvingAgainstBaseURL: false)!
        c.queryItems = [URLQueryItem(name: "includeHttps", value: "1"), URLQueryItem(name: "includeRelay", value: "1")]
        let all = try await http.json([ServerResource].self, URLRequest(c.url!, identity: identity, token: token))
        return all.filter(\.isServer)
    }

    /// `GET /api/v2/user`: also how a kept token is checked at launch.
    public func account(token: String) async throws -> PlexAccount {
        let url = base.appendingPathComponent("api/v2/user")
        return try await http.json(PlexAccount.self, URLRequest(url, identity: identity, token: token))
    }

    static func expiry(_ raw: RawPin, now: Date) -> Date {
        if let s = raw.expiresAt {
            let f = ISO8601DateFormatter()
            f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
            if let d = f.date(from: s) { return d }
            f.formatOptions = [.withInternetDateTime]
            if let d = f.date(from: s) { return d }
        }
        return now.addingTimeInterval(TimeInterval(raw.expiresIn ?? 900))
    }
}
