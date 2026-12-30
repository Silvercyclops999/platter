import XCTest
@testable import PlatterKit

final class ConnectTests: XCTestCase {
    let local = "https://10-0-0-5.abc.plex.direct:32400"
    let remote = "https://203-0-113-9.abc.plex.direct:32400"
    let relay = "https://198-51-100-2.abc.plex.direct:8443"

    func connector(_ http: FakeHTTP) -> Connector {
        Connector(http: http, identity: testIdentity, grace: .milliseconds(50))
    }

    func test_local_wins_even_when_remote_answers_first() async throws {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(server("Home", id: "s1", remote: remote, relay: relay)))
        http.on("10-0-0-5.abc.plex.direct/identity", .init(status: 200, body: "{}", delay: .milliseconds(20)))
        http.on("203-0-113-9.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("198-51-100-2.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("10-0-0-5.abc.plex.direct/library/sections", status: 200, json: musicSections)
        // A wide grace here so a busy test machine can't make local late.
        let c = try await Connector(http: http, identity: testIdentity, grace: .milliseconds(800)).connect(token: "acct", choice: nil)
        XCTAssertEqual(c.server.base.absoluteString, local)
        XCTAssertEqual(c.section, LibrarySection(id: "3", title: "Music"))
        XCTAssertEqual(c.server.token, "srv-s1", "the server's own token is used")
    }

    func test_remote_is_used_when_local_doesnt_answer() async throws {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(server("Home", id: "s1", remote: remote, relay: relay)))
        http.on("203-0-113-9.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("198-51-100-2.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("203-0-113-9.abc.plex.direct/library/sections", status: 200, json: musicSections)
        let c = try await connector(http).connect(token: "acct", choice: nil)
        XCTAssertEqual(c.server.base.absoluteString, remote)
    }

    func test_plex_direct_fallback() async throws {
        // The network's DNS drops plex.direct names: the plain local address answers.
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(server("Home", id: "s1", relay: relay)))
        http.on("10.0.0.5/identity", status: 200, json: "{}")
        http.on("198-51-100-2.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("10.0.0.5/library/sections", status: 200, json: musicSections)
        let c = try await connector(http).connect(token: "acct", choice: nil)
        XCTAssertEqual(c.server.base.absoluteString, "http://10.0.0.5:32400")
    }

    func test_no_connection_answers() async {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(server("Home", id: "s1", remote: remote, relay: relay)))
        let outcome = await Launch.start(store: MemoryTokens("acct"), connector: connector(http), choice: nil)
        guard case .problem(.unreachable("Home")) = outcome else { return XCTFail("got \(outcome)") }
    }

    func test_no_music_library_says_so() async {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(server("Films only", id: "s1")))
        http.on("10-0-0-5.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("10-0-0-5.abc.plex.direct/library/sections", status: 200, json: #"{"MediaContainer":{"Directory":[{"key":"1","type":"movie","title":"Films"}]}}"#)
        let outcome = await Launch.start(store: MemoryTokens("acct"), connector: connector(http), choice: nil)
        guard case .problem(.noMusic) = outcome else { return XCTFail("got \(outcome)") }
    }

    func test_no_servers_at_all_is_no_music() async {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: "[]")
        let outcome = await Launch.start(store: MemoryTokens("acct"), connector: connector(http), choice: nil)
        guard case .problem(.noMusic) = outcome else { return XCTFail("got \(outcome)") }
    }

    func test_owned_servers_go_first() {
        let a = ServerResource(name: "Friend", clientIdentifier: "f", owned: false, accessToken: nil, connections: [])
        let b = ServerResource(name: "Mine", clientIdentifier: "m", owned: true, accessToken: nil, connections: [])
        XCTAssertEqual(Connector.order([a, b], choice: nil).map(\.name), ["Mine", "Friend"])
        XCTAssertEqual(Connector.order([a, b], choice: LibraryChoice(serverID: "f")).map(\.name), ["Friend", "Mine"])
    }

    func test_the_library_with_the_most_songs_is_picked() async throws {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(server("Home", id: "s1")))
        http.on("10-0-0-5.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("10-0-0-5.abc.plex.direct/library/sections", status: 200, json: #"{"MediaContainer":{"Directory":[{"key":"3","type":"artist","title":"Audiobooks"},{"key":"4","type":"artist","title":"Music"}]}}"#)
        http.on("10-0-0-5.abc.plex.direct/library/sections/3/all", status: 200, json: #"{"MediaContainer":{"size":0,"totalSize":40}}"#)
        http.on("10-0-0-5.abc.plex.direct/library/sections/4/all", status: 200, json: #"{"MediaContainer":{"size":0,"totalSize":9000}}"#)
        let c = try await connector(http).connect(token: "acct", choice: nil)
        XCTAssertEqual(c.section.title, "Music")
    }

    func test_a_picked_server_that_doesnt_answer_isnt_swapped_quietly() async {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 200, json: resources(
            server("Picked", id: "p", owned: false, local: "https://10-0-0-7.def.plex.direct:32400"),
            server("Home", id: "s1")))
        http.on("10-0-0-5.abc.plex.direct/identity", status: 200, json: "{}")
        http.on("10-0-0-5.abc.plex.direct/library/sections", status: 200, json: musicSections)
        let outcome = await Launch.start(store: MemoryTokens("acct"), connector: connector(http), choice: LibraryChoice(serverID: "p"))
        guard case .problem(.unreachable("Picked")) = outcome else { return XCTFail("got \(outcome)") }
    }
}
