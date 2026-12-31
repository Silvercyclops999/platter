// The playing song's words, as the app leaves them for the Words widget and
// the card in the car. The app's Rust side writes the file
// (src-tauri/src/platform/widget_words.rs); keep the two in step.
//
// This is the one place that decides which line is being sung, for both
// the widget and the card. Foundation only, so its tests run as a plain
// program (src-tauri/ios/Tests).

import Foundation

enum WordsShared {
    static let file = "words.json"
    static let widgetKind = "PlatterWords"
    /// A song that should have ended this long ago stops counting as playing:
    /// the app stopped without saying so.
    static let staleAfter: TimeInterval = 30
}

struct WordsLine: Codable, Equatable {
    var ms: Double
    /// Empty: a gap between verses.
    var text: String
}

struct WordsSnapshot: Codable, Equatable {
    var version: Int
    /// When the card in the car may show: "car", "always" or "off".
    var card: String
    var hasSong: Bool
    /// "Song on widgets" is off: no song and no words.
    var hidden: Bool
    var song: String
    var title: String
    var artist: String
    var playing: Bool
    var positionMs: Double
    var durationMs: Double
    /// Seconds since 1970 when `positionMs` was true.
    var at: Double
    /// "looking", "timed", "untimed" or "none".
    var state: String
    var lines: [WordsLine]

    static func decode(_ data: Data) -> WordsSnapshot? {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try? decoder.decode(WordsSnapshot.self, from: data)
    }

    static func load(from folder: URL?) -> WordsSnapshot? {
        guard let url = folder?.appendingPathComponent(WordsShared.file),
              let data = try? Data(contentsOf: url) else { return nil }
        return decode(data)
    }

    /// When the song started, counting from where it was at `at`.
    var startDate: Date { Date(timeIntervalSince1970: at - positionMs / 1000) }
    var endDate: Date { startDate.addingTimeInterval(durationMs / 1000) }

    func isPlaying(at date: Date) -> Bool {
        guard playing else { return false }
        guard durationMs > 0 else { return true }
        return date < endDate.addingTimeInterval(WordsShared.staleAfter)
    }

    /// Where the song is at `date`, in ms. A song that should have ended
    /// stays at its end.
    func position(at date: Date) -> Double {
        if isPlaying(at: date) { return date.timeIntervalSince(startDate) * 1000 }
        if playing && durationMs > 0 { return durationMs }
        return positionMs
    }

    /// The line being sung at `date`: the last one started. Nil before the
    /// first line, or with no timed lines.
    func lineIndex(at date: Date) -> Int? {
        guard state == "timed", !lines.isEmpty else { return nil }
        // A widget entry is dated at its line's start; a hair over it, so
        // rounding never shows the line before.
        let ms = position(at: date) + 1
        var lo = 0
        var hi = lines.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if lines[mid].ms <= ms { lo = mid + 1 } else { hi = mid }
        }
        return lo == 0 ? nil : lo - 1
    }

    /// The first line with words after `index` (from the start for nil).
    private func nextWords(after index: Int?) -> String {
        let from = (index ?? -1) + 1
        guard from < lines.count else { return "" }
        return lines[from...].first(where: { !$0.text.isEmpty })?.text ?? ""
    }

    /// What the widget and the card show at `date`.
    func moment(at date: Date) -> WordsMoment {
        let playingNow = isPlaying(at: date)
        func plain(_ kind: WordsMoment.Kind) -> WordsMoment {
            WordsMoment(kind: kind, line: "", next: "", title: title, artist: artist, playing: playingNow)
        }
        if hidden {
            return WordsMoment(kind: .hidden, line: "", next: "", title: "", artist: "", playing: playingNow)
        }
        guard hasSong else { return plain(.nothing) }
        if card == "off" { return plain(.off) }
        switch state {
        case "looking": return plain(.finding)
        case "untimed": return plain(.untimed)
        case "timed" where lines.contains(where: { !$0.text.isEmpty }): break
        default: return plain(.noWords)
        }
        guard let i = lineIndex(at: date) else {
            var m = plain(.gap)
            m.next = nextWords(after: nil)
            return m
        }
        var m = plain(lines[i].text.isEmpty ? .gap : .words)
        m.line = lines[i].text
        m.next = nextWords(after: i)
        return m
    }

    /// The times after `date` when what's shown changes, soonest first: each
    /// line's start while it plays, and the moment a song that should have
    /// ended stops counting as playing. At most `limit`.
    func changes(after date: Date, limit: Int) -> [Date] {
        guard isPlaying(at: date), limit > 0 else { return [] }
        var out: [Date] = []
        if state == "timed" {
            let ms = position(at: date)
            let start = startDate
            for line in lines where line.ms > ms {
                out.append(start.addingTimeInterval(line.ms / 1000))
                if out.count >= limit { return out }
            }
        }
        if durationMs > 0 {
            let stale = endDate.addingTimeInterval(WordsShared.staleAfter)
            if stale > date, out.last.map({ $0 < stale }) ?? true { out.append(stale) }
        }
        return Array(out.prefix(limit))
    }

    static let sample = WordsSnapshot(
        version: 1, card: "car", hasSong: true, hidden: false, song: "sample", title: "Song title", artist: "Artist",
        playing: true, positionMs: 12_000, durationMs: 200_000, at: Date().timeIntervalSince1970, state: "timed",
        lines: [
            WordsLine(ms: 8_000, text: "The words of the song"),
            WordsLine(ms: 14_000, text: "follow along, line by line"),
        ]
    )
}

/// One moment of the song's words: what the widget and the card draw.
struct WordsMoment: Codable, Hashable {
    enum Kind: String, Codable, Hashable {
        /// A line being sung.
        case words
        /// Before the first line or between verses.
        case gap
        /// The words are still being looked up.
        case finding
        /// Only words without times.
        case untimed
        /// No words for this song.
        case noWords
        /// Nothing played yet.
        case nothing
        /// "Song on widgets" is off.
        case hidden
        /// "Words in the car" is off.
        case off
    }

    var kind: Kind
    var line: String
    var next: String
    var title: String
    var artist: String
    var playing: Bool

    /// The words to show big, or what to say instead.
    var headline: String {
        switch kind {
        case .words: return line
        case .gap: return "♪"
        case .finding, .untimed, .noWords, .off: return title
        case .nothing: return "Nothing playing"
        case .hidden: return "Platter"
        }
    }

    /// The smaller line under it.
    var subline: String {
        switch kind {
        case .words, .gap: return next
        case .finding: return "Finding the words"
        case .untimed: return "Words aren't timed for this one"
        case .noWords: return "No words for this one"
        case .off: return "Words in the car is off in Settings"
        case .nothing: return "Play something to see its words"
        case .hidden: return playing ? "Playing" : "Paused"
        }
    }

    /// The song, for the top of the card.
    var song: String {
        switch kind {
        case .words, .gap, .finding, .untimed, .noWords, .off:
            return artist.isEmpty ? title : "\(title) · \(artist)"
        case .nothing, .hidden:
            return ""
        }
    }
}
