// The app's side of the widgets. The Rust core finds this class by name
// (ios_widgets.rs) to redraw the widgets after it saves what's playing,
// since WidgetKit can only be reached from Swift.

import Foundation
import WidgetKit

@objc(PlatterWidgetsBridge)
final class PlatterWidgetsBridge: NSObject {
    @objc static func reloadAll() {
        WidgetCenter.shared.reloadTimelines(ofKind: PlatterShared.widgetKind)
        if #available(iOS 18.0, *) {
            ControlCenter.shared.reloadControls(ofKind: PlatterShared.playPauseControlKind)
        }
    }
}

/// Inside the app, a button press goes straight to the player.
enum PlatterCommandRelay {
    static func send(_ command: PlatterCommand) {
        _ = platter_widget_command(command.rawValue)
    }
}
