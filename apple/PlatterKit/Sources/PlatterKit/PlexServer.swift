import Foundation

/// One Plex server, reached at the address the race picked.
public struct PlexServer: Sendable {
    public let base: URL
    public let name: String
    let token: String
    let identity: ClientIdentity
    let http: HTTPClient

    public init(base: URL, name: String, token: String, identity: ClientIdentity, http: HTTPClient) {
        self.base = base
        self.name = name
        self.token = token
        self.identity = identity
        self.http = http
    }

    // MARK: Requests

    func url(_ path: String, _ query: [(String, String)] = []) -> URL {
        var c = URLComponents(url: base, resolvingAgainstBaseURL: false)!
        let trimmed = c.path.hasSuffix("/") ? String(c.path.dropLast()) : c.path
        c.path = trimmed + path
        if !query.isEmpty { c.queryItems = query.map { URLQueryItem(name: $0.0, value: $0.1) } }
        return c.url!
    }

    func container(_ path: String, _ query: [(String, String)] = [], start: Int? = nil, size: Int? = nil) async throws -> Container {
        var q = query
        if let start, let size {
            q.append(("X-Plex-Container-Start", String(start)))
            q.append(("X-Plex-Container-Size", String(size)))
        }
        var req = URLRequest(url(path, q), identity: identity, token: token)
        if let start, let size {
            req.setValue(String(start), forHTTPHeaderField: "X-Plex-Container-Start")
            req.setValue(String(size), forHTTPHeaderField: "X-Plex-Container-Size")
        }
        return try await http.json(Envelope.self, req).MediaContainer
    }

    /// Every page of a list, 500 at a time.
    func all(_ path: String, _ query: [(String, String)]) async throws -> [RawItem] {
        var out: [RawItem] = []
        let page = 500
        var start = 0
        while true {
            let c = try await container(path, query, start: start, size: page)
            let items = c.items
            out += items
            start += items.count
            let total = c.totalSize ?? start
            if items.isEmpty || start >= total { break }
        }
        return out
    }

    // MARK: Library

    /// The music libraries on this server.
    public func musicSections() async throws -> [LibrarySection] {
        let c = try await container("/library/sections")
        return c.items.filter { $0.type == "artist" }.map { LibrarySection(id: $0.ratingKey, title: $0.title) }
    }

    /// How many songs a library holds (only the count is asked for).
    public func trackCount(_ section: LibrarySection) async throws -> Int {
        let c = try await container("/library/sections/\(section.id)/all", [("type", "10")], start: 0, size: 0)
        return c.totalSize ?? c.size ?? 0
    }

    /// Home's rows, in the server's order, under Platter's names.
    public func shelves(_ section: LibrarySection) async throws -> [Shelf] {
        let c = try await container("/hubs/sections/\(section.id)", [("count", "24")])
        return (c.Hub ?? []).compactMap { hub in
            let items = hub.items.compactMap(\.asItem)
            guard !items.isEmpty else { return nil }
            return Shelf(id: hub.hubIdentifier, title: Self.shelfTitle(hub), items: items)
        }
    }

    static func shelfTitle(_ hub: RawHub) -> String {
        let id = hub.hubIdentifier
        if id.contains("recent.played") || id.contains("recentlyplayed") { return "Recently played" }
        if id.contains("recent.added") || id.contains("recentlyadded") { return "Recently added" }
        if id.contains("recent.artist") { return "Artists you've played" }
        if id.contains("popular") { return "Most played" }
        if id.contains("vault") || id.contains("forgotten") { return "Not played in a while" }
        // Plex's own words otherwise, in sentence case.
        guard let first = hub.title.first else { return hub.title }
        return String(first) + hub.title.dropFirst().lowercased()
    }

    /// Every album, by artist and then year.
    public func albums(_ section: LibrarySection) async throws -> [Album] {
        let raw = try await all("/library/sections/\(section.id)/all", [("type", "9")])
        return Self.byArtistThenYear(raw.map(\.asAlbum))
    }

    static func sortKey(_ s: String) -> String {
        var t = s.lowercased().trimmingCharacters(in: .whitespaces)
        for article in ["the ", "a "] where t.hasPrefix(article) { t.removeFirst(article.count) }
        return t
    }

    static func byArtistThenYear(_ albums: [Album]) -> [Album] {
        albums.sorted { a, b in
            let x = sortKey(a.artist), y = sortKey(b.artist)
            if x != y { return x < y }
            if (a.year ?? 0) != (b.year ?? 0) { return (a.year ?? 0) < (b.year ?? 0) }
            return sortKey(a.title) < sortKey(b.title)
        }
    }

    public func artists(_ section: LibrarySection) async throws -> [Artist] {
        let raw = try await all("/library/sections/\(section.id)/all", [("type", "8")])
        return raw.map(\.asArtist).sorted { Self.sortKey($0.title) < Self.sortKey($1.title) }
    }

    public func playlists() async throws -> [Playlist] {
        let c = try await container("/playlists", [("playlistType", "audio")])
        return c.items.map(\.asPlaylist)
    }

    public func album(_ id: String) async throws -> AlbumDetail {
        async let head = container("/library/metadata/\(id)")
        async let kids = container("/library/metadata/\(id)/children")
        guard let album = try await head.items.first?.asAlbum else { throw PlatterError.notFound }
        let tracks = try await kids.items.map(\.asTrack).map { t in
            // Children leave out the album's cover; give it to each song.
            t.thumb == nil ? Track(id: t.id, title: t.title, artist: t.artist, albumArtist: t.albumArtist, album: t.album, albumID: t.albumID, thumb: album.thumb, number: t.number, disc: t.disc, durationMs: t.durationMs, partKey: t.partKey, container: t.container) : t
        }
        return AlbumDetail(album: album, tracks: tracks)
    }

    public func artist(_ id: String) async throws -> ArtistDetail {
        async let head = container("/library/metadata/\(id)")
        async let kids = container("/library/metadata/\(id)/children")
        async let top = container("/library/metadata/\(id)/allLeaves", [("sort", "ratingCount:desc")], start: 0, size: 10)
        guard let artist = try await head.items.first?.asArtist else { throw PlatterError.notFound }
        let albums = try await kids.items.filter { $0.type == "album" }.map(\.asAlbum)
            .sorted { ($0.year ?? 0) > ($1.year ?? 0) }
        let popular = ((try? await top)?.items ?? []).map(\.asTrack)
        return ArtistDetail(artist: artist, albums: albums, popular: popular)
    }

    /// Every song by an artist, for Shuffle.
    public func artistTracks(_ id: String) async throws -> [Track] {
        try await all("/library/metadata/\(id)/allLeaves", []).map(\.asTrack)
    }

    public func playlist(_ id: String) async throws -> [Track] {
        try await all("/playlists/\(id)/items", []).filter { $0.type == "track" }.map(\.asTrack)
    }

    /// Search across the music library. Plex's `sectionId` doesn't keep
    /// other libraries out, so results are filtered by type and section.
    public func search(_ query: String, in section: LibrarySection) async throws -> SearchResults {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return SearchResults() }
        let c = try await container("/hubs/search", [("query", q), ("sectionId", section.id), ("limit", "12")])
        return Self.results(c.Hub ?? [], section: section, query: q)
    }

    static func results(_ hubs: [RawHub], section: LibrarySection, query: String) -> SearchResults {
        var r = SearchResults()
        var firstOfEach: [Item] = []
        for hub in hubs {
            let items = hub.items.filter { $0.librarySectionID == nil || $0.librarySectionID == section.id }
            switch hub.type ?? hub.items.first?.type {
            case "artist": r.artists += items.filter { $0.type == "artist" }.map(\.asArtist)
            case "album": r.albums += items.filter { $0.type == "album" }.map(\.asAlbum)
            case "track": r.tracks += items.filter { $0.type == "track" }.map(\.asTrack)
            default: continue
            }
            if let first = items.first?.asItem { firstOfEach.append(first) }
        }
        // The top match: an exact name wins, then the first artist, album, song.
        let wanted = query.lowercased()
        r.top = firstOfEach.first { $0.title.lowercased() == wanted }
            ?? r.artists.first.map(Item.artist) ?? r.albums.first.map(Item.album) ?? r.tracks.first.map(Item.track)
        return r
    }

    // MARK: Playback

    /// The song's file, for the player. The token goes in the address
    /// because the player can't be given headers.
    public func streamURL(_ track: Track) -> URL? {
        guard let key = track.partKey else { return nil }
        var c = URLComponents(url: url(key), resolvingAgainstBaseURL: false)!
        c.queryItems = [URLQueryItem(name: "X-Plex-Token", value: token)] + identity.queryItems
        return c.url
    }

    /// The song converted to MP3 by the server, for files the Apple TV
    /// can't play itself (and the Smaller sound setting).
    public func convertedURL(_ track: Track, kbps: Int = 320, session: String = UUID().uuidString) -> URL {
        var q: [(String, String)] = [
            ("path", "/library/metadata/\(track.id)"),
            ("mediaIndex", "0"), ("partIndex", "0"), ("protocol", "http"),
            ("directPlay", "0"), ("directStream", "0"), ("hasMDE", "1"),
            ("musicBitrate", String(kbps)), ("maxAudioBitrate", String(kbps)),
            ("session", session),
            ("X-Plex-Session-Identifier", session),
            ("X-Plex-Client-Profile-Extra", "add-transcode-target(type=musicProfile&context=streaming&protocol=http&container=mp3&audioCodec=mp3)"),
            ("X-Plex-Token", token),
        ]
        q += identity.queryItems.map { ($0.name, $0.value ?? "") }
        return url("/music/:/transcode/universal/start.mp3", q)
    }

    /// A cover at the size it's drawn, from the server's photo transcoder.
    public func imageURL(_ thumb: String?, size: Int) -> URL? {
        guard let thumb, !thumb.isEmpty else { return nil }
        return url("/photo/:/transcode", [
            ("url", thumb), ("width", String(size)), ("height", String(size)),
            ("minSize", "1"), ("upscale", "1"), ("X-Plex-Token", token),
        ])
    }

    public enum PlayState: String, Sendable { case playing, paused, stopped }

    /// Tells Plex where playback is, so plays count and other apps see it.
    public func report(_ track: Track, state: PlayState, positionMs: Int) async {
        let u = url("/:/timeline", [
            ("ratingKey", track.id), ("key", "/library/metadata/\(track.id)"),
            ("identifier", "com.plexapp.plugins.library"), ("state", state.rawValue),
            ("time", String(max(0, positionMs))), ("duration", String(track.durationMs)),
        ])
        _ = try? await http.send(URLRequest(u, identity: identity, token: token))
    }

    /// The lyrics streams Plex lists for a song (from the song's detail).
    func lyricStreams(_ trackID: String) async throws -> [RawStream] {
        let c = try await container("/library/metadata/\(trackID)")
        return c.items.first?.lyricStreams ?? []
    }

    func lyrics(stream key: String) async throws -> [RawLyrics] {
        try await container(key).Lyrics ?? []
    }
}

/// How a song is fetched, in the order to try.
public enum Sound: String, Sendable, CaseIterable, Codable {
    /// The file as it is on the server.
    case original
    /// Converted by the server to 320 kbps MP3.
    case smaller
}

extension PlexServer {
    /// The addresses to try for a song: the file first (unless Smaller is
    /// set), then the converted copy for files the Apple TV can't play.
    public func attempts(_ track: Track, sound: Sound) -> [URL] {
        var out: [URL] = []
        if sound == .original, let file = streamURL(track) { out.append(file) }
        out.append(convertedURL(track))
        return out
    }
}
