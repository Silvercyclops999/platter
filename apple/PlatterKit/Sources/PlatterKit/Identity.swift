import Foundation

/// Who this app is to Plex. The client id is made once per install and kept,
/// so Plex lists the Apple TV as one device however often it signs in.
public struct ClientIdentity: Sendable, Equatable {
    public var clientID: String
    public var product: String
    public var version: String
    public var platform: String
    public var deviceName: String

    public init(clientID: String, product: String = "Platter", version: String, platform: String, deviceName: String) {
        self.clientID = clientID
        self.product = product
        self.version = version
        self.platform = platform
        self.deviceName = deviceName
    }

    /// The kept client id, made on first use.
    public static func storedClientID(_ defaults: UserDefaults = .standard) -> String {
        let key = "platter.clientID"
        if let id = defaults.string(forKey: key), !id.isEmpty { return id }
        let id = UUID().uuidString.lowercased()
        defaults.set(id, forKey: key)
        return id
    }

    public var headers: [String: String] {
        [
            "X-Plex-Client-Identifier": clientID,
            "X-Plex-Product": product,
            "X-Plex-Version": version,
            "X-Plex-Platform": platform,
            "X-Plex-Device-Name": deviceName,
            "X-Plex-Device": platform,
            "Accept": "application/json",
        ]
    }

    /// The same, as query items, for addresses handed to the player (it
    /// can't be given headers).
    var queryItems: [URLQueryItem] {
        [
            URLQueryItem(name: "X-Plex-Client-Identifier", value: clientID),
            URLQueryItem(name: "X-Plex-Product", value: product),
            URLQueryItem(name: "X-Plex-Version", value: version),
            URLQueryItem(name: "X-Plex-Platform", value: platform),
            URLQueryItem(name: "X-Plex-Device-Name", value: deviceName),
        ]
    }
}

extension URLRequest {
    init(_ url: URL, method: String = "GET", identity: ClientIdentity, token: String? = nil) {
        self.init(url: url)
        httpMethod = method
        for (k, v) in identity.headers { setValue(v, forHTTPHeaderField: k) }
        if let token { setValue(token, forHTTPHeaderField: "X-Plex-Token") }
    }
}
