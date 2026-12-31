// Playing on the watch itself, from the songs kept here, through AirPods or
// other Bluetooth headphones. watchOS asks for headphones when none are
// connected. Each play goes back to the iPhone when it's near (queued by
// WatchConnectivity), so it lands in the listening history.

import AVFoundation
import Foundation
import MediaPlayer
import WatchConnectivity

@MainActor
final class WatchPlayer: NSObject, ObservableObject {
    /// Something from the watch is loaded (playing or paused).
    @Published private(set) var active = false
    @Published private(set) var song: KeptSong?
    @Published private(set) var playing = false
    @Published private(set) var liked: Set<String> = []
    @Published private(set) var upNext: [KeptSong] = []

    private var queue: [KeptSong] = []
    private var index = 0
    private var player: AVAudioPlayer?
    /// When the song now loaded started, and how long it has played.
    private var startedAt = Date()
    private var listenedBefore: TimeInterval = 0
    private var resumedAt: Date?
    private var commandsSet = false
    /// The last song played to its end.
    private var ended = false
    private var watching: [NSObjectProtocol] = []

    var position: TimeInterval { player?.currentTime ?? 0 }

    // MARK: - Starting

    /// Plays a kept item from its first song (or shuffled).
    func play(_ item: KeptItem, shuffle: Bool = false, from start: String? = nil) {
        let plan = SongShelf.shared.current
        let byID = Dictionary(plan.songs.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        var songs = item.songs.compactMap { byID[$0] }.filter { SongShelf.shared.url(for: $0) != nil }
        guard !songs.isEmpty else { return }
        // The song playing now counts before another item takes over.
        finishPlay(completed: false)
        player?.stop()
        if shuffle { songs.shuffle() }
        liked = Set(plan.songs.filter { $0.liked == true }.map(\.id))
        queue = songs
        index = start.flatMap { id in songs.firstIndex { $0.id == id } } ?? 0
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playback, mode: .default, policy: .longFormAudio, options: [])
        } catch {
            return
        }
        // Long-form audio on the watch needs headphones: this asks for them.
        session.activate(options: []) { ok, _ in
            Task { @MainActor in
                guard ok else { return }
                self.setUpCommands()
                self.load(play: true)
            }
        }
    }

    /// Back to the iPhone: the watch stops.
    func stop() {
        finishPlay(completed: false)
        player?.stop()
        player = nil
        active = false
        playing = false
        song = nil
        upNext = []
        MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
        try? AVAudioSession.sharedInstance().setActive(false)
    }

    // MARK: - Buttons

    func toggle() {
        if playing { pause() } else { resume() }
    }

    func pause() {
        guard let p = player else { return }
        p.pause()
        pauseClock()
        playing = false
        publishNowPlaying()
    }

    func resume() {
        guard let p = player else { return }
        if ended {
            // Played to the end: start the last song again as a new play.
            startedAt = Date()
            listenedBefore = 0
        }
        ended = false
        p.play()
        if p.isPlaying, resumedAt == nil { resumedAt = Date() }
        playing = p.isPlaying
        publishNowPlaying()
    }

    func next() {
        guard !queue.isEmpty else { return }
        finishPlay(completed: false)
        if index + 1 < queue.count {
            index += 1
            load(play: true)
        } else {
            player?.stop()
            player?.currentTime = 0
            playing = false
            ended = true
            publishNowPlaying()
        }
    }

    func previous() {
        guard let p = player else { return }
        if p.currentTime > 3 || index == 0 {
            p.currentTime = 0
            publishNowPlaying()
            return
        }
        finishPlay(completed: false)
        index -= 1
        load(play: true)
    }

    func jump(to id: String) {
        guard let i = queue.firstIndex(where: { $0.id == id }) else { return }
        finishPlay(completed: false)
        index = i
        load(play: true)
    }

    func like() {
        guard let s = song else { return }
        let now = !liked.contains(s.id)
        if now { liked.insert(s.id) } else { liked.remove(s.id) }
        send(["op": "setLike", "id": s.id, "liked": now])
    }

    // MARK: - Inside

    private func load(play: Bool) {
        guard index < queue.count else { return }
        let s = queue[index]
        guard let url = SongShelf.shared.url(for: s), let p = try? AVAudioPlayer(contentsOf: url) else {
            // A file that won't open is skipped.
            if index + 1 < queue.count {
                index += 1
                load(play: play)
            }
            return
        }
        p.delegate = self
        p.prepareToPlay()
        player = p
        song = s
        upNext = Array(queue.dropFirst(index + 1).prefix(25))
        active = true
        startedAt = Date()
        listenedBefore = 0
        resumedAt = nil
        ended = false
        if play {
            p.play()
            resumedAt = Date()
        }
        playing = p.isPlaying
        publishNowPlaying()
    }

    private func pauseClock() {
        if let r = resumedAt { listenedBefore += Date().timeIntervalSince(r) }
        resumedAt = nil
    }

    /// The loaded song is done with: its play goes to the phone.
    private func finishPlay(completed: Bool) {
        guard let s = song else { return }
        pauseClock()
        let listened = listenedBefore
        listenedBefore = 0
        guard listened >= 1 else { return }
        let play: [String: Any] = [
            "id": s.id,
            "startedAt": Int64(startedAt.timeIntervalSince1970 * 1000),
            "listenedMs": Int64(listened * 1000),
            "completed": completed,
        ]
        send(["op": "played", "plays": [play]])
    }

    /// Queued until the phone is near, and kept across restarts.
    private func send(_ op: [String: Any]) {
        guard WCSession.isSupported(), WCSession.default.activationState == .activated,
              let data = try? JSONSerialization.data(withJSONObject: op),
              let q = String(data: data, encoding: .utf8) else { return }
        WCSession.default.transferUserInfo(["q": q])
    }

    private func setUpCommands() {
        guard !commandsSet else { return }
        commandsSet = true
        let c = MPRemoteCommandCenter.shared()
        c.togglePlayPauseCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.toggle() }
            return .success
        }
        c.playCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.resume() }
            return .success
        }
        c.pauseCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.pause() }
            return .success
        }
        // A call or another app's sound pauses; headphones coming out pause.
        let center = NotificationCenter.default
        watching.append(center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: .main) { [weak self] note in
            let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            let began = raw.flatMap(AVAudioSession.InterruptionType.init(rawValue:)) == .began
            Task { @MainActor in if began { self?.pause() } }
        })
        watching.append(center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: .main) { [weak self] note in
            let raw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
            let gone = raw.flatMap(AVAudioSession.RouteChangeReason.init(rawValue:)) == .oldDeviceUnavailable
            Task { @MainActor in if gone { self?.pause() } }
        })
        c.nextTrackCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.next() }
            return .success
        }
        c.previousTrackCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.previous() }
            return .success
        }
    }

    private func publishNowPlaying() {
        guard let s = song else { return }
        MPNowPlayingInfoCenter.default().nowPlayingInfo = [
            MPMediaItemPropertyTitle: s.title,
            MPMediaItemPropertyArtist: s.artist,
            MPMediaItemPropertyAlbumTitle: s.album,
            MPMediaItemPropertyPlaybackDuration: player?.duration ?? s.durationMs / 1000,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: position,
            MPNowPlayingInfoPropertyPlaybackRate: playing ? 1.0 : 0.0,
        ]
    }

    fileprivate func songEnded() {
        finishPlay(completed: true)
        if index + 1 < queue.count {
            index += 1
            load(play: true)
        } else {
            playing = false
            ended = true
            publishNowPlaying()
        }
    }
}

extension WatchPlayer: AVAudioPlayerDelegate {
    nonisolated func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        Task { @MainActor in self.songEnded() }
    }
}
