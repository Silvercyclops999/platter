import AVFoundation
import Combine
import MediaPlayer
import PlatterKit
import UIKit

/// Plays the queue. The next song is loaded ahead so albums run on. A file
/// the Apple TV can't play is played again as the server's converted copy;
/// if that fails too, the next song plays and a note says so.
@MainActor
final class Player: ObservableObject {
    @Published private(set) var queue: [Track] = []
    @Published private(set) var index = 0
    @Published private(set) var isPlaying = false
    @Published private(set) var positionMs = 0
    @Published var note: String?

    weak var settings: TVSettings?
    weak var source: MusicSource? {
        didSet { if source !== oldValue { demo = source is DemoSource } }
    }

    var current: Track? { queue.indices.contains(index) ? queue[index] : nil }
    var upNext: [Track] { queue.indices.contains(index + 1) ? Array(queue[(index + 1)...]) : [] }

    private let av = AVQueuePlayer()
    private var demo = false
    private var demoClock: Timer?
    /// Which song and which try each loaded item is.
    private var loaded: [ObjectIdentifier: (track: Int, attempt: Int)] = [:]
    private var bag: Set<AnyCancellable> = []
    private var itemBag: [ObjectIdentifier: AnyCancellable] = [:]
    private var timeObserver: Any?
    private var lastReport = Date.distantPast
    private var lastToggle = Date.distantPast
    private var artTask: Task<Void, Never>?
    private var artwork: MPMediaItemArtwork?

    init() {
        av.actionAtItemEnd = .advance
        av.automaticallyWaitsToMinimizeStalling = true
        timeObserver = av.addPeriodicTimeObserver(forInterval: CMTime(value: 1, timescale: 4), queue: .main) { [weak self] t in
            MainActor.assumeIsolated { self?.tick(t) }
        }
        av.publisher(for: \.currentItem)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] item in self?.currentItemChanged(item) }
            .store(in: &bag)
        // An interruption (another app's sound) pauses; say so.
        NotificationCenter.default.publisher(for: AVAudioSession.interruptionNotification)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] n in
                guard let raw = n.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                      AVAudioSession.InterruptionType(rawValue: raw) == .began else { return }
                self?.isPlaying = false
                self?.updateNowPlaying()
            }
            .store(in: &bag)
        NotificationCenter.default.publisher(for: AVPlayerItem.failedToPlayToEndTimeNotification)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] n in
                guard let item = n.object as? AVPlayerItem else { return }
                self?.failed(item)
            }
            .store(in: &bag)
        setUpRemote()
    }

    // MARK: Asking it to play

    func play(_ tracks: [Track], from start: Int = 0, shuffled: Bool = false) {
        var list = tracks
        var first = min(max(0, start), tracks.count - 1)
        if shuffled {
            list.shuffle()
            first = 0
        }
        if let current = current { report(current, .stopped) }
        queue = list
        index = first
        note = nil
        load(from: first, attempt: 0)
        resume()
    }

    func jump(to i: Int) {
        guard queue.indices.contains(i) else { return }
        if let current = current { report(current, .stopped) }
        index = i
        load(from: i, attempt: 0)
        resume()
    }

    func toggle() {
        // The remote's button can arrive both as a press and as a command.
        guard Date().timeIntervalSince(lastToggle) > 0.3 else { return }
        lastToggle = Date()
        isPlaying ? pause() : resume()
    }

    func resume() {
        guard current != nil else { return }
        try? AVAudioSession.sharedInstance().setActive(true)
        if demo { startDemoClock() } else { av.play() }
        isPlaying = true
        updateNowPlaying()
    }

    func pause() {
        if demo { demoClock?.invalidate() } else { av.pause() }
        isPlaying = false
        if let current { report(current, .paused) }
        updateNowPlaying()
    }

    func next() {
        guard index + 1 < queue.count else { return }
        jump(to: index + 1)
    }

    func previous() {
        if positionMs > 3_000 || index == 0 { seek(to: 0); return }
        jump(to: index - 1)
    }

    func seek(to ms: Int) {
        positionMs = max(0, ms)
        if !demo { av.seek(to: CMTime(value: CMTimeValue(positionMs), timescale: 1000)) }
        updateNowPlaying()
    }

    func stop() {
        if let current { report(current, .stopped) }
        demoClock?.invalidate()
        av.removeAllItems()
        loaded = [:]
        itemBag = [:]
        queue = []
        index = 0
        isPlaying = false
        positionMs = 0
        MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
    }

    // MARK: Loading

    private func makeItem(track i: Int, attempt: Int) -> AVPlayerItem? {
        guard let source, queue.indices.contains(i) else { return nil }
        let tries = source.attempts(queue[i], sound: settings?.sound ?? .original)
        guard tries.indices.contains(attempt) else { return nil }
        let item = AVPlayerItem(url: tries[attempt])
        item.preferredForwardBufferDuration = 30
        let id = ObjectIdentifier(item)
        loaded[id] = (i, attempt)
        itemBag[id] = item.publisher(for: \.status)
            .receive(on: DispatchQueue.main)
            .sink { [weak self, weak item] status in
                guard status == .failed, let item else { return }
                self?.failed(item)
            }
        return item
    }

    /// Loads song `i` (the given try) and the one after it.
    private func load(from i: Int, attempt: Int) {
        positionMs = 0
        artwork = nil
        fetchArtwork()
        updateNowPlaying()
        guard !demo else { return }
        av.removeAllItems()
        loaded = [:]
        itemBag = [:]
        if let item = makeItem(track: i, attempt: attempt) {
            av.insert(item, after: nil)
            enqueueNext(after: item, track: i)
        } else {
            skip(i)
        }
    }

    private func enqueueNext(after item: AVPlayerItem, track i: Int) {
        guard let next = makeItem(track: i + 1, attempt: 0) else { return }
        av.insert(next, after: item)
    }

    private func currentItemChanged(_ item: AVPlayerItem?) {
        guard !demo else { return }
        guard let item, let info = loaded[ObjectIdentifier(item)] else {
            if item == nil, !queue.isEmpty, index == queue.count - 1, positionMs > 0 {
                // The last song ended.
                if let current { report(current, .stopped) }
                isPlaying = false
                positionMs = 0
            }
            return
        }
        if info.track != index {
            if let current { report(current, .stopped) }
            index = info.track
            positionMs = 0
            artwork = nil
            fetchArtwork()
            updateNowPlaying()
        }
        if av.items().last === item { enqueueNext(after: item, track: info.track) }
    }

    private func failed(_ item: AVPlayerItem) {
        guard let info = loaded[ObjectIdentifier(item)] else { return }
        let isCurrent = av.currentItem === item
        loaded[ObjectIdentifier(item)] = nil
        itemBag[ObjectIdentifier(item)] = nil
        if let retry = makeItem(track: info.track, attempt: info.attempt + 1) {
            // Try the converted copy in the same place.
            if isCurrent {
                av.replaceCurrentItem(with: retry)
                if isPlaying { av.play() }
            } else {
                let items = av.items()
                if let pos = items.firstIndex(of: item) {
                    av.remove(item)
                    if pos > 0 { av.insert(retry, after: items[pos - 1]) } else { av.replaceCurrentItem(with: retry) }
                }
            }
        } else if isCurrent || info.track == index {
            av.remove(item)
            skip(info.track)
        } else {
            av.remove(item)
        }
    }

    private func skip(_ i: Int) {
        guard queue.indices.contains(i) else { return }
        note = "Couldn't play \(queue[i].title), so it was skipped."
        if i + 1 < queue.count {
            index = i + 1
            load(from: i + 1, attempt: 0)
            if isPlaying { av.play() }
        } else {
            isPlaying = false
        }
    }

    // MARK: Time

    private func tick(_ t: CMTime) {
        guard !demo, t.isNumeric else { return }
        positionMs = Int(t.seconds * 1000)
        if isPlaying, Date().timeIntervalSince(lastReport) > 10, let current { report(current, .playing) }
    }

    /// The demo has no sound: a clock stands in for it.
    private func startDemoClock() {
        demoClock?.invalidate()
        demoClock = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, let t = self.current else { return }
                self.positionMs += 250
                if self.positionMs >= t.durationMs { self.next() }
            }
        }
    }

    func demoSeek(to ms: Int) {
        positionMs = ms
        updateNowPlaying()
    }

    private func report(_ t: Track, _ state: PlexServer.PlayState) {
        lastReport = Date()
        let at = positionMs
        let source = self.source
        Task { await source?.report(t, state: state, positionMs: at) }
    }

    // MARK: Control Center and the remote

    private func setUpRemote() {
        try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .default, policy: .longFormAudio)
        let c = MPRemoteCommandCenter.shared()
        c.playCommand.addTarget { [weak self] _ in self?.resume(); return .success }
        c.pauseCommand.addTarget { [weak self] _ in self?.pause(); return .success }
        c.togglePlayPauseCommand.addTarget { [weak self] _ in self?.toggle(); return .success }
        c.nextTrackCommand.addTarget { [weak self] _ in self?.next(); return .success }
        c.previousTrackCommand.addTarget { [weak self] _ in self?.previous(); return .success }
        c.changePlaybackPositionCommand.addTarget { [weak self] e in
            guard let e = e as? MPChangePlaybackPositionCommandEvent else { return .commandFailed }
            self?.seek(to: Int(e.positionTime * 1000))
            return .success
        }
    }

    private func updateNowPlaying() {
        guard let t = current else { return }
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: t.title,
            MPMediaItemPropertyArtist: t.artist,
            MPMediaItemPropertyAlbumTitle: t.album,
            MPMediaItemPropertyPlaybackDuration: Double(t.durationMs) / 1000,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: Double(positionMs) / 1000,
            MPNowPlayingInfoPropertyPlaybackRate: isPlaying ? 1.0 : 0.0,
            MPNowPlayingInfoPropertyMediaType: MPNowPlayingInfoMediaType.audio.rawValue,
        ]
        if let artwork { info[MPMediaItemPropertyArtwork] = artwork }
        MPNowPlayingInfoCenter.default().nowPlayingInfo = info
    }

    private func fetchArtwork() {
        artTask?.cancel()
        guard let t = current, case .url(let url)? = source?.art(t.thumb, size: 600) else { return }
        artTask = Task { [weak self] in
            guard let image = await ImageStore.shared.image(url), !Task.isCancelled else { return }
            let art = MPMediaItemArtwork(boundsSize: image.size) { _ in image }
            self?.artwork = art
            self?.updateNowPlaying()
        }
    }
}
