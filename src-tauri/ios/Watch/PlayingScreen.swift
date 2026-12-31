// Now playing: the sleeve and its record, the song, a progress line that
// moves by itself, back, play or pause, next, and the heart. The crown
// turns the volume (the iPhone's, or the watch's while it plays its own
// songs), so nothing here scrolls.

import SwiftUI

struct PlayingScreen: View {
    @EnvironmentObject private var model: WatchModel
    let openLibrary: () -> Void

    var body: some View {
        Group {
            if let s = model.shown, s.signedOut, !model.local {
                Message(title: "Sign in on your iPhone", detail: "Open Platter there once.", action: nil)
            } else if let s = model.shown, s.hasSong {
                Playing(state: s, cover: model.shownCover, away: !model.reachable && !model.local)
            } else if model.state == nil && !model.reachable && model.demo == nil {
                Message(
                    title: "Open Platter on your iPhone",
                    detail: "Your watch plays what's there.",
                    action: model.kept.items.isEmpty ? nil : ("Songs on this watch", openLibrary)
                )
            } else {
                Message(title: "Nothing playing", detail: nil, action: ("Pick something", openLibrary))
            }
        }
        .containerBackground(Shelf.base, for: .navigation)
    }
}

private struct Playing: View {
    @EnvironmentObject private var model: WatchModel
    let state: WatchState
    let cover: UIImage?
    let away: Bool

    var body: some View {
        GeometryReader { geo in
            let side = min(geo.size.width * 0.44, geo.size.height * 0.40)
            VStack(alignment: .leading, spacing: 0) {
                HStack(alignment: .center, spacing: 0) {
                    SleeveWithRecord(cover: state.hidden ? nil : cover, playing: state.playing, side: side)
                    Spacer(minLength: 0)
                    VStack(spacing: 6) {
                        Button(action: model.like) {
                            Image(systemName: state.liked ? "heart.fill" : "heart")
                                .font(.system(size: 17, weight: .semibold))
                                .foregroundStyle(state.liked ? Shelf.brass : Shelf.secondary)
                                .frame(width: 34, height: 34)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(state.liked ? "Liked. Take the like back" : "Like")
                        PhoneVolume(onWatch: model.local)
                            .id(model.local)
                            .frame(width: 34, height: 34)
                            .accessibilityLabel("Volume, turn the crown")
                    }
                }
                .frame(height: side)

                Spacer(minLength: 4)

                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text(state.hidden ? "Platter" : state.title)
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(Shelf.text)
                        .lineLimit(1)
                    if state.explicit && !state.hidden { ExplicitMark() }
                }
                Text(away ? "Can't reach your iPhone" : (state.hidden ? (state.playing ? "Playing" : "Paused") : state.artist))
                    .font(.system(size: 13))
                    .foregroundStyle(away ? Shelf.muted : Shelf.secondary)
                    .lineLimit(1)

                ProgressLine(state: state)
                    .padding(.top, 6)

                Spacer(minLength: 4)

                Transport(state: state)
            }
            .opacity(away ? 0.55 : 1)
            .disabled(away)
        }
        .padding(.horizontal, 4)
    }
}

private struct ProgressLine: View {
    let state: WatchState

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(Shelf.border)
                    Capsule().fill(Shelf.brass)
                        .frame(width: max(3, geo.size.width * state.progress(at: context.date)))
                }
            }
            .frame(height: 3)
        }
        .accessibilityHidden(true)
    }
}

private struct Transport: View {
    @EnvironmentObject private var model: WatchModel
    let state: WatchState

    var body: some View {
        HStack {
            SkipButton(symbol: "backward.fill", label: "Previous song", action: model.previous)
            Spacer(minLength: 0)
            Button(action: model.toggle) {
                Image(systemName: state.playing ? "pause.fill" : "play.fill")
                    .font(.system(size: 20, weight: .bold))
                    .foregroundStyle(Shelf.onBrass)
                    .offset(x: state.playing ? 0 : 1.5)
                    .frame(width: 48, height: 48)
                    .background(Circle().fill(Shelf.brass))
            }
            .buttonStyle(.plain)
            .accessibilityLabel(state.playing ? "Pause" : "Play")
            Spacer(minLength: 0)
            SkipButton(symbol: "forward.fill", label: "Next song", action: model.next)
        }
        .padding(.horizontal, 6)
    }
}

private struct SkipButton: View {
    let symbol: String
    let label: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(Shelf.text)
                .frame(width: 44, height: 44)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
    }
}

/// A whole-screen message: nothing playing, signed out, phone away.
struct Message: View {
    let title: String
    let detail: String?
    let action: (String, () -> Void)?

    var body: some View {
        VStack(spacing: 8) {
            RecordDisc(diameter: 54)
                .padding(.bottom, 4)
            Text(title)
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Shelf.text)
                .multilineTextAlignment(.center)
            if let detail {
                Text(detail)
                    .font(.system(size: 13))
                    .foregroundStyle(Shelf.secondary)
                    .multilineTextAlignment(.center)
            }
            if let action {
                Button(action: action.1) {
                    Text(action.0)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Shelf.onBrass)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 9)
                        .background(Capsule().fill(Shelf.brass))
                }
                .buttonStyle(.plain)
                .padding(.top, 4)
            }
        }
        .padding(.horizontal, 8)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
