import Foundation

public struct LyricLine: Sendable, Equatable, Identifiable {
    public let id: Int
    /// When the line is sung, in milliseconds. Nil for plain lyrics.
    public let startMs: Int?
    public let text: String

    public init(id: Int, startMs: Int?, text: String) {
        self.id = id
        self.startMs = startMs
        self.text = text
    }
}

public struct Lyrics: Sendable, Equatable {
    public enum Source: String, Sendable { case server, lrclib, demo }

    public let lines: [LyricLine]
    public let source: Source

    public init(lines: [LyricLine], source: Source) {
        self.lines = lines
        self.source = source
    }

    public var timed: Bool { lines.contains { $0.startMs != nil } }

    /// The line being sung at `ms` (the last one started), if any.
    public func current(at ms: Int) -> Int? {
        guard timed else { return nil }
        var found: Int?
        for (i, line) in lines.enumerated() {
            guard let s = line.startMs else { continue }
            if s <= ms { found = i } else { break }
        }
        return found
    }
}

/// What the lyrics view shows.
public enum LyricsAnswer: Sendable, Equatable {
    case found(Lyrics)
    /// Every source answered and none has lyrics for the song.
    case none
    /// A source couldn't be asked; the view offers Retry. Never remembered.
    case unavailable
}

// MARK: - Reading lyrics

public enum LRC {
    /// Reads LRC: `[mm:ss.xx]` tags (several on a line repeat it), an
    /// `[offset:]` header, and word tags `<mm:ss.xx>` (dropped). Text with no
    /// tags at all is read as plain lyrics.
    public static func parse(_ text: String) -> [LyricLine] {
        var timed: [(Int, String)] = []
        var plain: [String] = []
        var offset = 0
        var sawTag = false
        for raw in text.replacingOccurrences(of: "\r\n", with: "\n").split(separator: "\n", omittingEmptySubsequences: false) {
            var line = Substring(raw)
            var stamps: [Int] = []
            while line.hasPrefix("["), let close = line.firstIndex(of: "]") {
                let tag = line[line.index(after: line.startIndex)..<close]
                if let ms = stamp(tag) {
                    stamps.append(ms)
                } else if tag.lowercased().hasPrefix("offset:") {
                    offset = Int(tag.dropFirst(7).trimmingCharacters(in: .whitespaces)) ?? 0
                    sawTag = true
                } else if tag.contains(":") {
                    sawTag = true // a header such as [ar:] or [by:]
                } else {
                    break
                }
                line = line[line.index(after: close)...]
            }
            let words = stripWordTags(String(line)).trimmingCharacters(in: .whitespaces)
            if stamps.isEmpty {
                if !sawTag || !words.isEmpty { plain.append(words) }
            } else {
                sawTag = true
                for s in stamps { timed.append((s, words)) }
            }
        }
        if !timed.isEmpty {
            // A positive offset means the lyrics come earlier.
            return timed.sorted { $0.0 < $1.0 }.enumerated().map { i, t in
                LyricLine(id: i, startMs: max(0, t.0 - offset), text: t.1)
            }
        }
        let trimmed = trimBlankEdges(plain)
        return trimmed.enumerated().map { LyricLine(id: $0.offset, startMs: nil, text: $0.element) }
    }

    static func stamp(_ tag: Substring) -> Int? {
        let parts = tag.split(separator: ":", maxSplits: 1)
        guard parts.count == 2, let min = Int(parts[0]), let sec = Double(parts[1].replacingOccurrences(of: ",", with: ".")) else { return nil }
        return min * 60_000 + Int((sec * 1000).rounded())
    }

    static func stripWordTags(_ s: String) -> String {
        guard s.contains("<") else { return s }
        var out = ""
        var i = s.startIndex
        while i < s.endIndex {
            if s[i] == "<", let close = s[i...].firstIndex(of: ">"), stamp(s[s.index(after: i)..<close]) != nil {
                i = s.index(after: close)
                continue
            }
            out.append(s[i])
            i = s.index(after: i)
        }
        return out.replacingOccurrences(of: "  ", with: " ")
    }

    static func trimBlankEdges(_ lines: [String]) -> [String] {
        var l = lines
        while l.first?.isEmpty == true { l.removeFirst() }
        while l.last?.isEmpty == true { l.removeLast() }
        return l
    }
}

struct RawLyrics: Decodable {
    let provider: String?
    let timed: Bool
    let Line: [RawLine]?

    struct RawLine: Decodable {
        let startOffset: Int?
        let Span: [RawSpan]?

        enum CodingKeys: String, CodingKey { case startOffset, Span }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            startOffset = c.flexInt(.startOffset)
            Span = try? c.decode([RawSpan].self, forKey: .Span)
        }
    }

    struct RawSpan: Decodable { let text: String? }

    enum CodingKeys: String, CodingKey { case provider, timed, Line }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        provider = try? c.decode(String.self, forKey: .provider)
        timed = c.flexBool(.timed)
        Line = try? c.decode([RawLine].self, forKey: .Line)
    }

    var lines: [LyricLine] {
        (Line ?? []).enumerated().map { i, l in
            let text = (l.Span ?? []).compactMap(\.text).joined(separator: " ")
            return LyricLine(id: i, startMs: timed ? l.startOffset : nil, text: text)
        }
    }
}

// MARK: - LRCLIB

/// LRCLIB (lrclib.net), a free lyrics database. Only the song's artist,
/// title, album and length are sent.
public struct LRCLIB: Sendable {
    public static let base = URL(string: "https://lrclib.net/api")!

    let http: HTTPClient
    let base: URL
    let userAgent: String

    public init(http: HTTPClient, base: URL = LRCLIB.base, userAgent: String = "Platter (https://github.com/Silvercyclops999/platter)") {
        self.http = http
        self.base = base
        self.userAgent = userAgent
    }

    public struct Record: Decodable, Sendable, Equatable {
        public let trackName: String?
        public let artistName: String?
        public let duration: Double?
        public let instrumental: Bool?
        public let plainLyrics: String?
        public let syncedLyrics: String?
    }

    func request(_ path: String, _ query: [(String, String)]) -> URLRequest {
        var c = URLComponents(url: base.appendingPathComponent(path), resolvingAgainstBaseURL: false)!
        c.queryItems = query.map { URLQueryItem(name: $0.0, value: $0.1) }
        var r = URLRequest(url: c.url!)
        r.setValue(userAgent, forHTTPHeaderField: "User-Agent")
        r.setValue("application/json", forHTTPHeaderField: "Accept")
        return r
    }

    /// The exact lookup. Nil when LRCLIB doesn't know the song.
    public func get(_ t: Track) async throws -> Record? {
        let req = request("get", [
            ("artist_name", t.artist), ("track_name", t.title), ("album_name", t.album),
            ("duration", String((t.durationMs + 500) / 1000)),
        ])
        do {
            return try await http.json(Record.self, req)
        } catch PlatterError.notFound {
            return nil
        }
    }

    /// Search by artist and title; hits within 2 s of the song's length.
    public func search(_ t: Track) async throws -> [Record] {
        let req = request("search", [("artist_name", t.artist), ("track_name", Self.coreTitle(t.title))])
        let all = try await http.json([Record].self, req)
        let secs = Double(t.durationMs) / 1000
        return all.filter { r in
            guard let d = r.duration else { return false }
            return abs(d - secs) <= 2
        }
    }

    /// The title without a "(feat. ...)" or "[with ...]" note.
    static func coreTitle(_ title: String) -> String {
        var t = title
        for open in ["(feat", "(ft.", "[feat", "(with ", "[with "] {
            if let r = t.range(of: open, options: .caseInsensitive) { t = String(t[..<r.lowerBound]) }
        }
        return t.trimmingCharacters(in: .whitespaces)
    }
}

// MARK: - Picking

/// Finds a song's lyrics the way the phone does: the server's timed lyrics,
/// then LRCLIB's exact match, then a close LRCLIB search hit, then plain
/// lyrics from either.
public struct LyricsFinder: Sendable {
    let server: PlexServer
    let lrclib: LRCLIB?

    public init(server: PlexServer, lrclib: LRCLIB?) {
        self.server = server
        self.lrclib = lrclib
    }

    public func find(_ track: Track) async -> LyricsAnswer {
        var failed = false
        var serverPlain: Lyrics?

        // The server's own (a file next to the song, or Plex's).
        do {
            let streams = try await server.lyricStreams(track.id)
            for s in streams.sorted(by: { $0.timed && !$1.timed }) {
                guard let key = s.key else { continue }
                let lines = try await server.lyrics(stream: key).first?.lines ?? []
                guard lines.contains(where: { !$0.text.isEmpty }) else { continue }
                let l = Lyrics(lines: lines, source: .server)
                if l.timed { return .found(l) }
                serverPlain = serverPlain ?? l
            }
        } catch {
            failed = true
        }

        var lrclibPlain: Lyrics?
        if let lrclib {
            do {
                var records: [LRCLIB.Record] = []
                if let exact = try await lrclib.get(track) { records.append(exact) }
                if !records.contains(where: { $0.syncedLyrics?.isEmpty == false }) {
                    records += try await lrclib.search(track)
                }
                for r in records {
                    if let synced = r.syncedLyrics, !synced.isEmpty {
                        let lines = LRC.parse(synced)
                        if lines.contains(where: { $0.startMs != nil }) { return .found(Lyrics(lines: lines, source: .lrclib)) }
                    }
                    if lrclibPlain == nil, let plain = r.plainLyrics, !plain.isEmpty {
                        lrclibPlain = Lyrics(lines: LRC.parse(plain), source: .lrclib)
                    }
                }
            } catch {
                failed = true
            }
        }

        if let p = serverPlain ?? lrclibPlain { return .found(p) }
        return failed ? .unavailable : .none
    }
}
