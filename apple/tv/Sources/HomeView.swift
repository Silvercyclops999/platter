import PlatterKit
import SwiftUI

struct HomeView: View {
    @EnvironmentObject var model: AppModel
    @State private var state: LoadState<([Shelf], [Playlist])> = .loading

    var body: some View {
        ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 40) {
                NowPlayingCard()
                Loadable(state: state, retry: { Task { await load() } }) { value in
                    let (shelves, playlists) = value
                    VStack(alignment: .leading, spacing: 40) {
                        ForEach(shelves) { ShelfRow(title: $0.title, items: $0.items) }
                        if !playlists.isEmpty {
                            ShelfRow(title: "Your playlists", items: playlists.map(Item.playlist))
                        }
                        if shelves.isEmpty && playlists.isEmpty {
                            Text("Play something from Library and it shows up here.")
                                .font(Typeface.body(30)).foregroundStyle(Studio.secondary)
                                .padding(.horizontal, Studio.edge)
                        }
                    }
                }
            }
            .padding(.vertical, 40)
        }
        .task { if case .loading = state { await load() } }
    }

    func load() async {
        guard let source = model.source else { return }
        state = .loading
        do {
            async let s = source.shelves()
            async let p = source.playlists()
            state = .loaded((try await s, (try? await p) ?? []))
        } catch {
            state = .from(error)
        }
    }
}

struct LibraryView: View {
    enum Part: String, CaseIterable { case albums = "Albums", artists = "Artists", playlists = "Playlists" }

    @EnvironmentObject var model: AppModel
    @State private var part: Part = .albums
    @State private var albums: LoadState<[Album]> = .loading
    @State private var artists: LoadState<[Artist]> = .loading
    @State private var playlists: LoadState<[Playlist]> = .loading

    let columns = [GridItem(.adaptive(minimum: 280, maximum: 300), spacing: 52, alignment: .top)]

    var body: some View {
        ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 32) {
                Picker("Show", selection: $part) {
                    ForEach(Part.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .frame(maxWidth: 900)
                .padding(.horizontal, Studio.edge)

                Group {
                    switch part {
                    case .albums:
                        Loadable(state: albums, retry: { Task { await load(.albums) } }) { list in grid(list.map(Item.album)) }
                    case .artists:
                        Loadable(state: artists, retry: { Task { await load(.artists) } }) { list in grid(list.map(Item.artist)) }
                    case .playlists:
                        Loadable(state: playlists, retry: { Task { await load(.playlists) } }) { list in grid(list.map(Item.playlist)) }
                    }
                }
            }
            .padding(.vertical, 40)
        }
        .task(id: part) { await load(part) }
    }

    func grid(_ items: [Item]) -> some View {
        LazyVGrid(columns: columns, alignment: .leading, spacing: 64) {
            ForEach(items) { CoverCard(item: $0) }
        }
        .padding(.horizontal, Studio.edge)
        .padding(.vertical, 24)
    }

    func load(_ p: Part) async {
        guard let source = model.source else { return }
        do {
            switch p {
            case .albums:
                if case .loaded = albums { return }
                albums = .loading
                albums = .loaded(try await source.albums())
            case .artists:
                if case .loaded = artists { return }
                artists = .loading
                artists = .loaded(try await source.artists())
            case .playlists:
                if case .loaded = playlists { return }
                playlists = .loading
                playlists = .loaded(try await source.playlists())
            }
        } catch {
            switch p {
            case .albums: albums = .from(error)
            case .artists: artists = .from(error)
            case .playlists: playlists = .from(error)
            }
        }
    }
}
