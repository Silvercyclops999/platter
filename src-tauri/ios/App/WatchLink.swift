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

    // MARK: - Songs kept on the watch

    /// The plan of what the watch keeps, as a JSON file. Only the newest
    /// one counts, so an older one still on its way is called off.
    @objc(sendManifest:rev:) static func sendManifest(_ path: String, rev: Int) {
        sending.async {
            guard hasWatch else { return }
            let s = WCSession.default
            for t in s.outstandingFileTransfers where t.file.metadata?["kind"] as? String == "manifest" {
                t.cancel()
            }
            s.transferFile(URL(fileURLWithPath: path), metadata: ["kind": "manifest", "rev": rev])
        }
    }

    /// One song's file, unless it's already on its way.
    @objc(sendSong:id:) static func sendSong(_ path: String, id: String) {
        sending.async {
            guard hasWatch else { return }
            let s = WCSession.default
            if s.outstandingFileTransfers.contains(where: { $0.file.metadata?["id"] as? String == id }) { return }
            let url = URL(fileURLWithPath: path)
            s.transferFile(url, metadata: ["kind": "song", "id": id, "ext": url.pathExtension.lowercased()])
        }
    }

    /// The songs on their way to the watch, as a JSON list of ids.
    @objc static var sendingSongs: String {
        guard WCSession.isSupported() else { return "[]" }
        let ids = WCSession.default.outstandingFileTransfers.compactMap { t -> String? in
            guard t.file.metadata?["kind"] as? String == "song" else { return nil }
            return t.file.metadata?["id"] as? String
        }
        guard let data = try? JSONSerialization.data(withJSONObject: ids), let text = String(data: data, encoding: .utf8) else { return "[]" }
        return text
    }

    @objc static var manifestOnItsWay: Bool {
        guard WCSession.isSupported() else { return false }
        return WCSession.default.outstandingFileTransfers.contains { $0.file.metadata?["kind"] as? String == "manifest" }
    }

    func session(_ session: WCSession, didFinish fileTransfer: WCSessionFileTransfer, error: Error?) {
        if error != nil {
            platter_watch_kick()
        } else if fileTransfer.file.metadata?["kind"] as? String == "song", let id = fileTransfer.file.metadata?["id"] as? String {
            id.withCString { platter_watch_sent($0) }
        }
    }

    /// Plays and likes from the watch, queued until the phone was near.
    /// They wait here while Platter starts, so none is lost.
    func session(_ session: WCSession, didReceiveUserInfo userInfo: [String: Any] = [:]) {
        guard let request = userInfo["q"] as? String else { return }
        answers.async {
            for _ in 0..<60 {
                if !self.answer(request).contains(#""error":"starting""#) { return }
                Thread.sleep(forTimeInterval: 1)
            }
        }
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
