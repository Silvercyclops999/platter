// The sleeve with its record: the cover, and a record that slides out of it
// while the song plays, as on the app's album page.

import SwiftUI
import ImageIO
import UIKit

struct SleeveWithRecord: View {
    let cover: UIImage?
    let playing: Bool
    let side: CGFloat

    /// How far the record shows past the sleeve's edge.
    private var peek: CGFloat { side * (playing ? 0.34 : 0.16) }

    var body: some View {
        ZStack(alignment: .leading) {
            RecordDisc(diameter: side * 0.94)
                .offset(x: side * 0.03 + peek)
            CoverArt(image: cover, side: side)
                .shadow(color: .black.opacity(0.28), radius: 3, x: 1, y: 1)
        }
        .frame(width: side + side * 0.34, height: side, alignment: .leading)
    }
}

struct RecordDisc: View {
    let diameter: CGFloat

    var body: some View {
        ZStack {
            Circle().fill(Shelf.vinyl)
            ForEach(1..<6, id: \.self) { ring in
                Circle()
                    .stroke(Shelf.groove, lineWidth: 0.6)
                    .padding(diameter * (0.06 + CGFloat(ring) * 0.045))
            }
            Circle()
                .fill(Shelf.brass)
                .frame(width: diameter * 0.32, height: diameter * 0.32)
            Circle()
                .fill(Shelf.vinyl)
                .frame(width: diameter * 0.04, height: diameter * 0.04)
        }
        .frame(width: diameter, height: diameter)
    }
}

struct CoverArt: View {
    let image: UIImage?
    let side: CGFloat

    var body: some View {
        Group {
            if let image {
                Image(uiImage: image)
                    .resizable()
                    .aspectRatio(contentMode: .fill)
            } else {
                ZStack {
                    Shelf.raised
                    RecordDisc(diameter: side * 0.5)
                }
            }
        }
        .frame(width: side, height: side)
        .clipShape(RoundedRectangle(cornerRadius: Shelf.coverRadius, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: Shelf.coverRadius, style: .continuous)
                .strokeBorder(Shelf.border.opacity(0.6), lineWidth: 0.5)
        )
    }
}

/// The cover from the shared folder, shrunk to what the widget needs:
/// widgets that hold big pictures are refused by iOS.
func loadCover(_ url: URL?, maxPixels: Int = 360) -> UIImage? {
    guard let url, let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
    let options: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: maxPixels,
    ]
    guard let cg = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else { return nil }
    return UIImage(cgImage: cg)
}
