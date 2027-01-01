// Songs kept on the watch: the files the iPhone sent and the plan that says
// what they are (src-tauri/src/platform/apple_watch_keep.rs makes it). A
// file no kept item names is deleted. Field names follow that file.

import Foundation
import UIKit
import WatchConnectivity

struct KeptItem: Codable, Identifiable, Equatable {
    var kind: String
    var id: String
    var title: String
    /// The item's songs that come to the watch, in order.
    var songs: [String]
    var total: Int
    var waiting: Int
    var unplayable: Int
    var noRoom: Int
    var coverKey: String?

    var key: String { kind + ":" + id }
}

struct KeptSong: Codable, Identifiable, Equatable {
    var id: String
    var title: String
    var artist: String
    var album: String
    var durationMs: Double
    var coverKey: String?
    var liked: Bool?
    var ext: String
    var size: Int
}

struct KeptPlan: Codable, Equatable {
    var rev: Int
    var items: [KeptItem]
    var songs: [KeptSong]
    var covers: [String: String]

    static let empty = KeptPlan(rev: 0, items: [], songs: [], covers: [:])
}

/// The files on the watch. File work happens under a lock, because the
/// session hands over files on its own queue and they must be moved before
/// it returns.
final class SongShelf: @unchecked Sendable {
    static let shared = SongShelf()

    private let lock = NSLock()
    private let dir: URL
    private let planURL: URL
    private var plan: KeptPlan

    private init() {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        dir = base.appendingPathComponent("Songs", isDirectory: true)
        planURL = base.appendingPathComponent("kept.json")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        plan = (try? Data(contentsOf: planURL)).flatMap { try? JSONDecoder().decode(KeptPlan.self, from: $0) } ?? .empty
    }

    var current: KeptPlan {
        lock.lock(); defer { lock.unlock() }
        return plan
    }

    /// A file from the phone: a song or a new plan. True when it changed
    /// what the watch holds.
    func take(_ file: WCSessionFile) -> Bool {
        let meta = file.metadata ?? [:]
        lock.lock(); defer { lock.unlock() }
        switch meta["kind"] as? String {
        case "manifest":
            guard let data = try? Data(contentsOf: file.fileURL),
                  let next = try? JSONDecoder().decode(KeptPlan.self, from: data),
                  next.rev >= plan.rev else { return false }
            try? data.write(to: planURL, options: .atomic)
            plan = next
            pruneLocked()
            return true
        case "song":
            guard let id = meta["id"] as? String else { return false }
            let ext = (meta["ext"] as? String) ?? file.fileURL.pathExtension
            let to = songURL(id: id, ext: ext)
            try? FileManager.default.removeItem(at: to)
            do {
                try FileManager.default.moveItem(at: file.fileURL, to: to)
            } catch {
                return false
            }
            return true
        default:
            return false
        }
    }

    /// The ids of the songs here.
    func haveIDs() -> [String] {
        lock.lock(); defer { lock.unlock() }
        let names = (try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []
        return names.compactMap { name in
            let stem = (name as NSString).deletingPathExtension
            return stem.removingPercentEncoding
        }
    }

    /// The file for a song, when it's here.
    func url(for song: KeptSong) -> URL? {
        let u = songURL(id: song.id, ext: song.ext)
        return FileManager.default.fileExists(atPath: u.path) ? u : nil
    }

    func cover(_ key: String?) -> UIImage? {
        guard let key, let b64 = current.covers[key], let data = Data(base64Encoded: b64) else { return nil }
        return UIImage(data: data)
    }

    /// How many of an item's songs are on the watch now.
    func onWatch(_ item: KeptItem) -> Int {
        let have = Set(haveIDs())
        return item.songs.filter(have.contains).count
    }

    private func songURL(id: String, ext: String) -> URL {
        let safe = id.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? id
        return dir.appendingPathComponent(safe).appendingPathExtension(ext.isEmpty ? "mp3" : ext)
    }

    private func pruneLocked() {
        let wanted = Set(plan.songs.map { songURL(id: $0.id, ext: $0.ext).lastPathComponent })
        let names = (try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []
        for name in names where !wanted.contains(name) {
            try? FileManager.default.removeItem(at: dir.appendingPathComponent(name))
        }
    }
}
