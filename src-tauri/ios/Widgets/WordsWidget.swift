// The playing song's words, line by line: in CarPlay's widgets, StandBy,
// the Home Screen and the Lock Screen. Its timeline holds one entry per
// line, so it moves with the song without the app; the app reloads it when
// the song, play or pause, the words or the place in the song change.

import SwiftUI
import WidgetKit

struct WordsEntry: TimelineEntry {
    let date: Date
    let moment: WordsMoment
}

struct WordsProvider: TimelineProvider {
    /// Lines per timeline. A longer song asks for a new timeline at its last entry.
    static let most = 150

    func placeholder(in context: Context) -> WordsEntry {
        WordsEntry(date: .now, moment: WordsSnapshot.sample.moment(at: .now))
    }

    func getSnapshot(in context: Context, completion: @escaping (WordsEntry) -> Void) {
        let snap = WordsSnapshot.load(from: PlatterShared.folder) ?? (context.isPreview ? WordsSnapshot.sample : nil)
        completion(WordsEntry(date: .now, moment: snap?.moment(at: .now) ?? WordsMoment.nothing))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<WordsEntry>) -> Void) {
        guard let snap = WordsSnapshot.load(from: PlatterShared.folder) else {
            completion(Timeline(entries: [WordsEntry(date: .now, moment: .nothing)], policy: .never))
            return
        }
        let now = Date.now
        let dates = snap.changes(after: now, limit: Self.most)
        var entries = [WordsEntry(date: now, moment: snap.moment(at: now))]
        entries += dates.map { WordsEntry(date: $0, moment: snap.moment(at: $0)) }
        let policy: TimelineReloadPolicy = dates.count >= Self.most ? .after(dates[dates.count - 1]) : .never
        completion(Timeline(entries: entries, policy: policy))
    }
}

extension WordsMoment {
    static let nothing = WordsMoment(kind: .nothing, line: "", next: "", title: "", artist: "", playing: false)
}

struct WordsWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: WordsShared.widgetKind, provider: WordsProvider()) { entry in
            WordsWidgetView(moment: entry.moment)
                .containerBackground(for: .widget) { Shelf.base }
        }
        .configurationDisplayName("Words")
        .description("The words of the song playing in Platter, line by line. Add it to CarPlay to sing along in the car.")
        .supportedFamilies([.systemSmall, .systemMedium, .accessoryRectangular])
    }
}

struct WordsWidgetView: View {
    let moment: WordsMoment
    @Environment(\.widgetFamily) private var family

    var body: some View {
        switch family {
        case .accessoryRectangular: WordsLockView(moment: moment)
        case .systemMedium: WordsBlock(moment: moment, size: 20, nextSize: 15, lines: 3)
        default: WordsBlock(moment: moment, size: 17, nextSize: 13, lines: 4)
        }
    }
}

/// The song on top, the line being sung big, the next one under it. Used by
/// the widget and the card.
struct WordsBlock: View {
    let moment: WordsMoment
    let size: CGFloat
    let nextSize: CGFloat
    let lines: Int
    var showSong = true

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if showSong {
                WordsSongLine(moment: moment)
                    .padding(.bottom, 6)
            }
            Spacer(minLength: 0)
            Text(moment.headline)
                .font(.system(size: moment.kind == .gap ? size * 1.3 : size, weight: .semibold))
                .foregroundStyle(moment.kind == .words || moment.kind == .gap ? Shelf.brass : Shelf.text)
                .lineLimit(lines)
                .minimumScaleFactor(0.75)
                .contentTransition(.opacity)
            if !moment.subline.isEmpty {
                Text(moment.subline)
                    .font(.system(size: nextSize))
                    .foregroundStyle(Shelf.secondary)
                    .lineLimit(2)
                    .padding(.top, 4)
            }
            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

/// The small line on top: a record, the song, and Paused when it is.
struct WordsSongLine: View {
    let moment: WordsMoment

    var body: some View {
        HStack(spacing: 6) {
            RecordDisc(diameter: 14)
            Text(moment.song.isEmpty ? "Platter" : moment.song)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Shelf.muted)
                .lineLimit(1)
            if !moment.playing && moment.kind != .nothing && moment.kind != .hidden {
                Spacer(minLength: 4)
                Text("Paused")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Shelf.muted)
            }
        }
    }
}

struct WordsLockView: View {
    let moment: WordsMoment

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(moment.headline)
                .font(.headline)
                .widgetAccentable()
                .lineLimit(2)
            if !moment.subline.isEmpty {
                Text(moment.subline)
                    .font(.caption)
                    .lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
