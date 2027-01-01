import PlatterKit
import SwiftUI

/// The few things this Apple TV can change. None of them sync.
struct SettingsView: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var settings: TVSettings

    var body: some View {
        HStack(alignment: .top, spacing: 100) {
            VStack(alignment: .leading, spacing: 16) {
                Text("Settings").font(Typeface.display(64))
                if let s = model.source {
                    Text("Playing from \(s.libraryName) on \(s.serverName)")
                        .font(Typeface.body(26)).foregroundStyle(Studio.secondary)
                }
            }
            .frame(width: 560, alignment: .leading)

            Form {
                Section {
                    Toggle("Lyrics on Now Playing", isOn: $settings.lyricsOn)
                    Toggle("Find lyrics online when the server has none", isOn: $settings.lyricsOnline)
                        .disabled(!settings.lyricsOn)
                } header: { Text("Lyrics") } footer: {
                    Text("Online lyrics come from LRCLIB. Only the song's name, artist, album and length are sent.")
                }
                Section {
                    Picker("Sound", selection: $settings.sound) {
                        Text("Original").tag(Sound.original)
                        Text("Smaller").tag(Sound.smaller)
                    }
                } header: { Text("Playback") } footer: {
                    Text("Smaller asks the server for 320 kbps MP3, for a slow connection to the server.")
                }
                Section {
                    NavigationLink("Server and library") { LibraryPicker() }
                    Button("Sign out", role: .destructive) { model.signOut() }
                } header: { Text("Account") }
            }
            .frame(maxWidth: 1000)
        }
        .padding(.horizontal, Studio.edge)
        .padding(.top, 40)
    }
}

/// Every server on the account and its music libraries.
struct LibraryPicker: View {
    @EnvironmentObject var model: AppModel
    @State private var state: LoadState<[ServerResource]> = .loading

    var body: some View {
        Form {
            Loadable(state: state, retry: { Task { await load() } }) { servers in
                ForEach(servers, id: \.clientIdentifier) { s in
                    Button {
                        model.choose(LibraryChoice(serverID: s.clientIdentifier))
                    } label: {
                        HStack {
                            Text(s.name)
                            Spacer()
                            if (model.source as? PlexSource)?.connected.resource.clientIdentifier == s.clientIdentifier {
                                Image(systemName: "checkmark").foregroundStyle(Studio.brass)
                            }
                            if !s.owned { Text("Shared with you").foregroundStyle(Studio.muted) }
                        }
                    }
                }
            }
        }
        .navigationTitle("Server and library")
        .task { await load() }
    }

    func load() async {
        guard !model.demo else {
            state = .loaded([ServerResource(name: "Demo server", clientIdentifier: "demo", owned: true, accessToken: nil, connections: [])])
            return
        }
        state = .loading
        guard let token = KeychainTokenStore().load() else { state = .failed("Sign in first."); return }
        do { state = .loaded(try await model.connector.servers(token: token)) } catch { state = .from(error) }
    }
}
