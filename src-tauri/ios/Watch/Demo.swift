// Made-up songs for pictures of the app (simulator screenshots in CI), so
// no real library ever shows up in them. Launch with
// `-PlatterDemo playing|paused|queue|library|watchSongs|empty|away|signedOut`.

import SwiftUI

struct Demo {
    enum Screen: String {
        case playing, paused, queue, library, watchSongs, empty, away, signedOut
    }

    let screen: Screen

    static func fromLaunch() -> Demo? {
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: "-PlatterDemo") else { return nil }
        let name = i + 1 < args.count ? args[i + 1] : "playing"
        return Demo(screen: Screen(rawValue: name) ?? .playing)
    }

    @MainActor
    func fill(_ model: WatchModel) {
        let now = Date().timeIntervalSince1970
        var s = WatchState(
            version: 1, hasSong: true, hidden: false, title: "Slow Harbour", artist: "The Low Tides",
            album: "Night Ferry", explicit: false, playing: screen != .paused, liked: true,
            positionMs: 74_000, durationMs: 212_000, at: now, coverKey: "demo", signedOut: false
        )
        switch screen {
        case .empty: s = .nothing
        case .signedOut: s = .nothing; s.signedOut = true
        case .away: s.playing = false
        default: break
        }
        model.state = s
        model.reachable = screen != .away
        model.cover = s.hasSong ? DemoCover.image() : nil
        model.queue = .ready([
            Row(title: "Lantern Street", subtitle: "The Low Tides", key: "q1"),
            Row(title: "Paper Moons", subtitle: "The Low Tides", key: "q2"),
            Row(title: "Coastline", subtitle: "Ada Wren", key: "q3"),
            Row(title: "Last Bus Home", subtitle: "The Low Tides", key: "q4"),
        ])
        if screen == .watchSongs {
            let song = { (id: String) in
                KeptSong(id: id, title: id, artist: "The Low Tides", album: "Night Ferry", durationMs: 200_000,
                         coverKey: nil, liked: false, ext: "m4a", size: 6_000_000)
            }
            model.kept = KeptPlan(rev: 1, items: [
                KeptItem(kind: "playlist", id: "p1", title: "Long drive", songs: ["a", "b", "c"], total: 3,
                         waiting: 0, unplayable: 0, noRoom: 0, coverKey: nil),
                KeptItem(kind: "liked", id: "", title: "Liked songs", songs: ["a", "d"], total: 2,
                         waiting: 0, unplayable: 0, noRoom: 0, coverKey: nil),
            ], songs: ["a", "b", "c", "d"].map(song), covers: [:])
        }
        model.library = .ready([
            RowSection(title: nil, rows: [
                Row(title: "Shuffle my library", subtitle: nil, key: "1.0"),
                Row(title: "Liked songs", subtitle: nil, key: "1.1", keep: true),
            ]),
            RowSection(title: "Jump back in", rows: [
                Row(title: "Night Ferry", subtitle: "The Low Tides", key: "1.2", keep: true),
                Row(title: "Sunday Records", subtitle: "Playlist", key: "1.3", keep: true),
            ]),
            RowSection(title: "Playlists", rows: [
                Row(title: "Long drive", subtitle: "48 songs", key: "1.4", keep: true),
                Row(title: "Kitchen", subtitle: "22 songs", key: "1.5", keep: true),
            ]),
        ])
    }
}

/// A plain made-up sleeve: a print, not a photo.
enum DemoCover {
    @MainActor
    static func image() -> UIImage? {
        let view = ZStack {
            Color(hex: 0x2F4038)
            Circle()
                .stroke(Color(hex: 0xCDAE6E), lineWidth: 14)
                .frame(width: 120, height: 120)
                .offset(x: 34, y: -26)
            VStack(alignment: .leading, spacing: 2) {
                Spacer()
                Text("NIGHT FERRY")
                    .font(.system(size: 22, weight: .heavy))
                    .foregroundStyle(Color(hex: 0xF2EDE4))
                Text("the low tides")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Color(hex: 0xF2EDE4).opacity(0.8))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(16)
        }
        .frame(width: 200, height: 200)
        let renderer = ImageRenderer(content: view)
        renderer.scale = 1
        return renderer.uiImage
    }
}
