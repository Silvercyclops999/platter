import XCTest
@testable import PlatterKit

final class SignInTests: XCTestCase {
    func test_an_expired_code_gets_a_new_one() async throws {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/pins",
                .init(status: 201, body: #"{"id":1,"code":"ABCD","expiresIn":900}"#),
                .init(status: 201, body: #"{"id":2,"code":"WXYZ","expiresIn":900}"#))
        http.on("plex.tv/api/v2/pins/1", status: 404, json: "{}")
        http.on("plex.tv/api/v2/pins/2", .init(status: 200, body: #"{"id":2,"code":"WXYZ","authToken":null}"#),
                .init(status: 200, body: #"{"id":2,"code":"WXYZ","authToken":"tok-new"}"#))
        let shown = Shown()
        let flow = LinkSignIn(plexTV: PlexTV(http: http, identity: testIdentity), every: .milliseconds(5))
        let token = try await flow.run { await shown.add($0.code) }
        XCTAssertEqual(token, "tok-new")
        let codes = await shown.codes
        XCTAssertEqual(codes, ["ABCD", "WXYZ"])
    }

    func test_a_code_past_its_time_is_replaced_without_asking() async throws {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/pins",
                .init(status: 201, body: #"{"id":1,"code":"OLD1","expiresAt":"2000-01-01T00:00:00Z"}"#),
                .init(status: 201, body: #"{"id":2,"code":"NEW2","expiresIn":900}"#))
        http.on("plex.tv/api/v2/pins/2", status: 200, json: #"{"id":2,"code":"NEW2","authToken":"tok"}"#)
        let shown = Shown()
        let flow = LinkSignIn(plexTV: PlexTV(http: http, identity: testIdentity), every: .milliseconds(5))
        _ = try await flow.run { await shown.add($0.code) }
        let codes = await shown.codes
        XCTAssertEqual(codes, ["OLD1", "NEW2"])
        XCTAssertFalse(http.paths.contains("/api/v2/pins/1"), "an expired code isn't checked")
    }

    func test_the_qr_page_carries_the_code_and_client() {
        let code = LinkCode(id: 1, code: "AB12", expiresAt: Date())
        let url = code.approveURL(clientID: "client-1").absoluteString
        XCTAssertTrue(url.hasPrefix("https://app.plex.tv/auth#?"))
        XCTAssertTrue(url.contains("clientID=client-1"))
        XCTAssertTrue(url.contains("code=AB12"))
        XCTAssertTrue(url.contains("context%5Bdevice%5D%5Bproduct%5D=Platter"))
    }

    func test_sign_in_sends_who_the_app_is() async throws {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/pins", status: 201, json: #"{"id":7,"code":"QQQQ","expiresIn":900}"#)
        _ = try await PlexTV(http: http, identity: testIdentity).newLinkCode()
        let req = http.seen[0]
        XCTAssertEqual(req.httpMethod, "POST")
        XCTAssertEqual(req.value(forHTTPHeaderField: "X-Plex-Client-Identifier"), "test-client")
        XCTAssertEqual(req.value(forHTTPHeaderField: "X-Plex-Product"), "Platter")
        XCTAssertNil(req.url?.query, "plex.tv/link takes the short code, not a strong one")
    }

    func test_a_revoked_token_signs_out() async {
        let http = FakeHTTP()
        http.on("plex.tv/api/v2/resources", status: 401, json: "{}")
        let store = MemoryTokens("old-token")
        let outcome = await Launch.start(store: store, connector: Connector(http: http, identity: testIdentity), choice: nil)
        guard case .signIn = outcome else { return XCTFail("expected sign-in, got \(outcome)") }
        XCTAssertNil(store.load(), "the refused token is removed")
    }

    func test_no_token_goes_to_sign_in() async {
        let outcome = await Launch.start(store: MemoryTokens(), connector: Connector(http: FakeHTTP(), identity: testIdentity), choice: nil)
        guard case .signIn = outcome else { return XCTFail("expected sign-in") }
    }
}

actor Shown {
    var codes: [String] = []
    func add(_ c: String) { codes.append(c) }
}
