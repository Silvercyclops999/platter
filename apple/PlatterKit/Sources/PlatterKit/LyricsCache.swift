import Foundation

/// Lyrics found this session, by song. Only answers are kept: a source
/// that couldn't be asked is asked again next time.
public final class LyricsCache: @unchecked Sendable {
    private let lock = NSLock()
    private var answers: [String: LyricsAnswer] = [:]

    public init() {}

    public func answer(_ trackID: String) -> LyricsAnswer? {
        lock.lock(); defer { lock.unlock() }
        return answers[trackID]
    }

    public func keep(_ trackID: String, _ answer: LyricsAnswer) {
        guard answer != .unavailable else { return }
        lock.lock(); defer { lock.unlock() }
        answers[trackID] = answer
        if answers.count > 500 { answers.removeAll() }
    }
}
