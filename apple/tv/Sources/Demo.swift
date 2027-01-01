import Foundation
import PlatterKit

/// Made-up music for the screenshots and for trying the app without a
/// server. Nothing here is a real artist or a real library.
final class DemoSource: MusicSource {
    struct Disc {
        let album: Album
        let songs: [(String, Int)]
    }

    let artistsList: [Artist]
    let discs: [Disc]

    init() {
        let names = ["Low Tide", "Marigold Static", "Ada Moreau", "North Window", "Paper Lanterns", "Halden & Rye", "The Quiet Fleet", "Juno Park"]
        artistsList = names.enumerated().map { Artist(id: "d-ar-\($0.offset)", title: $0.element, thumb: "artist:\($0.element)") }
        let plan: [(Int, String, Int, [(String, Int)])] = [
            (0, "Quiet Hours", 2019, [("First Light", 201), ("Harbour", 188), ("Salt on the Window", 246), ("Undertow", 222), ("Small Boats", 174), ("Lantern Season", 263), ("Ebb", 141), ("Coming In", 298)]),
            (0, "Shoreline Radio", 2022, [("Static Bloom", 212), ("Long Wave", 233), ("Signal Fire", 198), ("Off Air", 251)]),
            (1, "Copper Leaves", 2017, [("October Tram", 207), ("Rust", 189), ("Window Seat", 240), ("Glasshouse", 218)]),
            (2, "Rooms I Rented", 2021, [("Third Floor", 195), ("Landlady", 221), ("Paper Walls", 236), ("Keys", 183)]),
            (3, "Weather Report", 2016, [("Front", 230), ("Pressure", 214), ("Clearing", 262)]),
            (4, "Festival of Small Fires", 2023, [("Wick", 176), ("Kindling", 203), ("Ash and Honey", 248)]),
            (5, "Orchard Tapes", 2014, [("Cider Press", 199), ("Late Frost", 227), ("Graft", 211)]),
            (6, "Harbour Lights", 2020, [("Moorings", 244), ("Signal Lamp", 205), ("Dry Dock", 232)]),
            (7, "Night Bus", 2024, [("Last Stop", 186), ("Sodium", 209), ("Fare", 177), ("Depot", 240)]),
            (1, "Tin Roof Weather", 2020, [("Downpour", 205), ("Gutter Song", 188)]),
            (3, "Fog Index", 2019, [("Visibility", 233), ("Horn", 197)]),
            (2, "Small Hours Club", 2018, [("Doorman", 214), ("Coat Check", 182)]),
        ]
        discs = plan.enumerated().map { i, p in
            let artist = names[p.0]
            let album = Album(id: "d-al-\(i)", title: p.1, artist: artist, artistID: "d-ar-\(p.0)", year: p.2, thumb: "album:\(p.1)", trackCount: p.3.count)
            return Disc(album: album, songs: p.3)
        }
    }

    var serverName: String { "Demo server" }
    var libraryName: String { "Music" }

    func tracks(_ d: Disc) -> [Track] {
        d.songs.enumerated().map { i, s in
            Track(id: "\(d.album.id)-\(i)", title: s.0, artist: d.album.artist, albumArtist: d.album.artist, album: d.album.title,
                  albumID: d.album.id, thumb: d.album.thumb, number: i + 1, disc: 1, durationMs: s.1 * 1000)
        }
    }

    var albumList: [Album] { discs.map(\.album) }

    func shelves() async throws -> [Shelf] {
        let a = albumList
        return [
            Shelf(id: "played", title: "Recently played", items: [a[0], a[2], a[8], a[3], a[5], a[1], a[7]].map(Item.album)),
            Shelf(id: "added", title: "Recently added", items: [a[8], a[5], a[1], a[9], a[10], a[11]].map(Item.album)),
            Shelf(id: "artists", title: "Artists you've played", items: artistsList.map(Item.artist)),
        ]
    }

    func albums() async throws -> [Album] { albumList.sorted { ($0.artist, $0.year ?? 0) < ($1.artist, $1.year ?? 0) } }
    func artists() async throws -> [Artist] { artistsList.sorted { $0.title < $1.title } }

    func playlists() async throws -> [Playlist] {
        [Playlist(id: "d-pl-0", title: "Sunday morning", thumb: "playlist:sunday", count: 6),
         Playlist(id: "d-pl-1", title: "Long drive", thumb: "playlist:drive", count: 6),
         Playlist(id: "d-pl-2", title: "Kitchen radio", thumb: "playlist:kitchen", count: 6)]
    }

    func album(_ id: String) async throws -> AlbumDetail {
        guard let d = discs.first(where: { $0.album.id == id }) else { throw PlatterError.notFound }
        return AlbumDetail(album: d.album, tracks: tracks(d))
    }

    func artist(_ id: String) async throws -> ArtistDetail {
        guard let a = artistsList.first(where: { $0.id == id }) else { throw PlatterError.notFound }
        let mine = discs.filter { $0.album.artistID == id }
        return ArtistDetail(artist: a, albums: mine.map(\.album).sorted { ($0.year ?? 0) > ($1.year ?? 0) },
                            popular: Array(mine.flatMap(tracks).prefix(5)))
    }

    func artistTracks(_ id: String) async throws -> [Track] { discs.filter { $0.album.artistID == id }.flatMap(tracks) }

    func playlist(_ id: String) async throws -> [Track] {
        let n = Int(id.split(separator: "-").last ?? "0") ?? 0
        return discs.flatMap(tracks).enumerated().filter { $0.offset % 3 == n }.map(\.element).prefix(6).map { $0 }
    }

    func search(_ query: String) async throws -> SearchResults {
        let q = query.lowercased().trimmingCharacters(in: .whitespaces)
        guard !q.isEmpty else { return SearchResults() }
        let artists = artistsList.filter { $0.title.lowercased().contains(q) }
        let albums = albumList.filter { $0.title.lowercased().contains(q) || $0.artist.lowercased().contains(q) }
        let songs = discs.flatMap(tracks).filter { $0.title.lowercased().contains(q) || $0.artist.lowercased().contains(q) }
        return SearchResults(top: artists.first.map(Item.artist) ?? albums.first.map(Item.album),
                             artists: artists, albums: albums, tracks: Array(songs.prefix(8)))
    }

    func lyrics(_ track: Track, online: Bool) async -> LyricsAnswer {
        let words = [
            "The tide went out before the morning",
            "and left the harbour full of light",
            "we counted boats along the jetty",
            "the ones that never came back right",
            "",
            "So hold the lantern by the window",
            "and let the water find its way",
            "the gulls are writing on the shoreline",
            "the things we didn't think to say",
            "",
            "Salt on the window, salt on the sill",
            "the kettle's on, the house is still",
            "if you come in on the evening swell",
            "I'll leave the door, I'll leave it well",
        ]
        var at = 14_000
        let lines = words.enumerated().map { i, w -> LyricLine in
            defer { at += w.isEmpty ? 3_000 : 6_500 }
            return LyricLine(id: i, startMs: at, text: w)
        }
        return .found(Lyrics(lines: lines, source: .demo))
    }

    func art(_ thumb: String?, size: Int) -> Art { .demo(thumb ?? "none") }
    func attempts(_ track: Track, sound: Sound) -> [URL] { [] }
    func report(_ track: Track, state: PlexServer.PlayState, positionMs: Int) async {}
}
