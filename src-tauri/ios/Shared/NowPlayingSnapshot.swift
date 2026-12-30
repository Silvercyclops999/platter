// What's playing, as the app leaves it for the widgets in the folder they
// share. The app's Rust side writes it (src-tauri/src/platform/widgets.rs);
// keep the two in step.

import Foundation

enum PlatterShared {
    static let appGroup = "group.com.silvercyclops999.platter"
    static let snapshotFile = "now.json"
    static let widgetKind = "PlatterNowPlaying"
    static let playPauseControlKind = "com.silvercyclops999.platter.control.play-pause"
    static let nextControlKind = "com.silvercyclops999.platter.control.next"

    static var folder: URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: appGroup)
    }
}

/// A widget button. The numbers are the app's (`command_for` in widgets.rs).
enum PlatterCommand: UInt8 {
    case toggle = 1
    case next = 2
    case previous = 3
    case play = 4
    case pause = 5
}

struct NowPlayingSnapshot: Codable, Equatable {
    var version: Int
    /// There is a song to show: playing now, or the last one played.
    var hasSong: Bool
    /// The song is kept off the widgets by the setting; only the buttons show.
    var hidden: Bool
    var title: String
    var artist: String
    var album: String
    var explicit: Bool
    var playing: Bool
    var positionMs: Double
    var durationMs: Double
    /// Seconds since 1970 when `positionMs` was true.
    var at: Double
    /// A file in the shared folder.
    var cover: String?

    static func load() -> NowPlayingSnapshot? {
        guard let url = PlatterShared.folder?.appendingPathComponent(PlatterShared.snapshotFile),
              let data = try? Data(contentsOf: url) else { return nil }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try? decoder.decode(NowPlayingSnapshot.self, from: data)
    }

    var coverURL: URL? {
        guard let cover, !hidden else { return nil }
        return PlatterShared.folder?.appendingPathComponent(cover)
    }

    /// When the song started, counting from where it was at `at`.
    var startDate: Date { Date(timeIntervalSince1970: at - positionMs / 1000) }
    var endDate: Date { startDate.addingTimeInterval(durationMs / 1000) }

    /// Playing, unless the song should have ended a while ago: the app
    /// stopped without saying so, and the widget shouldn't claim it plays.
    func isPlaying(at date: Date) -> Bool {
        guard playing else { return false }
        guard durationMs > 0 else { return true }
        return date < endDate.addingTimeInterval(30)
    }

    /// How far into the song, from 0 to 1, at `date`.
    func progress(at date: Date) -> Double {
        guard durationMs > 0 else { return 0 }
        let elapsed = isPlaying(at: date) ? date.timeIntervalSince(startDate) * 1000 : positionMs
        return min(max(elapsed / durationMs, 0), 1)
    }

    static let sample = NowPlayingSnapshot(
        version: 1, hasSong: true, hidden: false, title: "Song title", artist: "Artist", album: "Album",
        explicit: false, playing: true, positionMs: 60_000, durationMs: 200_000,
        at: Date().timeIntervalSince1970, cover: nil
    )

    static let empty = NowPlayingSnapshot(
        version: 1, hasSong: false, hidden: false, title: "", artist: "", album: "",
        explicit: false, playing: false, positionMs: 0, durationMs: 0, at: 0, cover: nil
    )
}
