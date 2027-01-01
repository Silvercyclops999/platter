import Foundation
#if canImport(Security)
import Security
#endif

/// Where the Plex token is kept.
public protocol TokenStore: Sendable {
    func load() -> String?
    func save(_ token: String)
    func delete()
}

/// The keychain, this device only, readable after the first unlock so
/// playback can start while the screen is off.
public struct KeychainTokenStore: TokenStore {
    let service = "com.silvercyclops999.platter"
    let account = "plex-token"

    public init() {}

    var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account]
    }

    public func load() -> String? {
        var q = query
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: AnyObject?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    public func save(_ token: String) {
        SecItemDelete(query as CFDictionary)
        var q = query
        q[kSecValueData as String] = Data(token.utf8)
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemAdd(q as CFDictionary, nil)
    }

    public func delete() {
        SecItemDelete(query as CFDictionary)
    }
}

/// Signing in with a plex.tv/link code: shows a code, checks every couple
/// of seconds, and makes a new code by itself when one runs out.
public struct LinkSignIn: Sendable {
    let plexTV: PlexTV
    let every: Duration
    let now: @Sendable () -> Date

    public init(plexTV: PlexTV, every: Duration = .seconds(2), now: @escaping @Sendable () -> Date = { Date() }) {
        self.plexTV = plexTV
        self.every = every
        self.now = now
    }

    /// Runs until approved (the token) or cancelled. `show` gets each code.
    public func run(show: @escaping @Sendable (LinkCode) async -> Void) async throws -> String {
        while true {
            let code: LinkCode
            do {
                code = try await plexTV.newLinkCode(now: now())
            } catch PlatterError.offline {
                try await Task.sleep(for: every)
                continue
            }
            await show(code)
            waiting: while true {
                try await Task.sleep(for: every)
                if now() >= code.expiresAt { break waiting }
                do {
                    if let token = try await plexTV.token(for: code) { return token }
                } catch PlatterError.codeExpired {
                    break waiting
                } catch PlatterError.offline {
                    continue
                } catch PlatterError.server {
                    continue
                }
            }
        }
    }
}

/// What the app does at launch with the token it kept.
public enum Launch: Sendable {
    case signIn
    case ready(Connected)
    case problem(ConnectProblem)
    case offline

    /// Connects with the kept token. A refused token is removed, so the
    /// next screen is sign-in.
    public static func start(store: TokenStore, connector: Connector, choice: LibraryChoice?) async -> Launch {
        guard let token = store.load() else { return .signIn }
        do {
            return .ready(try await connector.connect(token: token, choice: choice))
        } catch PlatterError.signedOut {
            store.delete()
            return .signIn
        } catch let p as ConnectProblem {
            return .problem(p)
        } catch {
            return .offline
        }
    }
}
