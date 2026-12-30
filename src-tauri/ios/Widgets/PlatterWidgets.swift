// Platter's widgets: what's playing on the Home Screen and Lock Screen, and
// play/pause and skip buttons for Control Center, the Lock Screen's corner
// buttons and the Action button.

import SwiftUI
import WidgetKit

@main
struct PlatterWidgetBundle: WidgetBundle {
    var body: some Widget {
        NowPlayingWidget()
        PlayPauseControl()
        NextSongControl()
    }
}
