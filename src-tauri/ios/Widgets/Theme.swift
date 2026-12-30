// The phone's own looks: Studio when the phone is dark, Sleeve when it's
// light (the app's tokens in src/design/themes/builtins.ts).

import SwiftUI
import UIKit

enum Shelf {
    static let base = Color(light: 0xF4F0E8, dark: 0x1A1816)
    static let raised = Color(light: 0xFBF9F4, dark: 0x211F1C)
    static let border = Color(light: 0xDCD3C2, dark: 0x3A3632)
    static let text = Color(light: 0x1C1712, dark: 0xF2EDE4)
    static let secondary = Color(light: 0x4B4237, dark: 0xBDB4A7)
    static let muted = Color(light: 0x5E5546, dark: 0xA39A8D)
    static let brass = Color(light: 0x7A5A1C, dark: 0xCDAE6E)
    static let onBrass = Color(light: 0xFFFBF2, dark: 0x1A1610)
    /// The record itself is black in both looks.
    static let vinyl = Color(hex: 0x121110)
    static let groove = Color.white.opacity(0.07)
    /// The cover's corners, as on album cards.
    static let coverRadius: CGFloat = 6
}

extension Color {
    init(hex: UInt32) {
        self.init(
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255
        )
    }

    init(light: UInt32, dark: UInt32) {
        self.init(UIColor { traits in
            let hex = traits.userInterfaceStyle == .dark ? dark : light
            return UIColor(
                red: CGFloat((hex >> 16) & 0xFF) / 255,
                green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255,
                alpha: 1
            )
        })
    }
}
