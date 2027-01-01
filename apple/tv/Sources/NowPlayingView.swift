import PlatterKit
import SwiftUI

/// Now Playing, full screen: the record turning out of its sleeve on the
/// left, the lyrics on the right with the sung line lit. Left and right on
/// the remote change song, down shows what's next, Back closes it.
struct NowPlayingView: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var player: Player
    @EnvironmentObject var settings: TVSettings
    @Environment(\.dismiss) private var dismiss

    @State private var lyrics: LyricsAnswer?
    @State private var showQueue = false
    @FocusState private var focused: Bool

    var showsLyrics: Bool {
        guard settings.lyricsOn, case .found = lyrics else { return false }
        return true
    }

    var body: some View {
        ZStack {
            Studio.base.ignoresSafeArea()
            if let t = player.current {
                HStack(alignment: .center, spacing: 100) {
                    Deck(track: t, large: !showsLyrics)
                        .frame(width: showsLyrics ? 720 : 980)
                    if showsLyrics, case .found(let l) = lyrics {
                        LyricsPane(lyrics: l, positionMs: player.positionMs, durationMs: t.durationMs)
                            .transition(.opacity)
                    }
                }
                .padding(.horizontal, Studio.edge + 20)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .animation(.easeInOut(duration: 0.35), value: showsLyrics)
                .overlay(alignment: .topTrailing) { Status(lyrics: lyrics).padding(Studio.edge) }
                .overlay(alignment: .bottom) {
                    if let note = player.note {
                        Text(note).font(Typeface.body(24)).foregroundStyle(Studio.secondary)
                            .padding(.horizontal, 28).padding(.vertical, 14)
                            .background(Capsule().fill(Studio.raised2))
                            .padding(.bottom, 50)
                            .task(id: note) {
                                try? await Task.sleep(for: .seconds(6))
                                player.note = nil
                            }
                    }
                }
            } else {
                Text("Nothing playing").font(Typeface.display(56)).foregroundStyle(Studio.secondary)
            }
        }
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onAppear { focused = true }
        .onMoveCommand { dir in
            switch dir {
            case .left: player.previous()
            case .right: player.next()
            case .down: if !player.upNext.isEmpty { showQueue = true }
            default: break
            }
        }
        .onPlayPauseCommand { player.toggle() }
        .onExitCommand { dismiss() }
        .sheet(isPresented: $showQueue) { QueueView() }
        .task(id: "\(player.current?.id ?? "")|\(settings.lyricsOnline)") { await findLyrics() }
    }

    /// Asks once per song; if a source couldn't be asked, tries again in a
    /// little while (three times), and never takes that as "no lyrics".
    func findLyrics() async {
        lyrics = nil
        guard let t = player.current, let source = model.source else { return }
        for wait in [0, 15, 30, 60] {
            if wait > 0 { try? await Task.sleep(for: .seconds(wait)) }
            if Task.isCancelled { return }
            let answer = await source.lyrics(t, online: settings.lyricsOnline)
            if Task.isCancelled { return }
            lyrics = answer
            if answer != .unavailable { return }
        }
    }

    /// The small line top right when there are no lyrics to show.
    struct Status: View {
        @EnvironmentObject var settings: TVSettings
        let lyrics: LyricsAnswer?

        var body: some View {
            Group {
                if !settings.lyricsOn {
                    EmptyView()
                } else if lyrics == nil {
                    Text("Finding lyrics")
                } else if lyrics == .unavailable {
                    Text("Couldn't get lyrics. Trying again.")
                } else if lyrics == LyricsAnswer.none {
                    Text("No lyrics for this song")
                }
            }
            .font(Typeface.body(22))
            .foregroundStyle(Studio.muted)
        }
    }
}

/// The record, the song and the progress line.
struct Deck: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var player: Player
    let track: Track
    let large: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SleeveArt(art: model.source?.art(track.thumb, size: 1000) ?? .none(""), out: player.isPlaying ? 0.34 : 0.12, spinning: player.isPlaying)
                .frame(height: large ? 560 : 470)
                .animation(.spring(response: 0.6, dampingFraction: 0.85), value: player.isPlaying)
            Text(track.title).font(Typeface.display(large ? 64 : 54)).lineLimit(2).minimumScaleFactor(0.6)
                .padding(.top, 48)
            Text(track.artist).font(Typeface.medium(32)).foregroundStyle(Studio.secondary).lineLimit(1)
                .padding(.top, 6)
            Text(track.album).font(Typeface.body(26)).foregroundStyle(Studio.muted).lineLimit(1)
                .padding(.top, 4)
            ProgressLine(positionMs: player.positionMs, durationMs: track.durationMs)
                .padding(.top, 36)
            HStack(spacing: 34) {
                Image(systemName: "backward.fill")
                Image(systemName: player.isPlaying ? "pause.fill" : "play.fill").font(.system(size: 34))
                Image(systemName: "forward.fill")
                Spacer()
                if !player.upNext.isEmpty {
                    Text("Next: \(player.upNext[0].title)").font(Typeface.body(22)).lineLimit(1)
                }
            }
            .font(.system(size: 26))
            .foregroundStyle(Studio.muted)
            .padding(.top, 26)
        }
    }
}

struct ProgressLine: View {
    let positionMs: Int
    let durationMs: Int

    var body: some View {
        VStack(spacing: 12) {
            GeometryReader { g in
                let f = durationMs > 0 ? min(1, Double(positionMs) / Double(durationMs)) : 0
                ZStack(alignment: .leading) {
                    Capsule().fill(Studio.border)
                    Capsule().fill(Studio.ink).frame(width: g.size.width * f)
                }
            }
            .frame(height: 6)
            HStack {
                Text(formatTime(positionMs))
                Spacer()
                Text("-" + formatTime(max(0, durationMs - positionMs)))
            }
            .font(Typeface.figures(22))
            .foregroundStyle(Studio.muted)
        }
    }
}

/// Lyrics that follow the song. Timed lyrics light the sung line and keep
/// it a little above the middle; plain lyrics scroll along with the song.
struct LyricsPane: View {
    let lyrics: Lyrics
    let positionMs: Int
    let durationMs: Int

    var current: Int? {
        if lyrics.timed { return lyrics.current(at: positionMs + 250) }
        guard durationMs > 0, !lyrics.lines.isEmpty else { return nil }
        return min(lyrics.lines.count - 1, Int(Double(positionMs) / Double(durationMs) * Double(lyrics.lines.count)))
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView(.vertical, showsIndicators: false) {
                VStack(alignment: .leading, spacing: lyrics.timed ? 30 : 16) {
                    Color.clear.frame(height: 360)
                    ForEach(lyrics.lines) { line in
                        LineView(line: line, state: state(line.id), timed: lyrics.timed)
                            .id(line.id)
                    }
                    Color.clear.frame(height: 480)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollDisabled(true)
            .mask(LinearGradient(stops: [
                .init(color: .clear, location: 0), .init(color: .black, location: 0.14),
                .init(color: .black, location: 0.82), .init(color: .clear, location: 1),
            ], startPoint: .top, endPoint: .bottom))
            .onChange(of: current) { _, line in
                guard let line else { return }
                withAnimation(.easeInOut(duration: 0.45)) { proxy.scrollTo(line, anchor: UnitPoint(x: 0, y: 0.4)) }
            }
            .onAppear {
                if let c = current { proxy.scrollTo(c, anchor: UnitPoint(x: 0, y: 0.4)) }
            }
        }
    }

    enum LineState { case sung, now, ahead }

    func state(_ id: Int) -> LineState {
        guard let c = current else { return .ahead }
        if !lyrics.timed { return .ahead }
        return id < c ? .sung : (id == c ? .now : .ahead)
    }

    struct LineView: View {
        let line: LyricLine
        let state: LineState
        let timed: Bool

        var body: some View {
            if line.text.isEmpty {
                Color.clear.frame(height: timed ? 10 : 18)
            } else {
                Text(line.text)
                    .font(timed ? Typeface.strong(46) : Typeface.medium(34))
                    .foregroundStyle(colour)
                    .lineSpacing(6)
                    .fixedSize(horizontal: false, vertical: true)
                    .scaleEffect(state == .now ? 1 : 0.97, anchor: .leading)
                    .animation(.easeOut(duration: 0.3), value: state)
            }
        }

        var colour: Color {
            switch state {
            case .now: return Studio.ink
            case .sung: return Studio.ink.opacity(0.38)
            case .ahead: return timed ? Studio.ink.opacity(0.5) : Studio.secondary
            }
        }
    }
}

struct QueueView: View {
    @EnvironmentObject var player: Player
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            Text("Up next").font(Typeface.display(48)).padding(.horizontal, 28)
            ScrollView(.vertical) {
                LazyVStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(player.upNext.enumerated()), id: \.offset) { i, t in
                        TrackRow(track: t, showArtist: true, showCover: true) {
                            player.jump(to: player.index + 1 + i)
                            dismiss()
                        }
                    }
                }
            }
        }
        .padding(60)
        .frame(width: 1200, height: 860)
        .background(Studio.raised)
    }
}
