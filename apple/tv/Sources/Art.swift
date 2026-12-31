import SwiftUI
import UIKit

/// Covers, kept in memory while the app runs.
actor ImageStore {
    static let shared = ImageStore()
    private let cache = NSCache<NSURL, UIImage>()
    private var running: [URL: Task<UIImage?, Never>] = [:]

    init() { cache.countLimit = 400 }

    func image(_ url: URL) async -> UIImage? {
        if let hit = cache.object(forKey: url as NSURL) { return hit }
        if let task = running[url] { return await task.value }
        let task = Task<UIImage?, Never> {
            guard let (data, resp) = try? await URLSession.shared.data(from: url),
                  (resp as? HTTPURLResponse)?.statusCode ?? 0 < 300,
                  let image = UIImage(data: data) else { return nil }
            return image.preparingForDisplay() ?? image
        }
        running[url] = task
        let image = await task.value
        running[url] = nil
        if let image { cache.setObject(image, forKey: url as NSURL) }
        return image
    }
}

/// A cover: the server's picture, the demo's drawn one, or a plain sleeve.
struct ArtView: View {
    let art: Art
    var round = false

    @State private var image: UIImage?

    var body: some View {
        ZStack {
            switch art {
            case .demo(let seed):
                DemoCover(seed: seed)
            case .url:
                if let image {
                    Image(uiImage: image).resizable().scaledToFill()
                } else {
                    Blank()
                }
            case .none:
                Blank()
            }
        }
        .clipShape(round ? AnyShape(Circle()) : AnyShape(RoundedRectangle(cornerRadius: Studio.coverRadius, style: .continuous)))
        .task(id: art) {
            guard case .url(let url) = art else { return }
            image = await ImageStore.shared.image(url)
        }
    }

    /// No cover: a plain sleeve with a small record mark.
    struct Blank: View {
        var body: some View {
            GeometryReader { g in
                ZStack {
                    Studio.raised2
                    Circle().strokeBorder(Studio.border, lineWidth: 2)
                        .frame(width: g.size.width * 0.34, height: g.size.width * 0.34)
                    Circle().fill(Studio.border).frame(width: g.size.width * 0.05, height: g.size.width * 0.05)
                }
            }
        }
    }
}

/// The demo's covers: flat colour, a shape and the title, like a small
/// press's sleeves. Picked from the seed so each album keeps its own.
struct DemoCover: View {
    let seed: String

    static let colours: [(UInt32, UInt32)] = [
        (0xB4572E, 0xF2E3C9), (0x3F5A4A, 0xE9DFC8), (0x2F3E5C, 0xE6C98A), (0xC69A3B, 0x1F1B16),
        (0x6B3A4E, 0xF0D9C0), (0x2C6E6A, 0xF4E7CF), (0x8A8F5A, 0x201C17), (0x4A4038, 0xD9B77A),
    ]

    /// FNV-1a, so similar titles still land far apart.
    var hash: Int {
        var h: UInt32 = 2_166_136_261
        for b in seed.utf8 { h = (h ^ UInt32(b)) &* 16_777_619 }
        return Int(h >> 1)
    }

    var body: some View {
        GeometryReader { g in
            let w = g.size.width
            let pair = Self.colours[hash % Self.colours.count]
            let fg = Color(hex: pair.1)
            let label = seed.split(separator: ":", maxSplits: 1).last.map(String.init) ?? seed
            ZStack(alignment: .bottomLeading) {
                Color(hex: pair.0)
                switch (hash / 8) % 4 {
                case 0:
                    ForEach(0..<5, id: \.self) { i in
                        Circle().strokeBorder(fg.opacity(0.85), lineWidth: w * 0.012)
                            .frame(width: w * (0.25 + 0.14 * Double(i)), height: w * (0.25 + 0.14 * Double(i)))
                            .position(x: w * 0.62, y: w * 0.4)
                    }
                case 1:
                    VStack(spacing: w * 0.04) {
                        ForEach(0..<6, id: \.self) { i in
                            Rectangle().fill(fg.opacity(i % 2 == 0 ? 0.9 : 0.35)).frame(height: w * 0.035)
                        }
                    }
                    .padding(.horizontal, w * 0.1).frame(maxHeight: .infinity, alignment: .top).padding(.top, w * 0.12)
                case 2:
                    Circle().fill(fg).frame(width: w * 0.46, height: w * 0.46).position(x: w * 0.68, y: w * 0.34)
                    Rectangle().fill(fg.opacity(0.4)).frame(width: w, height: w * 0.02).position(x: w / 2, y: w * 0.62)
                default:
                    Text(String(label.prefix(1)))
                        .font(Typeface.display(w * 0.7)).foregroundStyle(fg.opacity(0.9))
                        .position(x: w * 0.62, y: w * 0.36)
                }
                if !seed.hasPrefix("artist:") {
                    Text(label)
                        .font(Typeface.display(w * 0.085)).foregroundStyle(fg)
                        .lineLimit(2).minimumScaleFactor(0.6)
                        .padding(w * 0.08)
                }
            }
        }
        .aspectRatio(1, contentMode: .fit)
    }
}

/// The record in its sleeve: the cover with the record slid out to the
/// right. On Now Playing the record turns while the song plays.
struct SleeveArt: View {
    let art: Art
    var out: CGFloat = 0.16
    var spinning = false

    var body: some View {
        GeometryReader { g in
            let s = g.size.height
            ZStack(alignment: .leading) {
                Record(art: art, spinning: spinning)
                    .frame(width: s * 0.96, height: s * 0.96)
                    .offset(x: s * out + s * 0.02)
                ArtView(art: art)
                    .frame(width: s, height: s)
                    .shadow(color: .black.opacity(0.45), radius: s * 0.04, x: s * 0.01, y: s * 0.02)
            }
        }
        .aspectRatio(1 + out, contentMode: .fit)
    }
}

struct Record: View {
    let art: Art
    var spinning = false
    @State private var start = Date()

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: !spinning)) { ctx in
            GeometryReader { g in
                let w = g.size.width
                ZStack {
                    Circle().fill(Studio.vinyl)
                    // A lit rim, so the black reads on the dark page.
                    Circle().strokeBorder(Color.white.opacity(0.10), lineWidth: max(1, w * 0.004))
                    ForEach(1..<9, id: \.self) { i in
                        Circle().strokeBorder(Color.white.opacity(0.055), lineWidth: 1)
                            .frame(width: w * (0.42 + 0.065 * Double(i)), height: w * (0.42 + 0.065 * Double(i)))
                    }
                    ArtView(art: art, round: true)
                        .frame(width: w * 0.36, height: w * 0.36)
                    Circle().fill(Studio.base).frame(width: w * 0.025, height: w * 0.025)
                }
                .rotationEffect(.degrees(spinning ? ctx.date.timeIntervalSince(start) * 200 : 0))
                // The light on the record stays put while it turns.
                .overlay(Circle().fill(AngularGradient(colors: [.white.opacity(0), .white.opacity(0.06), .white.opacity(0), .white.opacity(0.06), .white.opacity(0)], center: .center)).allowsHitTesting(false))
            }
        }
    }
}
