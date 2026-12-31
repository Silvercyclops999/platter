// Platter on the Apple Watch: a remote for Platter on the iPhone, and a
// player for the songs kept on the watch. Now playing first; Library on the
// left, Up next on the right.

import SwiftUI

@main
struct PlatterWatchApp: App {
    @StateObject private var model = WatchModel()

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(model)
        }
    }
}

enum Route: Hashable {
    case library, queue
}

struct RootView: View {
    @EnvironmentObject private var model: WatchModel
    @State private var path: [Route] = []

    var body: some View {
        NavigationStack(path: $path) {
            PlayingScreen(openLibrary: { path = [.library] })
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button { path = [.library] } label: {
                            Image(systemName: "square.stack")
                                .foregroundStyle(Shelf.text)
                        }
                        .accessibilityLabel("Library")
                    }
                    ToolbarItem(placement: .topBarTrailing) {
                        Button { path = [.queue] } label: {
                            Image(systemName: "list.bullet")
                                .foregroundStyle(Shelf.text)
                        }
                        .accessibilityLabel("Up next")
                        .disabled(!(model.shown?.hasSong ?? false))
                    }
                }
                .navigationDestination(for: Route.self) { route in
                    switch route {
                    case .library: LibraryScreen(done: { path = [] })
                    case .queue: QueueScreen(done: { path = [] })
                    }
                }
        }
        .overlay(alignment: .bottom) {
            if let notice = model.notice {
                Text(notice)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Shelf.text)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Capsule().fill(Shelf.raised))
                    .overlay(Capsule().strokeBorder(Shelf.border, lineWidth: 0.5))
                    .padding(.bottom, 4)
                    .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.2), value: model.notice)
        .onAppear {
            switch model.demo?.screen {
            case .queue: path = [.queue]
            case .library, .watchSongs: path = [.library]
            default: break
            }
        }
    }
}
