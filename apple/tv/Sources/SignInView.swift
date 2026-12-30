import CoreImage.CIFilterBuiltins
import PlatterKit
import SwiftUI

/// Signing in from the couch: a code for plex.tv/link, and a QR code
/// that opens the same page on a phone with the code filled in.
struct SignInView: View {
    @EnvironmentObject var model: AppModel
    let code: LinkCode?

    var body: some View {
        HStack(alignment: .center, spacing: 140) {
            VStack(alignment: .leading, spacing: 0) {
                Text("Platter").font(Typeface.display(112))
                Text("Your music, on the big screen.")
                    .font(Typeface.body(34)).foregroundStyle(Studio.secondary)
                    .padding(.top, 8)

                Step(n: 1) {
                    Text("On your phone or computer, go to ").foregroundStyle(Studio.secondary)
                        + Text("plex.tv/link").foregroundStyle(Studio.brass).font(Typeface.strong(34))
                }
                .padding(.top, 80)
                Step(n: 2) { Text("Enter this code").foregroundStyle(Studio.secondary) }
                    .padding(.top, 36)

                CodeTiles(code: code?.code)
                    .padding(.top, 28)
                    .padding(.leading, 76)

                Text("A new code shows by itself if this one runs out.")
                    .font(Typeface.body(24)).foregroundStyle(Studio.muted)
                    .padding(.top, 28).padding(.leading, 76)
            }

            VStack(spacing: 28) {
                ZStack {
                    RoundedRectangle(cornerRadius: 24, style: .continuous).fill(Studio.ink)
                    if let code, let qr = QR.image(code.approveURL(clientID: model.clientID).absoluteString) {
                        Image(uiImage: qr).interpolation(.none).resizable().scaledToFit().padding(28)
                    } else {
                        ProgressView().tint(Studio.base)
                    }
                }
                .frame(width: 400, height: 400)
                Text("Or point your phone's camera here")
                    .font(Typeface.body(26)).foregroundStyle(Studio.secondary)
            }
        }
        .padding(Studio.edge)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    struct Step<Content: View>: View {
        let n: Int
        @ViewBuilder var content: Content

        var body: some View {
            HStack(spacing: 28) {
                Text("\(n)")
                    .font(Typeface.strong(28)).foregroundStyle(Studio.onBrass)
                    .frame(width: 48, height: 48)
                    .background(Circle().fill(Studio.brass))
                content.font(Typeface.body(34))
            }
        }
    }

    struct CodeTiles: View {
        let code: String?

        var body: some View {
            HStack(spacing: 18) {
                ForEach(Array((code ?? "    ").enumerated()), id: \.offset) { _, ch in
                    Text(String(ch))
                        .font(Typeface.strong(88))
                        .frame(width: 118, height: 148)
                        .background(RoundedRectangle(cornerRadius: 16, style: .continuous).fill(Studio.raised2))
                        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Studio.border, lineWidth: 2))
                }
            }
            .redacted(reason: code == nil ? .placeholder : [])
        }
    }
}

enum QR {
    static func image(_ text: String) -> UIImage? {
        let f = CIFilter.qrCodeGenerator()
        f.message = Data(text.utf8)
        f.correctionLevel = "M"
        guard let out = f.outputImage else { return nil }
        // Dark modules on the light card.
        let tinted = out.applyingFilter("CIFalseColor", parameters: [
            "inputColor0": CIColor(red: 0.10, green: 0.094, blue: 0.086),
            "inputColor1": CIColor(red: 0.949, green: 0.929, blue: 0.894),
        ])
        let scaled = tinted.transformed(by: CGAffineTransform(scaleX: 12, y: 12))
        guard let cg = CIContext().createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: cg)
    }
}
