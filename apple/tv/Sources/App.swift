import SwiftUI

@main
struct PlatterTVApp: App {
    @StateObject private var model = AppModel()

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(model)
                .environmentObject(model.player)
                .environmentObject(model.settings)
                .preferredColorScheme(.dark)
                .task { model.start() }
        }
    }
}

struct RootView: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var player: Player

    var body: some View {
        ZStack {
            Studio.base.ignoresSafeArea()
            switch model.phase {
            case .starting:
                Starting()
            case .signIn(let code):
                SignInView(code: code)
            case .problem(let p):
                ProblemView(problem: p)
            case .ready:
                MainView()
            }
        }
        .font(Typeface.body())
        .foregroundStyle(Studio.ink)
        .tint(Studio.brass)
        .onPlayPauseCommand { player.toggle() }
    }
}

struct Starting: View {
    var body: some View {
        VStack(spacing: 28) {
            Text("Platter").font(Typeface.display(96))
            ProgressView().tint(Studio.muted)
        }
    }
}

struct ProblemView: View {
    @EnvironmentObject var model: AppModel
    let problem: AppModel.Problem

    var body: some View {
        VStack(alignment: .leading, spacing: 28) {
            Text(problem.title).font(Typeface.display(64))
            Text(problem.detail).font(Typeface.body(32)).foregroundStyle(Studio.secondary)
                .frame(maxWidth: 1100, alignment: .leading)
            HStack(spacing: 32) {
                Button("Try again") { model.retry() }.buttonStyle(PillButtonStyle(primary: true))
                Button("Sign out") { model.signOut() }.buttonStyle(PillButtonStyle())
            }
            .padding(.top, 24)
        }
        .padding(Studio.edge * 2)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
    }
}

struct MainView: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        TabView(selection: $model.tab) {
            NavigationStack(path: $model.homePath) { HomeView().destinations() }
                .tabItem { Text("Home") }.tag(AppTab.home)
            NavigationStack(path: $model.libraryPath) { LibraryView().destinations() }
                .tabItem { Text("Library") }.tag(AppTab.library)
            NavigationStack(path: $model.searchPath) { SearchView().destinations() }
                .tabItem { Text("Search") }.tag(AppTab.search)
            NavigationStack { SettingsView() }
                .tabItem { Text("Settings") }.tag(AppTab.settings)
        }
        .fullScreenCover(isPresented: $model.showNowPlaying) {
            NowPlayingView()
        }
        .task { await model.openRequestedScreen() }
    }
}

extension View {
    func destinations() -> some View {
        navigationDestination(for: Route.self) { route in
            switch route {
            case .album(let id): AlbumView(id: id)
            case .artist(let id): ArtistView(id: id)
            case .playlist(let p): PlaylistView(playlist: p)
            }
        }
    }
}
