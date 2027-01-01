// The card in the car: the line being sung and the next one. CarPlay shows
// it on its Home screen from the small layout; the Lock Screen and the
// Dynamic Island get theirs. The app sends a new moment at each line
// (src-tauri/ios/App/WordsActivity.swift).

import ActivityKit
import SwiftUI
import WidgetKit

struct WordsLiveActivity: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: WordsAttributes.self) { context in
            WordsCardView(moment: context.state)
                .activityBackgroundTint(Shelf.base)
                .activitySystemActionForegroundColor(Shelf.text)
        } dynamicIsland: { context in
            let m = context.state
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    RecordDisc(diameter: 36)
                        .padding(.leading, 4)
                }
                DynamicIslandExpandedRegion(.center) {
                    Text(m.headline)
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(m.kind == .words || m.kind == .gap ? Shelf.brass : .white)
                        .lineLimit(2)
                        .minimumScaleFactor(0.8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    if !m.subline.isEmpty {
                        Text(m.subline)
                            .font(.system(size: 14))
                            .foregroundStyle(.white.opacity(0.7))
                            .lineLimit(1)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            } compactLeading: {
                RecordDisc(diameter: 20)
            } compactTrailing: {
                Image(systemName: m.playing ? "music.note" : "pause.fill")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Shelf.brass)
            } minimal: {
                RecordDisc(diameter: 20)
            }
        }
        .supplementalActivityFamilies([.small])
    }
}

/// The Lock Screen's card, and CarPlay's and the watch's small one.
struct WordsCardView: View {
    let moment: WordsMoment
    @Environment(\.activityFamily) private var family

    var body: some View {
        switch family {
        case .small:
            // In the car: glanceable, the line big, the next one under it.
            WordsBlock(moment: moment, size: 16, nextSize: 12, lines: 3, showSong: false)
                .padding(10)
        default:
            HStack(alignment: .center, spacing: 12) {
                RecordDisc(diameter: 44)
                WordsBlock(moment: moment, size: 18, nextSize: 14, lines: 2)
            }
            .padding(14)
        }
    }
}
