// The watch's side of the session with the iPhone. Every request goes to
// Platter on the phone as JSON ({"op": ...}) and comes back answered by its
// Rust core (src-tauri/src/platform/apple_watch.rs); the phone also pushes
// what's playing whenever that changes. Field names follow that file.

import Foundation
import SwiftUI
import WatchConnectivity
import WatchKit

struct WatchState: Codable, Equatable {
    var version: Int
    var hasSong: Bool
    var hidden: Bool
    var title: String
    var artist: String
    var album: String
    var explicit: Bool
    var playing: Bool
    var liked: Bool
    var positionMs: Double
    var durationMs: Double
    /// Seconds since 1970 when `positionMs` was true.
    var at: Double
    var coverKey: String?
    var signedOut: Bool

    var startDate: Date { Date(timeIntervalSince1970: at - positionMs / 1000) }

    /// From 0 to 1 at `date`.
    func progress(at date: Date) -> Double {
        guard durationMs > 0 else { return 0 }
        let elapsed = playing ? date.timeIntervalSince(startDate) * 1000 : positionMs
        return min(max(elapsed / durationMs, 0), 1)
    }

    static let nothing = WatchState(
        version: 1, hasSong: false, hidden: false, title: "", artist: "", album: "", explicit: false,
        playing: false, liked: false, positionMs: 0, durationMs: 0, at: 0, coverKey: nil, signedOut: false
    )
}

struct Row: Codable, Identifiable, Equatable {
    var title: String
    var subtitle: String?
    var key: String
    var id: String { key }
}

struct RowSection: Codable, Identifiable, Equatable {
    var title: String?
    var rows: [Row]
    var id: String { (title ?? "") + (rows.first?.key ?? "") }
}

private struct QueueAnswer: Codable { var rows: [Row] }
private struct LibraryAnswer: Codable { var sections: [RowSection] }
private struct ErrorAnswer: Codable { var error: String }

enum Loadable<T: Equatable>: Equatable {
    case idle, loading, ready(T), failed(String)
}

@MainActor
final class WatchModel: NSObject, ObservableObject {
    @Published var state: WatchState?
    @Published var cover: UIImage?
    @Published var reachable = false
    @Published var queue: Loadable<[Row]> = .idle
    @Published var library: Loadable<[RowSection]> = .idle
    /// A short line over the screen, gone after a moment.
    @Published var notice: String?

    private var coverKey: String?
    private var noticeTask: Task<Void, Never>?
    let demo: Demo?

    override init() {
        demo = Demo.fromLaunch()
        super.init()
        if let demo {
            demo.fill(self)
            return
        }
        guard WCSession.isSupported() else { return }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    // MARK: - Asking the phone

    /// Sends a request and decodes the answer. "starting" (Platter on the
    /// phone was just opened for this) is tried again a second later.
    private func ask(_ op: [String: Any]) async -> Result<Data, AskError> {
        guard demo == nil else { return .failure(.message("Demo")) }
        guard let body = try? JSONSerialization.data(withJSONObject: op),
              let q = String(data: body, encoding: .utf8) else { return .failure(.message("Not sent.")) }
        for attempt in 0..<4 {
            let result = await send(q)
            if case .failure(.message(let m)) = result, m == "starting", attempt < 3 {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                continue
            }
            return result
        }
        return .failure(.message("Platter is still opening on your iPhone."))
    }

    private func send(_ q: String) async -> Result<Data, AskError> {
        let session = WCSession.default
        guard session.activationState == .activated else { return .failure(.unreachable) }
        return await withCheckedContinuation { cont in
            session.sendMessage(["q": q], replyHandler: { reply in
                guard let r = reply["r"] as? String, let data = r.data(using: .utf8) else {
                    cont.resume(returning: .failure(.message("No answer.")))
                    return
                }
                if let e = try? JSONDecoder().decode(ErrorAnswer.self, from: data) {
                    cont.resume(returning: .failure(.message(e.error)))
                } else {
                    cont.resume(returning: .success(data))
                }
            }, errorHandler: { _ in
                cont.resume(returning: .failure(.unreachable))
            })
        }
    }

    enum AskError: Error {
        case unreachable
        case message(String)

        var text: String {
            switch self {
            case .unreachable: return "Can't reach your iPhone."
            case .message(let m): return m
            }
        }
    }

    /// A request whose answer is what's playing.
    private func command(_ op: String, extra: [String: Any] = [:]) {
        Task {
            var body = extra
            body["op"] = op
            switch await ask(body) {
            case .success(let data):
                if let s = try? JSONDecoder().decode(WatchState.self, from: data) { apply(s) }
            case .failure(let e):
                say(e.text)
                refresh()
            }
        }
    }

    func refresh() {
        guard demo == nil else { return }
        Task {
            if case .success(let data) = await ask(["op": "state"]),
               let s = try? JSONDecoder().decode(WatchState.self, from: data) {
                apply(s)
            }
        }
    }

    func toggle() {
        state?.playing.toggle()
        if let s = state, s.playing { state?.at = Date().timeIntervalSince1970 }
        WKHaptic.click()
        command("toggle")
    }

    func next() { WKHaptic.click(); command("next") }
    func previous() { WKHaptic.click(); command("previous") }

    func like() {
        state?.liked.toggle()
        WKHaptic.click()
        command("like")
    }

    func loadQueue() {
        guard demo == nil else { return }
        queue = .loading
        Task {
            switch await ask(["op": "queue"]) {
            case .success(let data):
                queue = .ready((try? JSONDecoder().decode(QueueAnswer.self, from: data))?.rows ?? [])
            case .failure(let e):
                queue = .failed(e.text)
            }
        }
    }

    func loadLibrary() {
        guard demo == nil else { return }
        library = .loading
        Task {
            switch await ask(["op": "library"]) {
            case .success(let data):
                library = .ready((try? JSONDecoder().decode(LibraryAnswer.self, from: data))?.sections ?? [])
            case .failure(let e):
                library = .failed(e.text)
            }
        }
    }

    func jump(_ row: Row) { WKHaptic.click(); command("jump", extra: ["id": row.key]) }
    func play(_ row: Row) { WKHaptic.click(); command("play", extra: ["key": row.key]) }

    func say(_ text: String) {
        notice = text
        noticeTask?.cancel()
        noticeTask = Task {
            try? await Task.sleep(nanoseconds: 2_500_000_000)
            if !Task.isCancelled { notice = nil }
        }
    }

    // MARK: - What the phone pushed

    fileprivate func apply(_ s: WatchState) {
        state = s
        if s.coverKey != coverKey {
            // A new song: its cover comes in its own push.
            cover = nil
        }
    }

    fileprivate func received(_ payload: [String: Any]) {
        if let json = payload["state"] as? String, let data = json.data(using: .utf8),
           let s = try? JSONDecoder().decode(WatchState.self, from: data) {
            apply(s)
        }
        if let jpeg = payload["cover"] as? Data, let key = payload["coverKey"] as? String,
           key == state?.coverKey, let image = UIImage(data: jpeg) {
            coverKey = key
            cover = image
        }
    }
}

extension WatchModel: WCSessionDelegate {
    nonisolated func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {
        let context = session.receivedApplicationContext
        let reachable = session.isReachable
        Task { @MainActor in
            self.reachable = reachable
            self.received(context)
            self.refresh()
        }
    }

    nonisolated func sessionReachabilityDidChange(_ session: WCSession) {
        let reachable = session.isReachable
        Task { @MainActor in
            self.reachable = reachable
            if reachable { self.refresh() }
        }
    }

    nonisolated func session(_ session: WCSession, didReceiveApplicationContext context: [String: Any]) {
        Task { @MainActor in self.received(context) }
    }

    nonisolated func session(_ session: WCSession, didReceiveMessage message: [String: Any]) {
        Task { @MainActor in self.received(message) }
    }
}

enum WKHaptic {
    static func click() {
        #if os(watchOS)
        WKInterfaceDevice.current().play(.click)
        #endif
    }
}
