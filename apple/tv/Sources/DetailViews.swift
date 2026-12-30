import PlatterKit
import SwiftUI

/// An album, laid out like the desktop's: the sleeve with the record out
/// on the left, the songs on the right.
struct AlbumView: View {
    @EnvironmentObject var model: AppModel
    let id: String
    @State private var state: LoadState<AlbumDetail> = .loading

    var body: some View {
        Loadable(state: state, retry: { Task { await load() } }) { d in
            HStack(alignment: .top, spacing: 90) {
                VStack(alignment: .leading, spacing: 0) {
                    SleeveArt(art: model.source?.art(d.album.thumb, size: 900) ?? .none(""), out: 0.14)
                        .frame(height: 480)
                    Text(d.album.title).font(Typeface.display(60)).lineLimit(2).minimumScaleFactor(0.7)
                        .padding(.top, 40)
                    Button {
                        if let a = d.album.artistID { model.push(.artist(a)) }
                    } label: {
                        Text(d.album.artist).font(Typeface.medium(32))
                    }
                    .buttonStyle(LinkStyle())
                    .padding(.top, 6)
                    Text(meta(d)).font(Typeface.body(24)).foregroundStyle(Studio.muted).padding(.top, 10)
                    HStack(spacing: 24) {
                        Button { model.play(d.tracks) } label: { Label("Play", systemImage: "play.fill") }
                            .buttonStyle(PillButtonStyle(primary: true))
                        Button { model.play(d.tracks, shuffled: true) } label: { Label("Shuffle", systemImage: "shuffle") }
                            .buttonStyle(PillButtonStyle())
                    }
                    .padding(.top, 36)
                }
                .frame(width: 560)
                .focusSection()

                ScrollView(.vertical) {
                    LazyVStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(d.tracks.enumerated()), id: \.element.id) { i, t in
                            TrackRow(track: t, number: t.number ?? i + 1) { model.play(d.tracks, from: i) }
                        }
                    }
                    .padding(.vertical, 20)
                }
                .focusSection()
            }
            .padding(.horizontal, Studio.edge)
            .padding(.top, 40)
        }
        .task { if case .loading = state { await load() } }
    }

    func meta(_ d: AlbumDetail) -> String {
        var parts: [String] = []
        if let y = d.album.year { parts.append(String(y)) }
        parts.append("\(d.tracks.count) \(d.tracks.count == 1 ? "song" : "songs")")
        parts.append(formatLength(d.durationMs))
        return parts.joined(separator: " · ")
    }

    func load() async {
        guard let source = model.source else { return }
        state = .loading
        do { state = .loaded(try await source.album(id)) } catch { state = .from(error) }
    }
}

struct ArtistView: View {
    @EnvironmentObject var model: AppModel
    let id: String
    @State private var state: LoadState<ArtistDetail> = .loading

    var body: some View {
        Loadable(state: state, retry: { Task { await load() } }) { d in
            ScrollView(.vertical) {
                VStack(alignment: .leading, spacing: 44) {
                    HStack(alignment: .center, spacing: 60) {
                        ArtView(art: model.source?.art(d.artist.thumb, size: 600) ?? .none(""), round: true)
                            .frame(width: 300, height: 300)
                        VStack(alignment: .leading, spacing: 28) {
                            Text(d.artist.title).font(Typeface.display(76)).lineLimit(2).minimumScaleFactor(0.6)
                            HStack(spacing: 24) {
                                Button { model.play(d.popular) } label: { Label("Play", systemImage: "play.fill") }
                                    .buttonStyle(PillButtonStyle(primary: true))
                                    .disabled(d.popular.isEmpty)
                                Button { Task { await shuffleAll(d) } } label: { Label("Shuffle", systemImage: "shuffle") }
                                    .buttonStyle(PillButtonStyle())
                            }
                        }
                    }
                    .padding(.horizontal, Studio.edge)
                    .focusSection()

                    if !d.popular.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Popular").font(Typeface.display(40))
                            ForEach(Array(d.popular.prefix(5).enumerated()), id: \.element.id) { i, t in
                                TrackRow(track: t, number: i + 1, showCover: true) { model.play(d.popular, from: i) }
                            }
                        }
                        .frame(maxWidth: 1300, alignment: .leading)
                        .padding(.horizontal, Studio.edge - 28)
                        .focusSection()
                    }
                    if !d.albums.isEmpty {
                        ShelfRow(title: "Albums", items: d.albums.map(Item.album))
                    }
                }
                .padding(.vertical, 40)
            }
        }
        .task { if case .loading = state { await load() } }
    }

    func shuffleAll(_ d: ArtistDetail) async {
        let all = (try? await model.source?.artistTracks(d.artist.id)) ?? d.popular
        model.play(all, shuffled: true)
    }

    func load() async {
        guard let source = model.source else { return }
        state = .loading
        do { state = .loaded(try await source.artist(id)) } catch { state = .from(error) }
    }
}

struct PlaylistView: View {
    @EnvironmentObject var model: AppModel
    let playlist: Playlist
    @State private var state: LoadState<[Track]> = .loading

    var body: some View {
        Loadable(state: state, retry: { Task { await load() } }) { tracks in
            HStack(alignment: .top, spacing: 90) {
                VStack(alignment: .leading, spacing: 0) {
                    ArtView(art: model.source?.art(playlist.thumb, size: 900) ?? .none(""))
                        .frame(width: 480, height: 480)
                    Text(playlist.title).font(Typeface.display(60)).lineLimit(2).minimumScaleFactor(0.7).padding(.top, 40)
                    Text("\(tracks.count) songs · \(formatLength(tracks.reduce(0) { $0 + $1.durationMs }))")
                        .font(Typeface.body(24)).foregroundStyle(Studio.muted).padding(.top, 10)
                    HStack(spacing: 24) {
                        Button { model.play(tracks) } label: { Label("Play", systemImage: "play.fill") }
                            .buttonStyle(PillButtonStyle(primary: true))
                        Button { model.play(tracks, shuffled: true) } label: { Label("Shuffle", systemImage: "shuffle") }
                            .buttonStyle(PillButtonStyle())
                    }
                    .padding(.top, 36)
                }
                .frame(width: 560)
                .focusSection()

                ScrollView(.vertical) {
                    LazyVStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(tracks.enumerated()), id: \.offset) { i, t in
                            TrackRow(track: t, showArtist: true, showCover: true) { model.play(tracks, from: i) }
                        }
                    }
                    .padding(.vertical, 20)
                }
                .focusSection()
            }
            .padding(.horizontal, Studio.edge)
            .padding(.top, 40)
        }
        .task { if case .loading = state { await load() } }
    }

    func load() async {
        guard let source = model.source else { return }
        state = .loading
        do { state = .loaded(try await source.playlist(playlist.id)) } catch { state = .from(error) }
    }
}

/// Text that turns brass when focused (the artist under an album title).
struct LinkStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View { LinkBody(configuration: configuration) }

    struct LinkBody: View {
        let configuration: ButtonStyle.Configuration
        @Environment(\.isFocused) private var focused
        var body: some View {
            configuration.label
                .foregroundStyle(focused ? Studio.brass : Studio.secondary)
                .underline(focused, color: Studio.brass)
                .scaleEffect(focused ? 1.04 : 1, anchor: .leading)
                .animation(.easeOut(duration: 0.14), value: focused)
        }
    }
}
