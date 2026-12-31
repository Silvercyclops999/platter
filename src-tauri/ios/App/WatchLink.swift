// The phone's side of the Apple Watch app: the WatchConnectivity session.
// Each request from the watch goes to the Rust core
// (src-tauri/src/platform/apple_watch_ios.rs), which answers it; the core
// tells the watch what's playing through pushState and pushCover. Nothing
// here plays, reads the library or talks to the server.

import Foundation
import WatchConnectivity

@objc(PlatterWatchLink)
final class PlatterWatchLink: NSObject, WCSessionDelegate {
    private static let shared = PlatterWatchLink()
    /// Requests are answered here, off the main thread: the core may wait
    /// on the player.
    private let answers = DispatchQueue(label: "platter.watch.answers", qos: .userInitiated)
    /// State and cover both change the one application context, so they
    /// take turns here and neither drops the other's change.
    private static let sending = DispatchQueue(label: "platter.watch.sending", qos: .userInitiated)

    @objc static func start() {
        guard WCSession.isSupported() else { return }
        let session = WCSession.default
        if session.delegate == nil {
            session.delegate = shared
        }
        if session.activationState != .activated {
            session.activate()
        }
    }

    /// A watch with Platter on it is paired, and the session is up.
    @objc static var hasWatch: Bool {
        guard WCSession.isSupported() else { return false }
        let s = WCSession.default
        return s.activationState == .activated && s.isPaired && s.isWatchAppInstalled
    }

    /// What's playing. Only the latest counts; a watch that's awake gets it
    /// at once too.
    @objc(pushState:) static func pushState(_ json: String) {
        sending.async {
            guard hasWatch else { return }
            let s = WCSession.default
            var context = s.applicationContext
            context["state"] = json
            // A cover for another song (or one kept off the watch) goes.
            if context["coverKey"] as? String != coverKey(in: json) {
                context.removeValue(forKey: "cover")
                context.removeValue(forKey: "coverKey")
            }
            try? s.updateApplicationContext(context)
            if s.isReachable {
                s.sendMessage(["state": json], replyHandler: nil, errorHandler: nil)
            }
        }
    }

    /// The cover for the song with this cover key, a small JPEG.
    @objc(pushCover:key:) static func pushCover(_ jpeg: Data, key: String) {
        sending.async {
            guard hasWatch else { return }
            let s = WCSession.default
            var context = s.applicationContext
            guard let state = context["state"] as? String, coverKey(in: state) == key else { return }
            context["cover"] = jpeg
            context["coverKey"] = key
            try? s.updateApplicationContext(context)
            if s.isReachable {
                s.sendMessage(["cover": jpeg, "coverKey": key], replyHandler: nil, errorHandler: nil)
            }
        }
    }

    private static func coverKey(in json: String) -> String? {
        guard let data = json.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return object["coverKey"] as? String
    }

    private func answer(_ request: String) -> String {
        guard let out = request.withCString({ platter_watch_request($0) }) else {
            return #"{"error":"No answer."}"#
        }
        defer { platter_watch_free(out) }
        return String(cString: out)
    }

    // MARK: - WCSessionDelegate

    func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {
        if state == .activated {
            platter_watch_reset()
        }
    }

    func sessionWatchStateDidChange(_ session: WCSession) {
        if PlatterWatchLink.hasWatch {
            platter_watch_reset()
        }
    }

    func sessionDidBecomeInactive(_ session: WCSession) {}

    /// Switching to another watch: activate again to reach it.
    func sessionDidDeactivate(_ session: WCSession) {
        session.activate()
    }

    func session(_ session: WCSession, didReceiveMessage message: [String: Any], replyHandler: @escaping ([String: Any]) -> Void) {
        guard let request = message["q"] as? String else {
            replyHandler(["r": #"{"error":"Not a request."}"#])
            return
        }
        answers.async {
            replyHandler(["r": self.answer(request)])
        }
    }

    func session(_ session: WCSession, didReceiveMessage message: [String: Any]) {
        guard let request = message["q"] as? String else { return }
        answers.async { _ = self.answer(request) }
    }
}
