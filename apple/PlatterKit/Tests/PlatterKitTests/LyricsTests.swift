import XCTest
@testable import PlatterKit

final class LyricsTests: XCTestCase {
    let song = Track(id: "51", title: "First Light (feat. Ana)", artist: "Low Tide", albumArtist: "Low Tide", album: "Quiet Hours", durationMs: 201_000)

    func plex(_ http: FakeHTTP) -> PlexServer {
        PlexServer(base: URL(string: "https://10-0-0-5.abc.plex.direct:32400")!, name: "Home", token: "tk", identity: testIdentity, http: http)
    }

    func test_lrc_reads_times_headers_offsets_and_word_tags() {
        let lines = LRC.parse("""
        [ar:Low Tide]
        [offset:+500]
        [00:12.50]Morning comes <00:13.10>slow
        [00:20.00][01:05.25]Over the water
        [00:30.00]
        """)
        XCTAssertEqual(lines.map(\.startMs), [12_000, 19_500, 29_500, 64_750])
        XCTAssertEqual(lines[0].text, "Morning comes slow")
        XCTAssertEqual(lines[3].text, "Over the water", "a line with two times repeats")
        XCTAssertEqual(lines[2].text, "")
    }

    func test_plain_text_is_plain_lyrics() {
        let lines = LRC.parse("\nFirst line\n\nSecond verse\n")
        XCTAssertEqual(lines.map(\.text), ["First line", "", "Second verse"])
        XCTAssertNil(lines[0].startMs)
    }

    func test_the_sung_line_follows_the_time() {
        let l = Lyrics(lines: LRC.parse("[00:01.00]a\n[00:05.00]b\n[00:09.00]c"), source: .server)
        XCTAssertNil(l.current(at: 500))
        XCTAssertEqual(l.current(at: 5_000), 1)
        XCTAssertEqual(l.current(at: 60_000), 2)
    }

    func test_the_servers_timed_lyrics_come_first() async {
        let http = FakeHTTP()
        http.on("/library/metadata/51", status: 200, json: #"{"MediaContainer":{"Metadata":[{"ratingKey":"51","type":"track","title":"First Light","Media":[{"Part":[{"Stream":[{"streamType":2},{"streamType":4,"key":"/library/streams/8","format":"txt","timed":false},{"streamType":4,"key":"/library/streams/9","format":"lrc","timed":"1"}]}]}]}]}}"#)
        http.on("/library/streams/9", status: 200, json: #"{"MediaContainer":{"Lyrics":[{"timed":true,"Line":[{"startOffset":1000,"Span":[{"text":"Morning comes"}]},{"startOffset":4000,"Span":[{"text":"slow"}]}]}]}}"#)
        let answer = await LyricsFinder(server: plex(http), lrclib: LRCLIB(http: http)).find(song)
        XCTAssertEqual(answer, .found(Lyrics(lines: [
            LyricLine(id: 0, startMs: 1000, text: "Morning comes"),
            LyricLine(id: 1, startMs: 4000, text: "slow"),
        ], source: .server)))
        XCTAssertFalse(http.paths.contains("/api/get"), "LRCLIB isn't asked when the server has timed lyrics")
    }

    func test_lrclib_timed_beats_the_servers_plain() async {
        let http = FakeHTTP()
        http.on("/library/metadata/51", status: 200, json: #"{"MediaContainer":{"Metadata":[{"ratingKey":"51","type":"track","title":"First Light","Media":[{"Part":[{"Stream":[{"streamType":4,"key":"/library/streams/8","format":"txt"}]}]}]}]}}"#)
        http.on("/library/streams/8", status: 200, json: #"{"MediaContainer":{"Lyrics":[{"timed":false,"Line":[{"Span":[{"text":"Morning comes"}]}]}]}}"#)
        http.on("lrclib.net/api/get", status: 404, json: "{}")
        http.on("lrclib.net/api/search", status: 200, json: #"[{"trackName":"First Light","duration":260,"syncedLyrics":"[00:01.00]wrong edit"},{"trackName":"First Light","duration":201.4,"syncedLyrics":"[00:02.00]Morning comes"}]"#)
        let answer = await LyricsFinder(server: plex(http), lrclib: LRCLIB(http: http)).find(song)
        guard case .found(let l) = answer else { return XCTFail("got \(answer)") }
        XCTAssertEqual(l.source, .lrclib)
        XCTAssertEqual(l.lines.first?.text, "Morning comes", "only a hit within 2 s of the song's length counts")
        let search = http.seen.first { $0.url!.path == "/api/search" }!
        XCTAssertTrue(search.url!.query!.contains("track_name=First%20Light"), "the search drops the feat. note")
    }

    func test_plain_lyrics_when_nothing_is_timed() async {
        let http = FakeHTTP()
        http.on("/library/metadata/51", status: 200, json: #"{"MediaContainer":{"Metadata":[{"ratingKey":"51","type":"track","title":"x"}]}}"#)
        http.on("lrclib.net/api/get", status: 200, json: #"{"plainLyrics":"Line one\nLine two","syncedLyrics":null}"#)
        http.on("lrclib.net/api/search", status: 200, json: "[]")
        let answer = await LyricsFinder(server: plex(http), lrclib: LRCLIB(http: http)).find(song)
        guard case .found(let l) = answer else { return XCTFail("got \(answer)") }
        XCTAssertFalse(l.timed)
        XCTAssertEqual(l.lines.map(\.text), ["Line one", "Line two"])
    }

    func test_no_lyrics_anywhere_is_none() async {
        let http = FakeHTTP()
        http.on("/library/metadata/51", status: 200, json: #"{"MediaContainer":{"Metadata":[{"ratingKey":"51","type":"track","title":"x"}]}}"#)
        http.on("lrclib.net/api/get", status: 404, json: "{}")
        http.on("lrclib.net/api/search", status: 200, json: "[]")
        let answer = await LyricsFinder(server: plex(http), lrclib: LRCLIB(http: http)).find(song)
        XCTAssertEqual(answer, LyricsAnswer.none)
    }

    func test_a_failed_lyrics_request_isnt_cached() async {
        let http = FakeHTTP()
        // The server's lyrics stream fails and LRCLIB can't be reached: Retry, not "no lyrics".
        http.on("/library/metadata/51", status: 200, json: #"{"MediaContainer":{"Metadata":[{"ratingKey":"51","type":"track","title":"x","Media":[{"Part":[{"Stream":[{"streamType":4,"key":"/library/streams/9","timed":true}]}]}]}]}}"#)
        http.on("/library/streams/9", .init(status: 404, body: "{}"), .init(status: 200, body: #"{"MediaContainer":{"Lyrics":[{"timed":true,"Line":[{"startOffset":0,"Span":[{"text":"Back"}]}]}]}}"#))
        let finder = LyricsFinder(server: plex(http), lrclib: LRCLIB(http: http))
        let first = await finder.find(song)
        XCTAssertEqual(first, .unavailable)
        let cache = LyricsCache()
        cache.keep(song.id, first)
        XCTAssertNil(cache.answer(song.id), "a failure is never kept")
        let second = await finder.find(song)
        guard case .found = second else { return XCTFail("Retry asks again, got \(second)") }
        cache.keep(song.id, second)
        XCTAssertNotNil(cache.answer(song.id))
    }

    func test_lrclib_off_asks_only_the_server() async {
        let http = FakeHTTP()
        http.on("/library/metadata/51", status: 200, json: #"{"MediaContainer":{"Metadata":[{"ratingKey":"51","type":"track","title":"x"}]}}"#)
        let answer = await LyricsFinder(server: plex(http), lrclib: nil).find(song)
        XCTAssertEqual(answer, LyricsAnswer.none)
        XCTAssertFalse(http.seen.contains { $0.url!.host == "lrclib.net" })
    }
}
