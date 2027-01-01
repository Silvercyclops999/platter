// Platter's widgets: what's playing on the Home Screen and Lock Screen, the
// song's words (also in CarPlay), play/pause and skip buttons for Control
// Center, the Lock Screen's corner buttons and the Action button, and the
// card with the words that CarPlay shows on its Home screen.

import SwiftUI
import WidgetKit

@main
struct PlatterWidgetBundle: WidgetBundle {
    var body: some Widget {
        NowPlayingWidget()
        WordsWidget()
        WordsLiveActivity()
        PlayPauseControl()
        NextSongControl()
    }
}
