import XCTest
@testable import PlatterKit

final class LibraryTests: XCTestCase {
    func plex(_ http: FakeHTTP) -> PlexServer {
        PlexServer(base: URL(string: "https://10-0-0-5.abc.plex.direct:32400")!, name: "Home", token: "tk", identity: testIdentity, http: http)
    }

    let albumJSON = #"{"MediaContainer":{"Metadata":[{"ratingKey":"50","type":"album","title":"Quiet Hours","parentTitle":"Low Tide","parentRatingKey":"40","year":2019,"thumb":"/library/metadata/50/thumb/1","leafCount":2}]}}"#
    let tracksJSON = #"{"MediaContainer":{"Metadata":[{"ratingKey":51,"type":"track","title":"First Light","grandparentTitle":"Low Tide","parentTitle":"Quiet Hours","parentRatingKey":"50","index":1,"parentIndex":1,"duration":201000,"Media":[{"container":"flac","Part":[{"key":"/library/parts/9/1/file.flac","container":"flac"}]}]},{"ratingKey":"52","type":"track","title":"Harbour (feat. Ana)","grandparentTitle":"Low Tide","originalTitle":"Low Tide, Ana","parentTitle":"Quiet Hours","index":"2","duration":"180500"}]}}"#

    func test_an_album_reads_with_its_songs() async throws {
        let http = FakeHTTP()
        http.on("/library/metadata/50", status: 200, json: albumJSON)
        http.on("/library/metadata/50/children", status: 200, json: tracksJSON)
        let d = try await plex(http).album("50")
        XCTAssertEqual(d.album.title, "Quiet Hours")
        XCTAssertEqual(d.album.artist, "Low Tide")
        XCTAssertEqual(d.album.year, 2019)
        XCTAssertEqual(d.tracks.map(\.id), ["51", "52"], "number ids read too")
        XCTAssertEqual(d.tracks[0].partKey, "/library/parts/9/1/file.flac")
        XCTAssertEqual(d.tracks[1].artist, "Low Tide, Ana", "the song's own artists")
        XCTAssertEqual(d.tracks[1].number, 2)
        XCTAssertEqual(d.tracks[1].durationMs, 180500)
        XCTAssertEqual(d.tracks[0].thumb, "/library/metadata/50/thumb/1", "songs get the album's cover")
    }

    func test_albums_sort_by_artist_then_year() {
        let a = [
            Album(id: "1", title: "Later", artist: "The Birds", year: 2020),
            Album(id: "2", title: "Earlier", artist: "Birds", year: 2001),
            Album(id: "3", title: "Zed", artist: "Acorn", year: 1999),
        ]
        XCTAssertEqual(PlexServer.byArtistThenYear(a).map(\.id), ["3", "2", "1"])
    }

    func test_search_keeps_only_this_library() async throws {
        let http = FakeHTTP()
        http.on("/hubs/search", status: 200, json: #"""
        {"MediaContainer":{"Hub":[
          {"hubIdentifier":"artist","title":"Artists","type":"artist","Metadata":[{"ratingKey":"40","type":"artist","title":"Low Tide","librarySectionID":3}]},
          {"hubIdentifier":"movie","title":"Movies","type":"movie","Metadata":[{"ratingKey":"9","type":"movie","title":"Low Tide","librarySectionID":1}]},
          {"hubIdentifier":"track","title":"Tracks","type":"track","Metadata":[{"ratingKey":"51","type":"track","title":"First Light","grandparentTitle":"Low Tide","librarySectionID":3},{"ratingKey":"77","type":"track","title":"Other","grandparentTitle":"X","librarySectionID":8}]}
        ]}}
        """#)
        let r = try await plex(http).search("low tide", in: LibrarySection(id: "3", title: "Music"))
        XCTAssertEqual(r.artists.map(\.title), ["Low Tide"])
        XCTAssertEqual(r.tracks.map(\.id), ["51"])
        XCTAssertEqual(r.top, .artist(Artist(id: "40", title: "Low Tide")), "an exact name is the top match")
    }

    func test_an_empty_search_asks_nothing() async throws {
        let http = FakeHTTP()
        let r = try await plex(http).search("   ", in: LibrarySection(id: "3", title: "Music"))
        XCTAssertTrue(r.isEmpty)
        XCTAssertTrue(http.seen.isEmpty)
    }

    func test_long_lists_are_read_page_by_page() async throws {
        let http = FakeHTTP()
        let page1 = (0..<500).map { #"{"ratingKey":"\#($0)","type":"artist","title":"A\#($0)"}"# }.joined(separator: ",")
        http.on("/library/sections/3/all",
                .init(status: 200, body: #"{"MediaContainer":{"totalSize":501,"Metadata":[\#(page1)]}}"#),
                .init(status: 200, body: #"{"MediaContainer":{"totalSize":501,"Metadata":[{"ratingKey":"500","type":"artist","title":"Last"}]}}"#))
        let artists = try await plex(http).artists(LibrarySection(id: "3", title: "Music"))
        XCTAssertEqual(artists.count, 501)
        XCTAssertEqual(http.seen.count, 2)
        XCTAssertEqual(http.seen[1].value(forHTTPHeaderField: "X-Plex-Container-Start"), "500")
    }

    func test_an_unplayable_file_falls_back() {
        let t = Track(id: "51", title: "First Light", artist: "Low Tide", albumArtist: "Low Tide", album: "Quiet Hours", durationMs: 201000, partKey: "/library/parts/9/1/file.flac")
        let p = plex(FakeHTTP())
        let tries = p.attempts(t, sound: .original)
        XCTAssertEqual(tries.count, 2)
        XCTAssertTrue(tries[0].path.hasSuffix("/file.flac"))
        XCTAssertTrue(tries[0].query!.contains("X-Plex-Token=tk"))
        XCTAssertTrue(tries[1].path.contains("/music/:/transcode/universal/start.mp3"))
        XCTAssertTrue(tries[1].query!.contains("path=/library/metadata/51"))
        XCTAssertEqual(p.attempts(t, sound: .smaller).count, 1, "Smaller goes straight to the converted copy")
    }

    func test_home_rows_get_platters_names() async throws {
        let http = FakeHTTP()
        http.on("/hubs/sections/3", status: 200, json: #"""
        {"MediaContainer":{"Hub":[
          {"hubIdentifier":"music.recent.played.3","title":"Recently Played","type":"album","Metadata":[{"ratingKey":"50","type":"album","title":"Quiet Hours","parentTitle":"Low Tide"}]},
          {"hubIdentifier":"music.recent.added.3","title":"Recently Added","type":"album","Metadata":[]},
          {"hubIdentifier":"music.station.3","title":"Stations For You","type":"station","Metadata":[{"ratingKey":"x","type":"station","title":"Radio"}]}
        ]}}
        """#)
        let rows = try await plex(http).shelves(LibrarySection(id: "3", title: "Music"))
        XCTAssertEqual(rows.map(\.title), ["Recently played"], "empty rows and things that can't play here are left out")
    }
}
