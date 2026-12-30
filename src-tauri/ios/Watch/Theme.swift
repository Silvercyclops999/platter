// Studio, the phone's dark look: the watch is always dark. The same values
// as the widgets' Theme.swift (dark side) and the app's tokens in
// src/design/themes/builtins.ts.

import SwiftUI

enum Shelf {
    static let base = Color(hex: 0x1A1816)
    static let raised = Color(hex: 0x211F1C)
    static let border = Color(hex: 0x3A3632)
    static let text = Color(hex: 0xF2EDE4)
    static let secondary = Color(hex: 0xBDB4A7)
    static let muted = Color(hex: 0xA39A8D)
    static let brass = Color(hex: 0xCDAE6E)
    static let onBrass = Color(hex: 0x1A1610)
    static let vinyl = Color(hex: 0x121110)
    static let groove = Color.white.opacity(0.07)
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
}
