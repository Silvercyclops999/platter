import PlatterKit
import SwiftUI

/// Search: the TV's keyboard, or hold the remote's Siri button and say it.
struct SearchView: View {
    @EnvironmentObject var model: AppModel
    @State private var state: LoadState<SearchResults> = .loaded(SearchResults())

    var body: some View {
        ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 40) {
                Loadable(state: state, retry: { Task { await run(model.searchText) } }) { r in
                    if r.isEmpty {
                        Text(model.searchText.isEmpty ? "Artists, albums and songs from your library." : "Nothing called \u{201C}\(model.searchText)\u{201D} in your library.")
                            .font(Typeface.body(30)).foregroundStyle(Studio.secondary)
                            .padding(.horizontal, Studio.edge)
                    } else {
                        Results(r: r)
                    }
                }
            }
            .padding(.vertical, 30)
        }
        .searchable(text: $model.searchText, prompt: "Artists, albums, songs")
        .task(id: model.searchText) {
            let q = model.searchText
            try? await Task.sleep(for: .milliseconds(350))
            guard !Task.isCancelled else { return }
            await run(q)
        }
    }

    func run(_ q: String) async {
        guard let source = model.source else { return }
        do {
            let r = try await source.search(q)
            if q == model.searchText { state = .loaded(r) }
        } catch is CancellationError {
        } catch {
            state = .from(error)
        }
    }

    struct Results: View {
        @EnvironmentObject var model: AppModel
        let r: SearchResults

        var body: some View {
            VStack(alignment: .leading, spacing: 40) {
                if !r.artists.isEmpty { ShelfRow(title: "Artists", items: r.artists.map(Item.artist), size: 240) }
                if !r.albums.isEmpty { ShelfRow(title: "Albums", items: r.albums.map(Item.album), size: 240) }
                if !r.tracks.isEmpty {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Songs").font(Typeface.display(40))
                        ForEach(r.tracks) { t in
                            TrackRow(track: t, showArtist: true, showCover: true) { Task { await playSong(t) } }
                        }
                    }
                    .padding(.horizontal, Studio.edge - 28)
                    .frame(maxWidth: 1400, alignment: .leading)
                    .focusSection()
                }
            }
        }

        /// A song from search plays with the rest of its album after it.
        func playSong(_ t: Track) async {
            if let albumID = t.albumID, let d = try? await model.source?.album(albumID),
               let i = d.tracks.firstIndex(where: { $0.id == t.id }) {
                model.play(d.tracks, from: i)
            } else {
                model.play([t])
            }
        }
    }
}
