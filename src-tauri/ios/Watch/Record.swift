// The sleeve with its record, as on the album page and the widgets: the
// record slides out of the sleeve while the song plays.

import SwiftUI

struct SleeveWithRecord: View {
    let cover: UIImage?
    let playing: Bool
    let side: CGFloat

    private var peek: CGFloat { side * (playing ? 0.34 : 0.12) }

    var body: some View {
        ZStack(alignment: .leading) {
            RecordDisc(diameter: side * 0.94)
                .offset(x: side * 0.03 + peek)
            CoverArt(image: cover, side: side)
                .shadow(color: .black.opacity(0.35), radius: 3, x: 1, y: 1)
        }
        .frame(width: side * 1.33, height: side, alignment: .leading)
        .animation(.spring(response: 0.6, dampingFraction: 0.85), value: playing)
        .accessibilityHidden(true)
    }
}

struct RecordDisc: View {
    let diameter: CGFloat

    var body: some View {
        ZStack {
            Circle().fill(Shelf.vinyl)
            ForEach(1..<5, id: \.self) { ring in
                Circle()
                    .stroke(Shelf.groove, lineWidth: 0.6)
                    .padding(diameter * (0.06 + CGFloat(ring) * 0.05))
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
                .strokeBorder(Shelf.border.opacity(0.7), lineWidth: 0.5)
        )
    }
}

struct ExplicitMark: View {
    var body: some View {
        Text("E")
            .font(.system(size: 9, weight: .bold))
            .foregroundStyle(Shelf.base)
            .frame(width: 13, height: 13)
            .background(RoundedRectangle(cornerRadius: 2).fill(Shelf.muted))
            .accessibilityLabel("Explicit")
    }
}
