import SwiftUI
import UIKit
import PlatterKit

/// This Apple TV's settings (none of them sync).
final class TVSettings: ObservableObject {
    /// The demo (screenshots) keeps its own settings out of the real ones.
    private let d = UserDefaults.standard.bool(forKey: "PlatterDemo") ? UserDefaults(suiteName: "platter.demo")! : UserDefaults.standard

    @Published var lyricsOn: Bool { didSet { d.set(lyricsOn, forKey: "lyricsOn") } }
    @Published var lyricsOnline: Bool { didSet { d.set(lyricsOnline, forKey: "lyricsOnline") } }
    @Published var sound: Sound { didSet { d.set(sound.rawValue, forKey: "sound") } }
    @Published var choice: LibraryChoice? {
        didSet { d.set(choice.flatMap { try? JSONEncoder().encode($0) }, forKey: "libraryChoice") }
    }

    init() {
        if UserDefaults.standard.bool(forKey: "PlatterDemo") { d.removePersistentDomain(forName: "platter.demo") }
        lyricsOn = d.object(forKey: "lyricsOn") as? Bool ?? true
        lyricsOnline = d.object(forKey: "lyricsOnline") as? Bool ?? true
        sound = Sound(rawValue: d.string(forKey: "sound") ?? "") ?? .original
        choice = d.data(forKey: "libraryChoice").flatMap { try? JSONDecoder().decode(LibraryChoice.self, from: $0) }
    }
}

enum AppTab: Hashable { case home, library, search, settings }

enum Route: Hashable {
    case album(String)
    case artist(String)
    case playlist(Playlist)
}

@MainActor
final class AppModel: ObservableObject {
    enum Phase: Equatable {
        case starting
        case signIn(LinkCode?)
        case problem(Problem)
        case ready
    }

    enum Problem: Equatable {
        case noMusic
        case unreachable(String)
        case offline

        var title: String {
            switch self {
            case .noMusic: return "No music library found"
            case .unreachable(let name): return "Can't reach \(name)"
            case .offline: return "Can't reach Plex"
            }
        }

        var detail: String {
            switch self {
            case .noMusic: return "This Plex account has no server with a music library. Sign in with the account that has your music."
            case .unreachable: return "The server didn't answer at home or through Plex. Check that it's on. Platter tries again every 30 seconds."
            case .offline: return "This Apple TV doesn't seem to be online. Platter tries again every 30 seconds."
            }
        }
    }

    @Published var phase: Phase = .starting
    @Published var tab: AppTab = .home
    @Published var homePath: [Route] = []
    @Published var libraryPath: [Route] = []
    @Published var searchPath: [Route] = []
    @Published var searchText = ""
    @Published var showNowPlaying = false
    @Published private(set) var source: MusicSource?

    let settings = TVSettings()
    let player = Player()
    let demo: Bool
    /// The screen to open on, for screenshots (`-PlatterScreen album`).
    let screen: String?

    private let http: HTTPClient = URLSessionClient()
    private let tokens: TokenStore = KeychainTokenStore()
    private let identity: ClientIdentity
    private var work: Task<Void, Never>?

    init() {
        let args = UserDefaults.standard
        demo = args.bool(forKey: "PlatterDemo")
        screen = args.string(forKey: "PlatterScreen")
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
        identity = ClientIdentity(clientID: ClientIdentity.storedClientID(), version: version, platform: "tvOS", deviceName: UIDevice.current.name)
        player.settings = settings
    }

    var connector: Connector { Connector(http: http, identity: identity) }

    func start() {
        work?.cancel()
        work = Task { await run() }
    }

    private func run() async {
        if demo {
            if screen == "signIn" {
                phase = .signIn(LinkCode(id: 0, code: "K7QM", expiresAt: .distantFuture))
                return
            }
            use(DemoSource())
            return
        }
        phase = .starting
        while !Task.isCancelled {
            switch await Launch.start(store: tokens, connector: connector, choice: settings.choice) {
            case .ready(let c):
                use(PlexSource(c, http: http))
                return
            case .signIn:
                await signIn()
                if Task.isCancelled { return }
                continue
            case .problem(.noMusic):
                phase = .problem(.noMusic)
                return
            case .problem(.unreachable(let name)):
                phase = .problem(.unreachable(name))
            case .offline:
                phase = .problem(.offline)
            }
            try? await Task.sleep(for: .seconds(30))
        }
    }

    private func signIn() async {
        phase = .signIn(nil)
        let flow = LinkSignIn(plexTV: PlexTV(http: http, identity: identity))
        do {
            let token = try await flow.run { code in
                await MainActor.run { self.phase = .signIn(code) }
            }
            tokens.save(token)
            phase = .starting
        } catch {
            // Cancelled: a new start replaces this one.
        }
    }

    private func use(_ s: MusicSource) {
        source = s
        player.source = s
        phase = .ready
    }

    var clientID: String { identity.clientID }

    func retry() { start() }

    func signOut() {
        player.stop()
        tokens.delete()
        settings.choice = nil
        source = nil
        homePath = []; libraryPath = []; searchPath = []
        tab = .home
        start()
    }

    /// Switches to another server or library picked in Settings.
    func choose(_ choice: LibraryChoice) {
        settings.choice = choice
        player.stop()
        source = nil
        homePath = []; libraryPath = []; searchPath = []
        start()
    }

    func play(_ tracks: [Track], from index: Int = 0, shuffled: Bool = false) {
        guard !tracks.isEmpty else { return }
        player.play(tracks, from: index, shuffled: shuffled)
        showNowPlaying = true
    }

    /// Opens the screen a screenshot asks for, with the demo music.
    func openRequestedScreen() async {
        guard demo, let screen, let source else { return }
        switch screen {
        case "library": tab = .library
        case "search": tab = .search; searchText = "low"
        case "album": homePath = [.album("d-al-0")]
        case "artist": homePath = [.artist("d-ar-0")]
        case "settings": tab = .settings
        case "nowPlaying", "noLyrics":
            if let d = try? await source.album("d-al-0") {
                player.play(d.tracks, from: 2)
                player.demoSeek(to: 66_500)
                if screen == "noLyrics" { settings.lyricsOn = false }
                showNowPlaying = true
            }
        default: break
        }
    }
}
