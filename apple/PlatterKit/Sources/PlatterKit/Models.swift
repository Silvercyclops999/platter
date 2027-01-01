import Foundation

public struct LibrarySection: Sendable, Hashable, Codable {
    public let id: String
    public let title: String

    public init(id: String, title: String) {
        self.id = id
        self.title = title
    }
}

public struct Artist: Identifiable, Sendable, Hashable {
    public let id: String
    public let title: String
    public let thumb: String?

    public init(id: String, title: String, thumb: String? = nil) {
        self.id = id
        self.title = title
        self.thumb = thumb
    }
}

public struct Album: Identifiable, Sendable, Hashable {
    public let id: String
    public let title: String
    public let artist: String
    public let artistID: String?
    public let year: Int?
    public let thumb: String?
    public let trackCount: Int?

    public init(id: String, title: String, artist: String, artistID: String? = nil, year: Int? = nil, thumb: String? = nil, trackCount: Int? = nil) {
        self.id = id
        self.title = title
        self.artist = artist
        self.artistID = artistID
        self.year = year
        self.thumb = thumb
        self.trackCount = trackCount
    }
}

public struct Track: Identifiable, Sendable, Hashable {
    public let id: String
    public let title: String
    /// Who sings it (the album artist unless the song names others).
    public let artist: String
    public let albumArtist: String
    public let album: String
    public let albumID: String?
    public let thumb: String?
    public let number: Int?
    public let disc: Int?
    public let durationMs: Int
    /// The file on the server (`/library/parts/...`).
    public let partKey: String?
    public let container: String?

    public init(id: String, title: String, artist: String, albumArtist: String, album: String, albumID: String? = nil, thumb: String? = nil, number: Int? = nil, disc: Int? = nil, durationMs: Int, partKey: String? = nil, container: String? = nil) {
        self.id = id
        self.title = title
        self.artist = artist
        self.albumArtist = albumArtist
        self.album = album
        self.albumID = albumID
        self.thumb = thumb
        self.number = number
        self.disc = disc
        self.durationMs = durationMs
        self.partKey = partKey
        self.container = container
    }
}

public struct Playlist: Identifiable, Sendable, Hashable {
    public let id: String
    public let title: String
    public let thumb: String?
    public let count: Int?

    public init(id: String, title: String, thumb: String? = nil, count: Int? = nil) {
        self.id = id
        self.title = title
        self.thumb = thumb
        self.count = count
    }
}

public enum Item: Sendable, Hashable, Identifiable {
    case artist(Artist)
    case album(Album)
    case track(Track)
    case playlist(Playlist)

    public var id: String {
        switch self {
        case .artist(let a): return "artist:" + a.id
        case .album(let a): return "album:" + a.id
        case .track(let t): return "track:" + t.id
        case .playlist(let p): return "playlist:" + p.id
        }
    }

    public var title: String {
        switch self {
        case .artist(let a): return a.title
        case .album(let a): return a.title
        case .track(let t): return t.title
        case .playlist(let p): return p.title
        }
    }

    public var thumb: String? {
        switch self {
        case .artist(let a): return a.thumb
        case .album(let a): return a.thumb
        case .track(let t): return t.thumb
        case .playlist(let p): return p.thumb
        }
    }
}

/// A row of covers on Home.
public struct Shelf: Identifiable, Sendable, Hashable {
    public let id: String
    public let title: String
    public let items: [Item]

    public init(id: String, title: String, items: [Item]) {
        self.id = id
        self.title = title
        self.items = items
    }
}

public struct SearchResults: Sendable, Equatable {
    public var top: Item?
    public var artists: [Artist] = []
    public var albums: [Album] = []
    public var tracks: [Track] = []

    public init(top: Item? = nil, artists: [Artist] = [], albums: [Album] = [], tracks: [Track] = []) {
        self.top = top
        self.artists = artists
        self.albums = albums
        self.tracks = tracks
    }

    public var isEmpty: Bool { top == nil && artists.isEmpty && albums.isEmpty && tracks.isEmpty }
}

public struct AlbumDetail: Sendable, Equatable {
    public let album: Album
    public let tracks: [Track]

    public init(album: Album, tracks: [Track]) {
        self.album = album
        self.tracks = tracks
    }

    public var durationMs: Int { tracks.reduce(0) { $0 + $1.durationMs } }
}

public struct ArtistDetail: Sendable, Equatable {
    public let artist: Artist
    public let albums: [Album]
    public let popular: [Track]

    public init(artist: Artist, albums: [Album], popular: [Track]) {
        self.artist = artist
        self.albums = albums
        self.popular = popular
    }
}

// MARK: - What Plex sends

struct Envelope: Decodable {
    let MediaContainer: Container
}

struct Container: Decodable {
    var Metadata: [RawItem]?
    var Directory: [RawItem]?
    var Hub: [RawHub]?
    var Lyrics: [RawLyrics]?
    var totalSize: Int?
    var size: Int?

    enum CodingKeys: String, CodingKey { case Metadata, Directory, Hub, Lyrics, totalSize, size }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        Metadata = try? c.decode([RawItem].self, forKey: .Metadata)
        Directory = try? c.decode([RawItem].self, forKey: .Directory)
        Hub = try? c.decode([RawHub].self, forKey: .Hub)
        Lyrics = try? c.decode([RawLyrics].self, forKey: .Lyrics)
        totalSize = c.flexInt(.totalSize)
        size = c.flexInt(.size)
    }

    var items: [RawItem] { (Metadata ?? []) + (Directory ?? []) }
}

struct RawHub: Decodable {
    let hubIdentifier: String
    let title: String
    let type: String?
    let items: [RawItem]

    enum CodingKeys: String, CodingKey { case hubIdentifier, title, type, Metadata, Directory }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        hubIdentifier = (try? c.decode(String.self, forKey: .hubIdentifier)) ?? ""
        title = (try? c.decode(String.self, forKey: .title)) ?? ""
        type = try? c.decode(String.self, forKey: .type)
        let m = (try? c.decode([RawItem].self, forKey: .Metadata)) ?? []
        let d = (try? c.decode([RawItem].self, forKey: .Directory)) ?? []
        items = m + d
    }
}

struct RawStream: Decodable {
    let streamType: Int?
    let key: String?
    let format: String?
    let codec: String?
    let provider: String?
    let timed: Bool

    enum CodingKeys: String, CodingKey { case streamType, key, format, codec, provider, timed }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        streamType = c.flexInt(.streamType)
        key = try? c.decode(String.self, forKey: .key)
        format = try? c.decode(String.self, forKey: .format)
        codec = try? c.decode(String.self, forKey: .codec)
        provider = try? c.decode(String.self, forKey: .provider)
        timed = c.flexBool(.timed)
    }
}

struct RawPart: Decodable {
    let key: String?
    let container: String?
    let Stream: [RawStream]?
}

struct RawMedia: Decodable {
    let container: String?
    let Part: [RawPart]?
}

struct RawItem: Decodable {
    let ratingKey: String
    let type: String
    let title: String
    let parentTitle: String?
    let grandparentTitle: String?
    let originalTitle: String?
    let thumb: String?
    let parentThumb: String?
    let grandparentThumb: String?
    let composite: String?
    let year: Int?
    let index: Int?
    let parentIndex: Int?
    let duration: Int?
    let leafCount: Int?
    let parentRatingKey: String?
    let grandparentRatingKey: String?
    let librarySectionID: String?
    let Media: [RawMedia]?

    enum CodingKeys: String, CodingKey {
        case ratingKey, key, type, title, parentTitle, grandparentTitle, originalTitle, thumb, parentThumb,
             grandparentThumb, composite, year, index, parentIndex, duration, leafCount, parentRatingKey,
             grandparentRatingKey, librarySectionID, Media
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ratingKey = c.flexString(.ratingKey) ?? c.flexString(.key) ?? ""
        type = (try? c.decode(String.self, forKey: .type)) ?? ""
        title = (try? c.decode(String.self, forKey: .title)) ?? ""
        parentTitle = try? c.decode(String.self, forKey: .parentTitle)
        grandparentTitle = try? c.decode(String.self, forKey: .grandparentTitle)
        originalTitle = try? c.decode(String.self, forKey: .originalTitle)
        thumb = try? c.decode(String.self, forKey: .thumb)
        parentThumb = try? c.decode(String.self, forKey: .parentThumb)
        grandparentThumb = try? c.decode(String.self, forKey: .grandparentThumb)
        composite = try? c.decode(String.self, forKey: .composite)
        year = c.flexInt(.year)
        index = c.flexInt(.index)
        parentIndex = c.flexInt(.parentIndex)
        duration = c.flexInt(.duration)
        leafCount = c.flexInt(.leafCount)
        parentRatingKey = c.flexString(.parentRatingKey)
        grandparentRatingKey = c.flexString(.grandparentRatingKey)
        librarySectionID = c.flexString(.librarySectionID)
        Media = try? c.decode([RawMedia].self, forKey: .Media)
    }

    var asItem: Item? {
        switch type {
        case "artist": return .artist(asArtist)
        case "album": return .album(asAlbum)
        case "track": return .track(asTrack)
        case "playlist": return .playlist(asPlaylist)
        default: return nil
        }
    }

    var asArtist: Artist { Artist(id: ratingKey, title: title, thumb: thumb) }

    var asAlbum: Album {
        Album(id: ratingKey, title: title, artist: parentTitle ?? "", artistID: parentRatingKey, year: year, thumb: thumb, trackCount: leafCount)
    }

    var asTrack: Track {
        let albumArtist = grandparentTitle ?? ""
        let sung = (originalTitle?.isEmpty == false) ? originalTitle! : albumArtist
        let part = Media?.first?.Part?.first
        return Track(
            id: ratingKey, title: title, artist: sung, albumArtist: albumArtist, album: parentTitle ?? "",
            albumID: parentRatingKey, thumb: parentThumb ?? thumb ?? grandparentThumb, number: index,
            disc: parentIndex, durationMs: duration ?? 0, partKey: part?.key,
            container: part?.container ?? Media?.first?.container
        )
    }

    var asPlaylist: Playlist { Playlist(id: ratingKey, title: title, thumb: composite ?? thumb, count: leafCount) }

    var lyricStreams: [RawStream] {
        (Media ?? []).flatMap { ($0.Part ?? []).flatMap { $0.Stream ?? [] } }.filter { $0.streamType == 4 }
    }
}
