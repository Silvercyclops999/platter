// The buttons on the widgets and in Control Center. Both the app and the
// widgets are built with this file: iOS runs playback intents inside the
// app (opening it in the background when it isn't running), so the app's
// copy is the one that plays. `PlatterCommandRelay` differs per target.

import AppIntents

@available(iOS 17.0, *)
struct TogglePlaybackIntent: AudioPlaybackIntent {
    static let title: LocalizedStringResource = "Play or pause"
    static let description = IntentDescription("Plays or pauses Platter.")

    init() {}

    func perform() async throws -> some IntentResult {
        PlatterCommandRelay.send(.toggle)
        return .result()
    }
}

@available(iOS 17.0, *)
struct NextSongIntent: AudioPlaybackIntent {
    static let title: LocalizedStringResource = "Next song"
    static let description = IntentDescription("Skips to the next song in Platter.")

    init() {}

    func perform() async throws -> some IntentResult {
        PlatterCommandRelay.send(.next)
        return .result()
    }
}

@available(iOS 17.0, *)
struct PreviousSongIntent: AudioPlaybackIntent {
    static let title: LocalizedStringResource = "Previous song"
    static let description = IntentDescription("Goes back a song in Platter.")

    init() {}

    func perform() async throws -> some IntentResult {
        PlatterCommandRelay.send(.previous)
        return .result()
    }
}
