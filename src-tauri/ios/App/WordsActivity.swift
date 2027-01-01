// The app's side of the card in the car: starts it, sends it the line being
// sung at each line change, and ends it. The Rust core writes words.json and
// then calls PlatterWidgetsBridge.reloadAll, which calls `changed()` here.
//
// iOS lets an app start a Live Activity only while it is on screen (the
// phone, or its CarPlay screen). So the card starts at those moments when
// the setting allows it, and after that follows every song from the
// background. A refusal is not retried until the next such moment.

import ActivityKit
import CarPlay
import Foundation
import UIKit

@available(iOS 16.2, *)
@MainActor
final class WordsActivity {
    static let shared = WordsActivity()

    /// A card left paused or with nothing playing this long is ended.
    static let quietFor: TimeInterval = 15 * 60

    private var activity: Activity<WordsAttributes>?
    private var snapshot: WordsSnapshot?
    private var shown: WordsMoment?
    private var timer: Timer?
    /// When playback stopped or paused, to end a card nobody needs.
    private var quietSince: Date?
    private var observing = false

    private init() {}

    func changed() {
        observe()
        snapshot = WordsSnapshot.load(from: PlatterShared.folder)
        refresh(mayStart: true)
    }

    private func observe() {
        guard !observing else { return }
        observing = true
        // A card from the last run is ours to keep updating.
        activity = Activity<WordsAttributes>.activities.first
        for extra in Activity<WordsAttributes>.activities.dropFirst() {
            Task { await extra.end(nil, dismissalPolicy: .immediate) }
        }
        let center = NotificationCenter.default
        // The phone app opens, the car connects, or Platter's car screen shows.
        for name in [UIApplication.didBecomeActiveNotification, UIScene.willConnectNotification, UIScene.didActivateNotification] {
            let connects = name == UIScene.willConnectNotification
            _ = center.addObserver(forName: name, object: nil, queue: .main) { _ in
                Task { @MainActor in
                    if connects { WordsActivity.shared.carLeaving = false }
                    WordsActivity.shared.refresh(mayStart: true)
                }
            }
        }
        _ = center.addObserver(forName: UIScene.didDisconnectNotification, object: nil, queue: .main) { note in
            let scene = note.object as AnyObject?
            Task { @MainActor in
                // The car's scene may still be listed while the notice runs,
                // and Platter may be put to sleep right after: act now.
                if (scene as? UIScene)?.session.role == .carTemplateApplication {
                    WordsActivity.shared.carLeaving = true
                }
                WordsActivity.shared.refresh(mayStart: false)
            }
        }
    }

    /// The car's scene is going away.
    private var carLeaving = false

    private var carConnected: Bool {
        !carLeaving && UIApplication.shared.connectedScenes.contains { $0.session.role == .carTemplateApplication }
    }

    /// Platter is on a screen: the phone, or the car's.
    private var onScreen: Bool {
        if UIApplication.shared.applicationState == .active { return true }
        return UIApplication.shared.connectedScenes.contains {
            $0.session.role == .carTemplateApplication && $0.activationState == .foregroundActive
        }
    }

    private func wanted(_ s: WordsSnapshot, at now: Date) -> Bool {
        guard s.hasSong, !s.hidden else { return false }
        switch s.card {
        case "always": break
        case "car": guard carConnected else { return false }
        default: return false
        }
        if s.isPlaying(at: now) {
            quietSince = nil
            return true
        }
        let since = quietSince ?? now
        quietSince = since
        return now.timeIntervalSince(since) < Self.quietFor
    }

    private func refresh(mayStart: Bool) {
        timer?.invalidate()
        timer = nil
        let now = Date.now
        guard let s = snapshot, wanted(s, at: now) else {
            end()
            return
        }
        let moment = s.moment(at: now)
        if activity == nil || activity?.activityState == .ended || activity?.activityState == .dismissed {
            activity = nil
            guard mayStart, onScreen, ActivityAuthorizationInfo().areActivitiesEnabled else { return }
            do {
                activity = try Activity.request(
                    attributes: WordsAttributes(),
                    content: ActivityContent(state: moment, staleDate: nil),
                    pushType: nil
                )
                shown = moment
            } catch {
                // Not on screen after all, or Live Activities are off for Platter.
                return
            }
        } else if moment != shown, let a = activity {
            shown = moment
            Task { await a.update(ActivityContent(state: moment, staleDate: nil)) }
        }
        if let next = s.changes(after: now, limit: 1).first {
            schedule(at: next)
        } else if !s.isPlaying(at: now), let since = quietSince {
            schedule(at: since.addingTimeInterval(Self.quietFor))
        }
    }

    private func schedule(at date: Date) {
        timer?.invalidate()
        // A hair late, so the line has started when it's read.
        let t = Timer(fire: date.addingTimeInterval(0.02), interval: 0, repeats: false) { _ in
            Task { @MainActor in WordsActivity.shared.refresh(mayStart: false) }
        }
        t.tolerance = 0.05
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    private func end() {
        guard let a = activity else { return }
        activity = nil
        shown = nil
        // Long enough to end it even if Platter is about to be put to sleep.
        let app = UIApplication.shared
        let task = BackgroundTask()
        task.id = app.beginBackgroundTask(withName: "End the words card") { task.finish(app) }
        Task {
            await a.end(nil, dismissalPolicy: .immediate)
            task.finish(app)
        }
    }
}

/// A background task that is ended once, by whichever comes first: the card
/// ending or iOS running out of time.
@MainActor
private final class BackgroundTask {
    var id = UIBackgroundTaskIdentifier.invalid

    func finish(_ app: UIApplication) {
        guard id != .invalid else { return }
        app.endBackgroundTask(id)
        id = .invalid
    }
}
