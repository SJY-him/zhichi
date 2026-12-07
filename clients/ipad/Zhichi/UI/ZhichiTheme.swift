import SwiftUI

/// Adaptive minimalist monochrome frosted-glass palette following system Light / Dark mode.
struct ZhichiPalette {
    let isDark: Bool

    init(_ scheme: ColorScheme) {
        self.isDark = (scheme == .dark)
    }

    // Backgrounds & surfaces
    var canvasTop: Color { isDark ? Color(white: 0.095) : Color(white: 0.985) }
    var canvasBottom: Color { isDark ? Color(white: 0.045) : Color(white: 0.935) }
    var cardSurface: Color { isDark ? Color(white: 0.125).opacity(0.92) : Color.white.opacity(0.88) }
    var overlayTint: Color { isDark ? Color(white: 0.09).opacity(0.76) : Color.white.opacity(0.74) }
    var groupSurface: Color { isDark ? Color.white.opacity(0.075) : Color.black.opacity(0.042) }
    var controlFill: Color { isDark ? Color.white.opacity(0.10) : Color.black.opacity(0.055) }
    var controlFillStrong: Color { isDark ? Color.white.opacity(0.16) : Color.black.opacity(0.095) }
    var dimBackdrop: Color { isDark ? Color.black.opacity(0.46) : Color.black.opacity(0.22) }

    // Typography & icons
    var primaryText: Color { isDark ? Color(white: 0.96) : Color(white: 0.08) }
    var secondaryText: Color { isDark ? Color(white: 0.64) : Color(white: 0.38) }
    var tertiaryText: Color { isDark ? Color(white: 0.46) : Color(white: 0.54) }

    // High-contrast monochrome accent (inverted obsidian / crisp white)
    var accentFill: Color { isDark ? Color(white: 0.96) : Color(white: 0.09) }
    var accentForeground: Color { isDark ? Color(white: 0.06) : Color.white }
    /// Toggle track tint calibrated so iOS's pure-white switch knob stays crisp in both modes.
    var toggleTint: Color { isDark ? Color(white: 0.44) : Color(white: 0.16) }

    // Hairline borders, dividers & elevation
    var border: Color { isDark ? Color.white.opacity(0.14) : Color.black.opacity(0.09) }
    var strongBorder: Color { isDark ? Color.white.opacity(0.22) : Color.black.opacity(0.14) }
    var divider: Color { isDark ? Color.white.opacity(0.10) : Color.black.opacity(0.08) }
    var shadowColor: Color { isDark ? Color.black.opacity(0.40) : Color.black.opacity(0.08) }

    // Native virtual keyboard surfaces
    var keyboardTint: Color { isDark ? Color(white: 0.08).opacity(0.78) : Color(white: 0.91).opacity(0.78) }
    var keycapFill: Color { isDark ? Color(white: 0.22).opacity(0.92) : Color.white.opacity(0.94) }
    var keycapModifierFill: Color { isDark ? Color(white: 0.15).opacity(0.92) : Color(white: 0.83).opacity(0.92) }
    var keycapShadow: Color { isDark ? Color.black.opacity(0.28) : Color.black.opacity(0.12) }
}
