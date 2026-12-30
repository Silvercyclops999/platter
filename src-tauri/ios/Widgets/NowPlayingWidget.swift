// What's playing, or the last thing played, with play/pause and skip.
// The app redraws it whenever the song, play or pause, or the place in the
// song changes; between those it draws the progress line by itself.

import AppIntents
import SwiftUI
import WidgetKit

struct NowPlayingEntry: TimelineEntry {
    let date: Date
    let snapshot: NowPlayingSnapshot
    let cover: UIImage?
}

struct NowPlayingProvider: TimelineProvider {
    func placeholder(in context: Context) -> NowPlayingEntry {
        NowPlayingEntry(date: .now, snapshot: .sample, cover: nil)
    }

    func getSnapshot(in context: Context, completion: @escaping (NowPlayingEntry) -> Void) {
        let snap = NowPlayingSnapshot.load() ?? (context.isPreview ? .sample : .empty)
        completion(NowPlayingEntry(date: .now, snapshot: snap, cover: loadCover(snap.coverURL)))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<NowPlayingEntry>) -> Void) {
        let snap = NowPlayingSnapshot.load() ?? .empty
        let cover = loadCover(snap.coverURL)
        var entries = [NowPlayingEntry(date: .now, snapshot: snap, cover: cover)]
        // If the app goes quiet mid-song (iOS ended it), the widget stops
        // saying it plays a little after the song would have ended.
        if snap.isPlaying(at: .now), snap.durationMs > 0 {
            let stale = snap.endDate.addingTimeInterval(31)
            entries.append(NowPlayingEntry(date: stale, snapshot: snap, cover: cover))
        }
        completion(Timeline(entries: entries, policy: .never))
    }
}

struct NowPlayingWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: PlatterShared.widgetKind, provider: NowPlayingProvider()) { entry in
            NowPlayingView(entry: entry)
                .containerBackground(for: .widget) { Shelf.base }
        }
        .configurationDisplayName("Now playing")
        .description("What's playing in Platter, with play, pause and skip.")
        .supportedFamilies([.systemSmall, .systemMedium, .accessoryRectangular, .accessoryCircular, .accessoryInline])
    }
}

struct NowPlayingView: View {
    let entry: NowPlayingEntry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        switch family {
        case .systemMedium: MediumView(entry: entry)
        case .accessoryRectangular: LockRectangleView(entry: entry)
        case .accessoryCircular: LockCircleView(entry: entry)
        case .accessoryInline: LockInlineView(entry: entry)
        default: SmallView(entry: entry)
        }
    }
}

// MARK: - Words

/// The lines a widget shows: the song, or what to do when there's none.
struct Lines {
    let title: String
    let subtitle: String

    init(_ s: NowPlayingSnapshot) {
        if s.hidden {
            title = "Platter"
            subtitle = s.playing ? "Playing" : "Paused"
        } else if s.hasSong {
            title = s.title
            subtitle = s.artist
        } else {
            title = "Nothing playing"
            subtitle = "Open Platter to start"
        }
    }
}

struct TitleLine: View {
    let snapshot: NowPlayingSnapshot
    let size: CGFloat
    let lines: Int

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 4) {
            Text(Lines(snapshot).title)
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(Shelf.text)
                .lineLimit(lines)
            if snapshot.explicit && !snapshot.hidden {
                ExplicitMark()
            }
        }
    }
}

struct ExplicitMark: View {
    var body: some View {
        Text("E")
            .font(.system(size: 9, weight: .bold))
            .foregroundStyle(Shelf.base)
            .frame(width: 13, height: 13)
            .background(RoundedRectangle(cornerRadius: 2).fill(Shelf.muted))
            .accessibilityLabel("Explicit")
    }
}

// MARK: - Buttons

struct PlayButton: View {
    let playing: Bool
    let size: CGFloat

    var body: some View {
        Button(intent: TogglePlaybackIntent()) {
            Image(systemName: playing ? "pause.fill" : "play.fill")
                .font(.system(size: size * 0.4, weight: .bold))
                .foregroundStyle(Shelf.onBrass)
                .offset(x: playing ? 0 : size * 0.03)
                .frame(width: size, height: size)
                .background(Circle().fill(Shelf.brass))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(playing ? "Pause" : "Play")
    }
}

struct SkipButton: View {
    let forward: Bool

    var body: some View {
        Group {
            if forward {
                Button(intent: NextSongIntent()) { glyph }
            } else {
                Button(intent: PreviousSongIntent()) { glyph }
            }
        }
        .buttonStyle(.plain)
        .accessibilityLabel(forward ? "Next song" : "Previous song")
    }

    private var glyph: some View {
        Image(systemName: forward ? "forward.fill" : "backward.fill")
            .font(.system(size: 15, weight: .semibold))
            .foregroundStyle(Shelf.text)
            .frame(width: 36, height: 36)
            .contentShape(Rectangle())
    }
}

struct ProgressLine: View {
    let snapshot: NowPlayingSnapshot
    let date: Date

    var body: some View {
        Group {
            if snapshot.isPlaying(at: date) && snapshot.durationMs > 0 && snapshot.startDate < snapshot.endDate {
                // Draws itself as the song plays; no redraws needed.
                ProgressView(timerInterval: snapshot.startDate...snapshot.endDate, countsDown: false) {
                    EmptyView()
                } currentValueLabel: {
                    EmptyView()
                }
            } else {
                ProgressView(value: snapshot.progress(at: date))
            }
        }
        .progressViewStyle(.linear)
        .tint(Shelf.brass)
        .frame(height: 3)
    }
}

// MARK: - Home Screen

struct SmallView: View {
    let entry: NowPlayingEntry

    var body: some View {
        let s = entry.snapshot
        let playing = s.isPlaying(at: entry.date)
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 0) {
                if s.hidden {
                    RecordDisc(diameter: 58)
                } else {
                    CoverArt(image: entry.cover, side: 64)
                        .shadow(color: .black.opacity(0.22), radius: 3, x: 0, y: 1)
                }
                Spacer(minLength: 6)
                PlayButton(playing: playing, size: 40)
            }
            Spacer(minLength: 8)
            TitleLine(snapshot: s, size: 15, lines: 2)
            Text(Lines(s).subtitle)
                .font(.system(size: 13))
                .foregroundStyle(Shelf.secondary)
                .lineLimit(1)
                .padding(.top, 1)
        }
    }
}

struct MediumView: View {
    let entry: NowPlayingEntry

    var body: some View {
        let s = entry.snapshot
        let playing = s.isPlaying(at: entry.date)
        HStack(spacing: 14) {
            if s.hidden {
                RecordDisc(diameter: 112)
            } else {
                SleeveWithRecord(cover: entry.cover, playing: playing, side: 112)
            }
            VStack(alignment: .leading, spacing: 0) {
                TitleLine(snapshot: s, size: 16, lines: 2)
                Text(Lines(s).subtitle)
                    .font(.system(size: 13))
                    .foregroundStyle(Shelf.secondary)
                    .lineLimit(1)
                    .padding(.top, 2)
                Spacer(minLength: 6)
                if s.hasSong && !s.hidden {
                    ProgressLine(snapshot: s, date: entry.date)
                        .padding(.bottom, 8)
                }
                HStack(spacing: 0) {
                    SkipButton(forward: false)
                    Spacer(minLength: 0)
                    PlayButton(playing: playing, size: 40)
                    Spacer(minLength: 0)
                    SkipButton(forward: true)
                }
            }
        }
    }
}

// MARK: - Lock Screen

struct LockRectangleView: View {
    let entry: NowPlayingEntry

    var body: some View {
        let s = entry.snapshot
        let playing = s.isPlaying(at: entry.date)
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 1) {
                Text(Lines(s).title)
                    .font(.headline)
                    .widgetAccentable()
                    .lineLimit(1)
                Text(Lines(s).subtitle)
                    .font(.caption)
                    .lineLimit(1)
                if s.hasSong && !s.hidden && s.durationMs > 0 {
                    ProgressLine(snapshot: s, date: entry.date)
                        .padding(.top, 3)
                }
            }
            Spacer(minLength: 0)
            Button(intent: TogglePlaybackIntent()) {
                Image(systemName: playing ? "pause.fill" : "play.fill")
                    .font(.system(size: 18, weight: .bold))
                    .frame(width: 32, height: 32)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(playing ? "Pause" : "Play")
        }
    }
}

struct LockCircleView: View {
    let entry: NowPlayingEntry

    var body: some View {
        let s = entry.snapshot
        let playing = s.isPlaying(at: entry.date)
        Button(intent: TogglePlaybackIntent()) {
            ZStack {
                AccessoryWidgetBackground()
                if s.hasSong && !s.hidden && s.durationMs > 0 {
                    Circle()
                        .trim(from: 0, to: s.progress(at: entry.date))
                        .stroke(style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                        .padding(3)
                        .widgetAccentable()
                }
                Image(systemName: playing ? "pause.fill" : "play.fill")
                    .font(.system(size: 20, weight: .bold))
            }
        }
        .buttonStyle(.plain)
        .accessibilityLabel(playing ? "Pause" : "Play")
    }
}

struct LockInlineView: View {
    let entry: NowPlayingEntry

    var body: some View {
        let s = entry.snapshot
        let lines = Lines(s)
        if s.hasSong && !s.hidden {
            Label("\(lines.title) · \(lines.subtitle)", systemImage: s.isPlaying(at: entry.date) ? "waveform" : "pause.fill")
        } else {
            Label(lines.title, systemImage: "opticaldisc")
        }
    }
}
