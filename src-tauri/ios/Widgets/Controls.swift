// Buttons for Control Center, the Lock Screen's corners and the Action
// button: play or pause, and skip.

import AppIntents
import SwiftUI
import WidgetKit

struct PlayingValue: ControlValueProvider {
    var previewValue: Bool { false }

    func currentValue() async throws -> Bool {
        NowPlayingSnapshot.load()?.isPlaying(at: .now) ?? false
    }
}

struct PlayPauseControl: ControlWidget {
    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: PlatterShared.playPauseControlKind, provider: PlayingValue()) { playing in
            ControlWidgetButton(action: TogglePlaybackIntent()) {
                Label(playing ? "Pause" : "Play", systemImage: playing ? "pause.fill" : "play.fill")
            }
            .tint(Shelf.brass)
        }
        .displayName("Play or pause")
        .description("Plays or pauses Platter.")
    }
}

struct NextSongControl: ControlWidget {
    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: PlatterShared.nextControlKind) {
            ControlWidgetButton(action: NextSongIntent()) {
                Label("Next song", systemImage: "forward.fill")
            }
            .tint(Shelf.brass)
        }
        .displayName("Next song")
        .description("Skips to the next song in Platter.")
    }
}
