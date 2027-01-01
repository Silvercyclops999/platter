// The card in the car: a Live Activity that CarPlay shows on its Home
// screen (and the Lock Screen, with "Car and Lock Screen"). The app starts
// and updates it (src-tauri/ios/App/WordsActivity.swift); the widget
// extension draws it (src-tauri/ios/Widgets/WordsLiveActivity.swift).

#if canImport(ActivityKit) && os(iOS)
import ActivityKit

@available(iOS 16.1, *)
struct WordsAttributes: ActivityAttributes {
    /// What the card shows now; the app sends a new one at each line.
    typealias ContentState = WordsMoment
}
#endif
