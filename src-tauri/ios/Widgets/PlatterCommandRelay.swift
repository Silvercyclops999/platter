// In the widgets' own process a press can't reach the player. iOS runs
// playback intents in the app instead (see PlaybackIntents.swift), so this
// copy only exists for the shared file to build.

enum PlatterCommandRelay {
    static func send(_ command: PlatterCommand) {}
}
