import PlatterKit
import SwiftUI

extension Item {
    var subtitle: String {
        switch self {
        case .artist: return "Artist"
        case .album(let a): return [a.artist, a.year.map(String.init)].compactMap { $0 }.joined(separator: " · ")
        case .track(let t): return t.artist
        case .playlist(let p): return p.count.map { "\($0) songs" } ?? "Playlist"
        }
    }

    var route: Route? {
        switch self {
        case .artist(let a): return .artist(a.id)
        case .album(let a): return .album(a.id)
        case .playlist(let p): return .playlist(p)
        case .track: return nil
        }
    }
}

/// A cover with its title under it. Focus lifts the cover and gives it a
/// brass edge; the words stay put.
struct CoverCard: View {
    @EnvironmentObject var model: AppModel
    let item: Item
    var size: CGFloat = 280
    var action: (() -> Void)?

    var body: some View {
        Button {
            if let action { action(); return }
            if let route = item.route {
                model.push(route)
            } else if case .track(let t) = item {
                model.play([t])
            }
        } label: {
            CoverLabel(item: item, size: size)
        }
        .buttonStyle(BareButtonStyle())
    }

    struct CoverLabel: View {
        @EnvironmentObject var model: AppModel
        @Environment(\.isFocused) private var focused
        let item: Item
        let size: CGFloat

        var round: Bool { if case .artist = item { return true }; return false }

        var body: some View {
            VStack(alignment: round ? .center : .leading, spacing: 18) {
                ArtView(art: model.source?.art(item.thumb, size: Int(size * 2)) ?? .none(""), round: round)
                    .frame(width: size, height: size)
                    .overlay {
                        Group {
                            if round { Circle().strokeBorder(Studio.brass, lineWidth: 4) }
                            else { RoundedRectangle(cornerRadius: Studio.coverRadius, style: .continuous).strokeBorder(Studio.brass, lineWidth: 4) }
                        }
                        .opacity(focused ? 1 : 0)
                    }
                    .scaleEffect(focused ? 1.08 : 1)
                    .shadow(color: .black.opacity(focused ? 0.55 : 0.25), radius: focused ? 30 : 10, y: focused ? 18 : 6)
                VStack(alignment: round ? .center : .leading, spacing: 4) {
                    Text(item.title).font(Typeface.medium(26)).lineLimit(1)
                        .foregroundStyle(focused ? Studio.ink : Studio.secondary)
                    if !round {
                        Text(item.subtitle).font(Typeface.body(22)).foregroundStyle(Studio.muted).lineLimit(1)
                    }
                }
                .frame(width: size, alignment: round ? .center : .leading)
                .offset(y: focused ? 14 : 0)
            }
            .animation(.easeOut(duration: 0.18), value: focused)
        }
    }
}

/// A titled row of covers that scrolls sideways.
struct ShelfRow: View {
    let title: String
    let items: [Item]
    var size: CGFloat = 280

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(Typeface.display(40)).padding(.horizontal, Studio.edge)
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(alignment: .top, spacing: 52) {
                    ForEach(items) { CoverCard(item: $0, size: size) }
                }
                .padding(.horizontal, Studio.edge)
                .padding(.vertical, 36)
            }
            .scrollClipDisabled()
        }
        .focusSection()
    }
}

/// One song in a list: number, title (and who sings it when that isn't
/// the album's artist), length. The playing song is marked in brass.
struct TrackRow: View {
    @EnvironmentObject var player: Player
    let track: Track
    var number: Int?
    var showArtist = false
    var showCover = false
    let action: () -> Void

    var playing: Bool { player.current?.id == track.id }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 28) {
                if showCover {
                    CoverThumb(thumb: track.thumb)
                } else {
                    Group {
                        if playing {
                            Image(systemName: player.isPlaying ? "speaker.wave.2.fill" : "speaker.fill")
                                .font(.system(size: 22)).foregroundStyle(Studio.brass)
                        } else {
                            Text(number.map(String.init) ?? "").font(Typeface.figures(26)).foregroundStyle(Studio.muted)
                        }
                    }
                    .frame(width: 44, alignment: .trailing)
                }
                VStack(alignment: .leading, spacing: 4) {
                    Text(track.title).font(Typeface.medium(29)).lineLimit(1)
                        .foregroundStyle(playing ? Studio.brass : Studio.ink)
                    if showArtist || track.artist != track.albumArtist {
                        Text(track.artist).font(Typeface.body(23)).foregroundStyle(Studio.muted).lineLimit(1)
                    }
                }
                Spacer(minLength: 20)
                Text(formatTime(track.durationMs)).font(Typeface.figures(24)).foregroundStyle(Studio.muted)
            }
        }
        .buttonStyle(RowButtonStyle())
    }

    struct CoverThumb: View {
        @EnvironmentObject var model: AppModel
        let thumb: String?
        var body: some View {
            ArtView(art: model.source?.art(thumb, size: 140) ?? .none("")).frame(width: 64, height: 64)
        }
    }
}

/// Loading, failed with a way to try again, or the content.
struct Loadable<T, Content: View>: View {
    let state: LoadState<T>
    let retry: () -> Void
    @ViewBuilder let content: (T) -> Content

    var body: some View {
        switch state {
        case .loading:
            ProgressView().tint(Studio.muted).frame(maxWidth: .infinity, minHeight: 400)
        case .failed(let message):
            VStack(spacing: 28) {
                Text(message).font(Typeface.body(30)).foregroundStyle(Studio.secondary)
                Button("Try again", action: retry).buttonStyle(PillButtonStyle(primary: true))
            }
            .frame(maxWidth: .infinity, minHeight: 400)
        case .loaded(let value):
            content(value)
        }
    }
}

enum LoadState<T> {
    case loading
    case failed(String)
    case loaded(T)

    static func from(_ error: Error) -> LoadState<T> {
        .failed((error as? PlatterError)?.message ?? "Something went wrong. Try again.")
    }
}

/// What's playing, at the top of Home: select it for Now Playing.
struct NowPlayingCard: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var player: Player

    var body: some View {
        if let t = player.current {
            Button { model.showNowPlaying = true } label: {
                HStack(spacing: 36) {
                    ArtView(art: model.source?.art(t.thumb, size: 300) ?? .none("")).frame(width: 132, height: 132)
                    VStack(alignment: .leading, spacing: 8) {
                        Text(player.isPlaying ? "Now playing" : "Paused").font(Typeface.medium(22)).foregroundStyle(Studio.brass)
                        Text(t.title).font(Typeface.display(40)).lineLimit(1)
                        Text(t.artist).font(Typeface.body(26)).foregroundStyle(Studio.secondary).lineLimit(1)
                    }
                    Spacer()
                }
                .padding(24)
                .frame(maxWidth: 1100, alignment: .leading)
            }
            .buttonStyle(RowButtonStyle())
            .padding(.horizontal, Studio.edge - 28)
        }
    }
}

extension AppModel {
    func push(_ route: Route) {
        switch tab {
        case .home: homePath.append(route)
        case .library: libraryPath.append(route)
        case .search: searchPath.append(route)
        case .settings: break
        }
    }
}
