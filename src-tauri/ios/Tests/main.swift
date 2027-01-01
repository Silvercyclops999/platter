// Tests for WordsSnapshot, the rule the Words widget and the card in the car
// share. A plain program, so it runs on any Mac without a simulator:
//
//   swiftc src-tauri/ios/Shared/WordsSnapshot.swift src-tauri/ios/Tests/main.swift -o /tmp/words-tests && /tmp/words-tests

import Foundation

var failed = 0

func expect(_ ok: Bool, _ what: String, line: Int = #line) {
    if !ok {
        failed += 1
        print("FAIL line \(line): \(what)")
    }
}

/// A song that started at second 1000 since 1970, playing, 200 s long.
func song(state: String = "timed", playing: Bool = true, positionMs: Double = 0, lines: [(Double, String)]) -> WordsSnapshot {
    WordsSnapshot(
        version: 1, card: "car", hasSong: true, hidden: false, song: "1", title: "One", artist: "Artist",
        playing: playing, positionMs: positionMs, durationMs: 200_000, at: 1000 + positionMs / 1000, state: state,
        lines: lines.map { WordsLine(ms: $0.0, text: $0.1) }
    )
}

func at(_ s: Double) -> Date { Date(timeIntervalSince1970: 1000 + s) }

let lines: [(Double, String)] = [(5_000, "First"), (9_000, ""), (12_000, "Second"), (15_000, "Third")]
let s = song(lines: lines)

// Before the first line: a gap, with the first line coming.
var m = s.moment(at: at(2))
expect(m.kind == .gap && m.next == "First", "before the first line: \(m)")
expect(s.lineIndex(at: at(2)) == nil, "no line yet")

// On a line, and its next one with words (the gap is skipped).
m = s.moment(at: at(5))
expect(m.kind == .words && m.line == "First" && m.next == "Second", "on the first line: \(m)")
expect(m.headline == "First" && m.subline == "Second", "first line words")

// Between verses.
m = s.moment(at: at(10))
expect(m.kind == .gap && m.headline == "♪" && m.next == "Second", "between verses: \(m)")

// After the last line it stays.
m = s.moment(at: at(100))
expect(m.kind == .words && m.line == "Third" && m.next == "", "after the last line: \(m)")

// Paused far into the song: the place is where it paused, whatever the time.
let paused = song(playing: false, positionMs: 13_000, lines: lines)
m = paused.moment(at: at(500))
expect(m.kind == .words && m.line == "Second" && !m.playing, "paused: \(m)")
expect(paused.changes(after: at(500), limit: 10).isEmpty, "a paused song changes nothing by itself")

// A seek far ahead: the file says where, and the line follows.
let seeked = song(positionMs: 14_000, lines: lines)
expect(seeked.moment(at: at(14.5)).line == "Second", "seeked to 14 s, half a second on")
expect(seeked.moment(at: at(15)).line == "Third", "seeked, one second on")

// The times lines change: each start still to come, then when the song goes stale.
let c = s.changes(after: at(6), limit: 10)
expect(c.count == 4, "three lines to come and the stale moment: \(c)")
expect(c.first == at(9) && c[1] == at(12) && c[2] == at(15), "line starts: \(c)")
expect(c.last == at(230), "the song should have ended 30 s before: \(c)")
expect(s.changes(after: at(6), limit: 2) == [at(9), at(12)], "the limit holds")

// A song that should have ended a while ago stops counting as playing.
m = s.moment(at: at(231))
expect(!m.playing, "stale song isn't playing")
expect(s.changes(after: at(231), limit: 10).isEmpty, "nothing changes after that")

// No lines, untimed, still looking, hidden, nothing.
m = song(state: "none", lines: []).moment(at: at(1))
expect(m.kind == .noWords && m.headline == "One" && m.subline == "No words for this one", "no words: \(m)")
m = song(state: "timed", lines: [(0, ""), (4000, "")]).moment(at: at(1))
expect(m.kind == .noWords, "only gaps count as no words: \(m)")
m = song(state: "untimed", lines: []).moment(at: at(1))
expect(m.kind == .untimed && m.subline == "Words aren't timed for this one", "untimed: \(m)")
m = song(state: "looking", lines: []).moment(at: at(1))
expect(m.kind == .finding && m.subline == "Finding the words", "looking: \(m)")
expect(song(state: "looking", lines: []).changes(after: at(1), limit: 5) == [at(230)], "looking still goes stale")
var hidden = song(lines: lines)
hidden.hidden = true
m = hidden.moment(at: at(6))
expect(m.kind == .hidden && m.line == "" && m.title == "" && m.headline == "Platter", "hidden shows no song: \(m)")
var nothing = song(lines: [])
nothing.hasSong = false
expect(nothing.moment(at: at(1)).kind == .nothing, "nothing played")

// Widget entries are dated at exactly a line's start: with a real wall
// clock (fractions of a second) rounding must never show the line before.
var real = song(lines: lines)
real.at = 1_800_000_123.456
real.positionMs = 3_217
var early = 0
for d in real.changes(after: real.startDate, limit: 10) where d < real.endDate {
    let i = real.lineIndex(at: d) ?? -1
    if i < 0 || real.startDate.addingTimeInterval(real.lines[i].ms / 1000) != d { early += 1 }
}
expect(early == 0, "\(early) entries showed the line before")
for (ms, text) in lines where !text.isEmpty {
    expect(real.moment(at: real.startDate.addingTimeInterval(ms / 1000)).line == text, "on time: \(text)")
}

// A song that should have ended stays on its last line, not an early one.
expect(s.moment(at: at(500)).line == "Third", "stale stays at the end")

// The setting off: the widget says so.
var off = song(lines: lines)
off.card = "off"
expect(off.moment(at: at(6)).kind == .off, "setting off")

// The app's file decodes, field names as Rust writes them.
let json = """
{"version":1,"card":"always","has_song":true,"hidden":false,"song":"42","title":"T","artist":"A","playing":true,
 "position_ms":1000,"duration_ms":180000,"at":1800000000.5,"state":"timed","lines":[{"ms":500,"text":"Hi"}]}
"""
let decoded = WordsSnapshot.decode(Data(json.utf8))
expect(decoded?.card == "always" && decoded?.positionMs == 1000 && decoded?.lines.first?.text == "Hi", "decodes: \(String(describing: decoded))")
expect(WordsSnapshot.decode(Data("{}".utf8)) == nil, "a broken file is nothing")

if failed > 0 {
    print("\(failed) failed")
    exit(1)
}
print("words: all passed")
