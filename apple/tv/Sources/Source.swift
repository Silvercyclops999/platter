import Foundation
import PlatterKit

/// A cover to draw: from the server, or made up for the demo music.
enum Art: Hashable {
    case none(String)
    case url(URL)
    case demo(String)
}

/// Where the screens get their music. Screens never reach the network
/// themselves; they ask this.
protocol MusicSource: AnyObject {
    var serverName: String { get }
    var libraryName: String { get }
    func shelves() async throws -> [Shelf]
    func albums() async throws -> [Album]
    func artists() async throws -> [Artist]
    func playlists() async throws -> [Playlist]
    func album(_ id: String) async throws -> AlbumDetail
    func artist(_ id: String) async throws -> ArtistDetail
    func artistTracks(_ id: String) async throws -> [Track]
    func playlist(_ id: String) async throws -> [Track]
    func search(_ query: String) async throws -> SearchResults
    func lyrics(_ track: Track, online: Bool) async -> LyricsAnswer
    func art(_ thumb: String?, size: Int) -> Art
    func attempts(_ track: Track, sound: Sound) -> [URL]
    func report(_ track: Track, state: PlexServer.PlayState, positionMs: Int) async
}

/// The real thing: one Plex server and its music library.
final class PlexSource: MusicSource {
    let connected: Connected
    let cache = LyricsCache()
    private let http: HTTPClient

    init(_ connected: Connected, http: HTTPClient) {
        self.connected = connected
        self.http = http
    }

    var server: PlexServer { connected.server }
    var section: LibrarySection { connected.section }
    var serverName: String { connected.resource.name }
    var libraryName: String { section.title }

    func shelves() async throws -> [Shelf] { try await server.shelves(section) }
    func albums() async throws -> [Album] { try await server.albums(section) }
    func artists() async throws -> [Artist] { try await server.artists(section) }
    func playlists() async throws -> [Playlist] { try await server.playlists() }
    func album(_ id: String) async throws -> AlbumDetail { try await server.album(id) }
    func artist(_ id: String) async throws -> ArtistDetail { try await server.artist(id) }
    func artistTracks(_ id: String) async throws -> [Track] { try await server.artistTracks(id) }
    func playlist(_ id: String) async throws -> [Track] { try await server.playlist(id) }
    func search(_ query: String) async throws -> SearchResults { try await server.search(query, in: section) }

    func lyrics(_ track: Track, online: Bool) async -> LyricsAnswer {
        if let kept = cache.answer(track.id) { return kept }
        let finder = LyricsFinder(server: server, lrclib: online ? LRCLIB(http: http) : nil)
        let answer = await finder.find(track)
        cache.keep(track.id, answer)
        return answer
    }

    func art(_ thumb: String?, size: Int) -> Art {
        server.imageURL(thumb, size: size).map(Art.url) ?? .none(thumb ?? "")
    }

    func attempts(_ track: Track, sound: Sound) -> [URL] { server.attempts(track, sound: sound) }

    func report(_ track: Track, state: PlexServer.PlayState, positionMs: Int) async {
        await server.report(track, state: state, positionMs: positionMs)
    }
}
