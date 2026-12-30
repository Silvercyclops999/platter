import SwiftUI

/// Studio, Platter's own dark look (the app's tokens in
/// src/design/themes/builtins.ts), at television sizes.
enum Studio {
    static let base = Color(hex: 0x1A1816)
    static let raised = Color(hex: 0x211F1C)
    static let raised2 = Color(hex: 0x2A2723)
    static let border = Color(hex: 0x3A3632)
    static let ink = Color(hex: 0xF2EDE4)
    static let secondary = Color(hex: 0xBDB4A7)
    static let muted = Color(hex: 0xA39A8D)
    static let brass = Color(hex: 0xCDAE6E)
    static let onBrass = Color(hex: 0x1A1610)
    /// The record is black in every look.
    static let vinyl = Color(hex: 0x121110)

    static let coverRadius: CGFloat = 12
    static let edge: CGFloat = 80
}

/// Fraunces for titles, Inter for everything else, as on the desktop.
enum Typeface {
    static func display(_ size: CGFloat) -> Font { .custom("PlatterFraunces-SemiBold", size: size) }
    static func body(_ size: CGFloat = 29) -> Font { .custom("PlatterInter-Regular", size: size) }
    static func medium(_ size: CGFloat = 29) -> Font { .custom("PlatterInter-Medium", size: size) }
    static func strong(_ size: CGFloat = 29) -> Font { .custom("PlatterInter-SemiBold", size: size) }
    /// Times and counts don't jiggle.
    static func figures(_ size: CGFloat = 24) -> Font { body(size).monospacedDigit() }
}

extension Color {
    init(hex: UInt32, opacity: Double = 1) {
        self.init(
            .sRGB,
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255,
            opacity: opacity
        )
    }
}

/// No chrome: the label draws its own focus (see `Focused`).
struct BareButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.97 : 1)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// A pill button: raised, brass when focused.
struct PillButtonStyle: ButtonStyle {
    var primary = false

    func makeBody(configuration: Configuration) -> some View {
        PillBody(configuration: configuration, primary: primary)
    }

    struct PillBody: View {
        let configuration: ButtonStyle.Configuration
        let primary: Bool
        @Environment(\.isFocused) private var focused

        var body: some View {
            configuration.label
                .font(Typeface.strong(28))
                .padding(.horizontal, 40)
                .padding(.vertical, 18)
                .foregroundStyle(focused ? Studio.onBrass : Studio.ink)
                .background(
                    Capsule().fill(focused ? Studio.brass : (primary ? Studio.raised2 : Studio.raised))
                )
                .overlay(Capsule().strokeBorder(Studio.border, lineWidth: focused ? 0 : 1))
                .scaleEffect(configuration.isPressed ? 0.97 : (focused ? 1.06 : 1))
                .shadow(color: .black.opacity(focused ? 0.45 : 0), radius: 18, y: 10)
                .animation(.easeOut(duration: 0.16), value: focused)
        }
    }
}

/// A list row: a raised strip with a brass edge when focused.
struct RowButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        RowBody(configuration: configuration)
    }

    struct RowBody: View {
        let configuration: ButtonStyle.Configuration
        @Environment(\.isFocused) private var focused

        var body: some View {
            configuration.label
                .padding(.horizontal, 28)
                .padding(.vertical, 18)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(focused ? Studio.raised2 : Color.clear)
                )
                .overlay(alignment: .leading) {
                    Capsule().fill(Studio.brass).frame(width: 5).padding(.vertical, 14)
                        .opacity(focused ? 1 : 0)
                }
                .scaleEffect(configuration.isPressed ? 0.99 : (focused ? 1.015 : 1))
                .animation(.easeOut(duration: 0.14), value: focused)
        }
    }
}

func formatTime(_ ms: Int) -> String {
    let s = max(0, ms / 1000)
    return String(format: "%d:%02d", s / 60, s % 60)
}

func formatLength(_ ms: Int) -> String {
    let m = max(1, (ms + 30_000) / 60_000)
    if m < 60 { return "\(m) min" }
    return "\(m / 60) hr \(m % 60) min"
}
