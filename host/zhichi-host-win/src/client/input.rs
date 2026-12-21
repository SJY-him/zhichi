use zhichi_proto::HostOs;

/// Maps Windows PS/2 Set-1 hardware scan code + extended flag to USB HID Usage ID (Page 0x07).
pub fn win_scancode_to_usb_hid(scancode: u16, extended: bool) -> Option<u16> {
    let hid = match (scancode, extended) {
        // Letters A..Z
        (0x1E, false) => 0x04, // A
        (0x30, false) => 0x05, // B
        (0x2E, false) => 0x06, // C
        (0x20, false) => 0x07, // D
        (0x12, false) => 0x08, // E
        (0x21, false) => 0x09, // F
        (0x22, false) => 0x0A, // G
        (0x23, false) => 0x0B, // H
        (0x17, false) => 0x0C, // I
        (0x24, false) => 0x0D, // J
        (0x25, false) => 0x0E, // K
        (0x26, false) => 0x0F, // L
        (0x32, false) => 0x10, // M
        (0x31, false) => 0x11, // N
        (0x18, false) => 0x12, // O
        (0x19, false) => 0x13, // P
        (0x10, false) => 0x14, // Q
        (0x13, false) => 0x15, // R
        (0x1F, false) => 0x16, // S
        (0x14, false) => 0x17, // T
        (0x16, false) => 0x18, // U
        (0x2F, false) => 0x19, // V
        (0x11, false) => 0x1A, // W
        (0x2D, false) => 0x1B, // X
        (0x15, false) => 0x1C, // Y
        (0x2C, false) => 0x1D, // Z

        // Numbers 1..0
        (0x02, false) => 0x1E,
        (0x03, false) => 0x1F,
        (0x04, false) => 0x20,
        (0x05, false) => 0x21,
        (0x06, false) => 0x22,
        (0x07, false) => 0x23,
        (0x08, false) => 0x24,
        (0x09, false) => 0x25,
        (0x0A, false) => 0x26,
        (0x0B, false) => 0x27,

        // Core keys
        (0x1C, false) | (0x1C, true) => 0x28, // Enter / Numpad Enter
        (0x01, false) => 0x29,                // Escape
        (0x0E, false) => 0x2A,                // Backspace
        (0x0F, false) => 0x2B,                // Tab
        (0x39, false) => 0x2C,                // Space
        (0x0C, false) => 0x2D,                // -
        (0x0D, false) => 0x2E,                // =
        (0x1A, false) => 0x2F,                // [
        (0x1B, false) => 0x30,                // ]
        (0x2B, false) => 0x31,                // \
        (0x27, false) => 0x33,                // ;
        (0x28, false) => 0x34,                // '
        (0x29, false) => 0x35,                // `
        (0x33, false) => 0x36,                // ,
        (0x34, false) => 0x37,                // .
        (0x35, false) => 0x38,                // /
        (0x3A, false) => 0x39,                // CapsLock

        // Function F1..F12
        (0x3B, false) => 0x3A,
        (0x3C, false) => 0x3B,
        (0x3D, false) => 0x3C,
        (0x3E, false) => 0x3D,
        (0x3F, false) => 0x3E,
        (0x40, false) => 0x3F,
        (0x41, false) => 0x40,
        (0x42, false) => 0x41,
        (0x43, false) => 0x42,
        (0x44, false) => 0x43,
        (0x57, false) => 0x44,
        (0x58, false) => 0x45,

        // Navigation & System
        (0x37, true) => 0x46,  // PrintScreen
        (0x46, false) => 0x47, // ScrollLock
        (0x45, false) => 0x48, // Pause
        (0x52, true) => 0x49,  // Insert
        (0x47, true) => 0x4A,  // Home
        (0x49, true) => 0x4B,  // PageUp
        (0x53, true) => 0x4C,  // Delete
        (0x4F, true) => 0x4D,  // End
        (0x51, true) => 0x4E,  // PageDown
        (0x4D, true) => 0x4F,  // Right
        (0x4B, true) => 0x50,  // Left
        (0x50, true) => 0x51,  // Down
        (0x48, true) => 0x52,  // Up
        (0x45, true) => 0x53,  // NumLock
        (0x5D, true) => 0x65,  // Menu / Apps

        // Modifiers
        (0x1D, false) => 0xE0, // Left Ctrl
        (0x2A, false) => 0xE1, // Left Shift
        (0x38, false) => 0xE2, // Left Alt
        (0x5B, true) => 0xE3,  // Left Win
        (0x1D, true) => 0xE4,  // Right Ctrl
        (0x36, false) => 0xE5, // Right Shift
        (0x38, true) => 0xE6,  // Right Alt
        (0x5C, true) => 0xE7,  // Right Win

        _ => return None,
    };
    Some(hid)
}

/// Applies optional Ctrl <-> Command swapping when controlling macOS from Windows.
pub fn remap_hid_for_host(usb_hid: u16, host_os: HostOs, swap_ctrl_cmd: bool) -> u16 {
    if host_os != HostOs::MacOs || !swap_ctrl_cmd {
        return usb_hid;
    }
    match usb_hid {
        0xE0 => 0xE3, // Left Ctrl -> Left Cmd
        0xE3 => 0xE0, // Left Win  -> Left Ctrl
        0xE4 => 0xE7, // Right Ctrl -> Right Cmd
        0xE7 => 0xE4, // Right Win  -> Right Ctrl
        other => other,
    }
}

/// Fitted video rectangle inside the viewer client area.
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewportRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl ViewportRect {
    pub fn fit(client_w: i32, client_h: i32, video_w: u32, video_h: u32) -> Self {
        let cw = client_w.max(1) as f64;
        let ch = client_h.max(1) as f64;
        let vw = video_w.max(1) as f64;
        let vh = video_h.max(1) as f64;
        let scale = (cw / vw).min(ch / vh);
        let rw = (vw * scale).round().max(1.0) as i32;
        let rh = (vh * scale).round().max(1.0) as i32;
        Self {
            left: (client_w - rw) / 2,
            top: (client_h - rh) / 2,
            width: rw,
            height: rh,
        }
    }

    pub fn map_client_to_remote(self, cx: i32, cy: i32, remote_w: u16, remote_h: u16) -> (i32, i32) {
        let rw = remote_w.max(1) as f64;
        let rh = remote_h.max(1) as f64;
        let nx = ((cx - self.left) as f64 / self.width.max(1) as f64).clamp(0.0, 1.0);
        let ny = ((cy - self.top) as f64 / self.height.max(1) as f64).clamp(0.0, 1.0);
        let rx = (nx * (rw - 1.0)).round() as i32;
        let ry = (ny * (rh - 1.0)).round() as i32;
        (rx, ry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::usb_hid_to_win_scancode;

    #[test]
    fn scancode_roundtrips_with_host_hid_table() {
        let samples = [
            0x04, 0x06, 0x19, 0x1E, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x3A, 0x45, 0x4F, 0x50, 0x51,
            0x52, 0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7,
        ];
        for hid in samples {
            let (sc, ext) = usb_hid_to_win_scancode(hid).unwrap();
            assert_eq!(win_scancode_to_usb_hid(sc, ext), Some(hid));
        }
    }

    #[test]
    fn swaps_ctrl_and_cmd_only_for_macos() {
        assert_eq!(remap_hid_for_host(0xE0, HostOs::MacOs, true), 0xE3);
        assert_eq!(remap_hid_for_host(0xE3, HostOs::MacOs, true), 0xE0);
        assert_eq!(remap_hid_for_host(0xE0, HostOs::MacOs, false), 0xE0);
        assert_eq!(remap_hid_for_host(0xE0, HostOs::Windows, true), 0xE0);
    }

    #[test]
    fn viewport_fit_and_mapping() {
        let vp = ViewportRect::fit(1600, 1000, 1920, 1080);
        assert_eq!(vp.width, 1600);
        assert_eq!(vp.height, 900);
        assert_eq!(vp.top, 50);
        assert_eq!(vp.map_client_to_remote(0, 50, 1920, 1080), (0, 0));
        assert_eq!(vp.map_client_to_remote(1600, 950, 1920, 1080), (1919, 1079));
    }
}
