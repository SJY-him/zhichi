/// Maps USB HID Keyboard/Keypad usage code (Page 0x07) to Windows PS/2 Set-1
/// hardware scan code and whether `KEYEVENTF_EXTENDEDKEY` is required.
pub fn usb_hid_to_win_scancode(usb_hid: u16) -> Option<(u16, bool)> {
    let pair = match usb_hid {
        // Letters A..Z
        0x04 => (0x1E, false), // A
        0x05 => (0x30, false), // B
        0x06 => (0x2E, false), // C
        0x07 => (0x20, false), // D
        0x08 => (0x12, false), // E
        0x09 => (0x21, false), // F
        0x0A => (0x22, false), // G
        0x0B => (0x23, false), // H
        0x0C => (0x17, false), // I
        0x0D => (0x24, false), // J
        0x0E => (0x25, false), // K
        0x0F => (0x26, false), // L
        0x10 => (0x32, false), // M
        0x11 => (0x31, false), // N
        0x12 => (0x18, false), // O
        0x13 => (0x19, false), // P
        0x14 => (0x10, false), // Q
        0x15 => (0x13, false), // R
        0x16 => (0x1F, false), // S
        0x17 => (0x14, false), // T
        0x18 => (0x16, false), // U
        0x19 => (0x2F, false), // V
        0x1A => (0x11, false), // W
        0x1B => (0x2D, false), // X
        0x1C => (0x15, false), // Y
        0x1D => (0x2C, false), // Z

        // Numbers 1..0
        0x1E => (0x02, false),
        0x1F => (0x03, false),
        0x20 => (0x04, false),
        0x21 => (0x05, false),
        0x22 => (0x06, false),
        0x23 => (0x07, false),
        0x24 => (0x08, false),
        0x25 => (0x09, false),
        0x26 => (0x0A, false),
        0x27 => (0x0B, false),

        // Core keys
        0x28 => (0x1C, false), // Enter
        0x29 => (0x01, false), // Escape
        0x2A => (0x0E, false), // Backspace
        0x2B => (0x0F, false), // Tab
        0x2C => (0x39, false), // Space
        0x2D => (0x0C, false), // -
        0x2E => (0x0D, false), // =
        0x2F => (0x1A, false), // [
        0x30 => (0x1B, false), // ]
        0x31 => (0x2B, false), // \
        0x32 => (0x2B, false), // Non-US #
        0x33 => (0x27, false), // ;
        0x34 => (0x28, false), // '
        0x35 => (0x29, false), // `
        0x36 => (0x33, false), // ,
        0x37 => (0x34, false), // .
        0x38 => (0x35, false), // /
        0x39 => (0x3A, false), // CapsLock

        // Function F1..F12
        0x3A => (0x3B, false),
        0x3B => (0x3C, false),
        0x3C => (0x3D, false),
        0x3D => (0x3E, false),
        0x3E => (0x3F, false),
        0x3F => (0x40, false),
        0x40 => (0x41, false),
        0x41 => (0x42, false),
        0x42 => (0x43, false),
        0x43 => (0x44, false),
        0x44 => (0x57, false),
        0x45 => (0x58, false),

        // Navigation & System
        0x46 => (0x37, true),  // PrintScreen
        0x47 => (0x46, false), // ScrollLock
        0x48 => (0x45, false), // Pause
        0x49 => (0x52, true),  // Insert
        0x4A => (0x47, true),  // Home
        0x4B => (0x49, true),  // PageUp
        0x4C => (0x53, true),  // Delete
        0x4D => (0x4F, true),  // End
        0x4E => (0x51, true),  // PageDown
        0x4F => (0x4D, true),  // Right
        0x50 => (0x4B, true),  // Left
        0x51 => (0x50, true),  // Down
        0x52 => (0x48, true),  // Up
        0x53 => (0x45, true),  // NumLock
        0x65 => (0x5D, true),  // Menu / Apps

        // Modifiers
        0xE0 => (0x1D, false), // Left Ctrl
        0xE1 => (0x2A, false), // Left Shift
        0xE2 => (0x38, false), // Left Alt
        0xE3 => (0x5B, true),  // Left Win
        0xE4 => (0x1D, true),  // Right Ctrl
        0xE5 => (0x36, false), // Right Shift
        0xE6 => (0x38, true),  // Right Alt
        0xE7 => (0x5C, true),  // Right Win

        _ => return None,
    };
    Some(pair)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_core_and_modifier_keys() {
        assert_eq!(usb_hid_to_win_scancode(0x04), Some((0x1E, false)));
        assert_eq!(usb_hid_to_win_scancode(0x29), Some((0x01, false)));
        assert_eq!(usb_hid_to_win_scancode(0xE0), Some((0x1D, false)));
        assert_eq!(usb_hid_to_win_scancode(0xE3), Some((0x5B, true)));
        assert_eq!(usb_hid_to_win_scancode(0x52), Some((0x48, true)));
    }
}
