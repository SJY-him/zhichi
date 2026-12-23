import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

/// Injects remote mouse, wheel, keyboard, and clipboard events into macOS.
/// Translates encoded video pixel coordinates to logical CGDisplay points and maps
/// USB HID usage codes (Page 0x07) to macOS virtual key codes with modifier tracking.
final class MacInputInjector {
    private let queue = DispatchQueue(label: "com.zhichi.mac.input", qos: .userInteractive)
    private let eventSource: CGEventSource?
    private let moveLock = NSLock()
    private var pendingAbsMove: (Int32, Int32)?
    private var pendingRelMove: (Int32, Int32) = (0, 0)
    private var hasPendingRelMove = false
    private var moveScheduled = false

    private var targetDisplayID: CGDirectDisplayID?
    private var videoWidth: Double = 1920
    private var videoHeight: Double = 1080
    private var cursorPoint: CGPoint = .zero
    private var hasCursorPoint = false
    private var deltaRemX: Double = 0
    private var deltaRemY: Double = 0

    private var pressedButtons: Set<MacProto.MouseButton> = []
    private var pressedKeys: Set<UInt16> = [] // USB HID codes
    private var activeModifiers: CGEventFlags = []
    private var capsLockOn = false

    // Double/triple click detection for native macOS double-click behavior
    private var lastClickButton: MacProto.MouseButton?
    private var lastClickTime: TimeInterval = 0
    private var lastClickPoint: CGPoint = .zero
    private var clickCount: Int64 = 1

    // Clipboard sync state (serialized on main queue for NSPasteboard)
    private var lastClipboardHash: Data?
    private var lastChangeCount: Int = 0

    init() {
        let src = CGEventSource(stateID: .hidSystemState)
        // Eliminate macOS 250ms synthetic-input suppression delay so pointer motion stays snappy.
        src?.localEventsSuppressionInterval = 0.0
        self.eventSource = src
    }

    func updateVideoSize(width: UInt16, height: UInt16, displayID: CGDirectDisplayID? = nil) {
        queue.async { [weak self] in
            self?.videoWidth = max(1, Double(width))
            self?.videoHeight = max(1, Double(height))
            if let displayID {
                self?.targetDisplayID = displayID
            }
        }
    }

    func mouseMoveAbsolute(x: Int32, y: Int32) {
        moveLock.lock()
        pendingAbsMove = (x, y)
        pendingRelMove = (0, 0)
        hasPendingRelMove = false
        let shouldSchedule = !moveScheduled
        moveScheduled = true
        moveLock.unlock()

        guard shouldSchedule else { return }
        queue.async { [weak self] in
            self?.flushPendingMoves()
        }
    }

    private func flushPendingMoves() {
        moveLock.lock()
        let nextAbs = pendingAbsMove
        pendingAbsMove = nil
        let nextRel = hasPendingRelMove ? pendingRelMove : nil
        pendingRelMove = (0, 0)
        hasPendingRelMove = false
        moveScheduled = false
        moveLock.unlock()

        if let (x, y) = nextAbs {
            let bounds = CGDisplayBounds(self.targetDisplayID ?? CGMainDisplayID())
            let nx = max(0.0, min(1.0, Double(x) / max(1.0, self.videoWidth - 1.0)))
            let ny = max(0.0, min(1.0, Double(y) / max(1.0, self.videoHeight - 1.0)))
            let pt = CGPoint(
                x: bounds.origin.x + nx * max(1.0, bounds.width - 1.0),
                y: bounds.origin.y + ny * max(1.0, bounds.height - 1.0)
            )
            var deltaX: Int64 = 0
            var deltaY: Int64 = 0
            if self.hasCursorPoint {
                self.deltaRemX += Double(pt.x - self.cursorPoint.x)
                self.deltaRemY += Double(pt.y - self.cursorPoint.y)
                deltaX = Int64(self.deltaRemX.rounded(.towardZero))
                deltaY = Int64(self.deltaRemY.rounded(.towardZero))
                self.deltaRemX -= Double(deltaX)
                self.deltaRemY -= Double(deltaY)
            } else {
                self.hasCursorPoint = true
            }
            self.cursorPoint = pt
            self.postPointerMove(to: pt, deltaX: deltaX, deltaY: deltaY)
        }

        if let (dx, dy) = nextRel, dx != 0 || dy != 0 {
            let bounds = CGDisplayBounds(self.targetDisplayID ?? CGMainDisplayID())
            if !self.hasCursorPoint {
                self.cursorPoint = CGEvent(source: nil)?.location ?? CGPoint(x: bounds.midX, y: bounds.midY)
                self.hasCursorPoint = true
            }
            let scaleX = bounds.width / max(1.0, self.videoWidth)
            let scaleY = bounds.height / max(1.0, self.videoHeight)
            let fdx = Double(dx) * scaleX
            let fdy = Double(dy) * scaleY
            self.deltaRemX += fdx
            self.deltaRemY += fdy
            let deltaX = Int64(self.deltaRemX.rounded(.towardZero))
            let deltaY = Int64(self.deltaRemY.rounded(.towardZero))
            self.deltaRemX -= Double(deltaX)
            self.deltaRemY -= Double(deltaY)

            let nx = max(bounds.minX, min(bounds.maxX - 1, self.cursorPoint.x + fdx))
            let ny = max(bounds.minY, min(bounds.maxY - 1, self.cursorPoint.y + fdy))
            let pt = CGPoint(x: nx, y: ny)
            self.cursorPoint = pt
            self.postPointerMove(to: pt, deltaX: deltaX, deltaY: deltaY)
        }
    }

    func mouseMoveRelative(dx: Int16, dy: Int16) {
        guard dx != 0 || dy != 0 else { return }
        moveLock.lock()
        pendingRelMove.0 = pendingRelMove.0 &+ Int32(dx)
        pendingRelMove.1 = pendingRelMove.1 &+ Int32(dy)
        hasPendingRelMove = true
        let shouldSchedule = !moveScheduled
        moveScheduled = true
        moveLock.unlock()

        guard shouldSchedule else { return }
        queue.async { [weak self] in
            self?.flushPendingMoves()
        }
    }

    func mouseButton(_ button: MacProto.MouseButton, down: Bool) {
        queue.async { [weak self] in
            guard let self else { return }
            self.flushPendingMoves()
            let pt = self.hasCursorPoint ? self.cursorPoint : (CGEvent(source: nil)?.location ?? .zero)
            self.cursorPoint = pt
            self.hasCursorPoint = true
            self.deltaRemX = 0
            self.deltaRemY = 0

            if down {
                self.pressedButtons.insert(button)
                let now = ProcessInfo.processInfo.systemUptime
                let dist = hypot(pt.x - self.lastClickPoint.x, pt.y - self.lastClickPoint.y)
                if self.lastClickButton == button && (now - self.lastClickTime) < 0.45 && dist < 8.0 {
                    self.clickCount = min(3, self.clickCount + 1)
                } else {
                    self.clickCount = 1
                }
                self.lastClickButton = button
                self.lastClickTime = now
                self.lastClickPoint = pt
            } else {
                self.pressedButtons.remove(button)
            }

            let (eventType, cgButton, buttonNumber) = Self.mapMouseButton(button, down: down)
            if let ev = CGEvent(mouseEventSource: self.eventSource, mouseType: eventType, mouseCursorPosition: pt, mouseButton: cgButton) {
                ev.flags = self.activeModifiers
                ev.setIntegerValueField(.mouseEventClickState, value: self.clickCount)
                if let buttonNumber {
                    ev.setIntegerValueField(.mouseEventButtonNumber, value: buttonNumber)
                }
                ev.post(tap: .cghidEventTap)
            }
        }
    }

    func mouseWheel(dx: Int16, dy: Int16) {
        queue.async { [weak self] in
            guard let self else { return }
            // Windows sends multiples of WHEEL_DELTA (120). Scale to natural macOS pixels.
            let pixelY = Int32((Double(dy) / 120.0 * 36.0).rounded())
            let pixelX = Int32((Double(dx) / 120.0 * 36.0).rounded())
            guard pixelX != 0 || pixelY != 0 else { return }
            if let ev = CGEvent(
                scrollWheelEvent2Source: self.eventSource,
                units: .pixel,
                wheelCount: 2,
                wheel1: pixelY,
                wheel2: pixelX,
                wheel3: 0
            ) {
                ev.flags = self.activeModifiers
                ev.post(tap: .cghidEventTap)
            }
        }
    }

    func keyEvent(usbHid: UInt16, down: Bool) {
        queue.async { [weak self] in
            guard let self else { return }
            guard let keyCode = Self.usbHidToCGKeyCode(usbHid) else { return }

            if usbHid == 0x39 {
                // CapsLock toggles alpha-shift state on press and emits flagsChanged.
                if down {
                    self.capsLockOn.toggle()
                }
                self.recomputeActiveModifiers()
                if let ev = CGEvent(keyboardEventSource: self.eventSource, virtualKey: keyCode, keyDown: down) {
                    ev.type = .flagsChanged
                    ev.flags = self.activeModifiers
                    ev.post(tap: .cghidEventTap)
                }
                return
            }

            if down {
                self.pressedKeys.insert(usbHid)
            } else {
                self.pressedKeys.remove(usbHid)
            }

            if Self.isModifierHid(usbHid) {
                self.recomputeActiveModifiers()
                if let ev = CGEvent(keyboardEventSource: self.eventSource, virtualKey: keyCode, keyDown: down) {
                    ev.type = .flagsChanged
                    ev.flags = self.activeModifiers
                    ev.post(tap: .cghidEventTap)
                }
                return
            }

            if let ev = CGEvent(keyboardEventSource: self.eventSource, virtualKey: keyCode, keyDown: down) {
                var flags = self.activeModifiers
                flags.formUnion(Self.extraFlags(for: usbHid))
                ev.flags = flags
                ev.post(tap: .cghidEventTap)
            }
        }
    }

    func releaseAll() {
        queue.async { [weak self] in
            guard let self else { return }
            let pt = self.cursorPoint
            for button in self.pressedButtons {
                let (eventType, cgButton, buttonNumber) = Self.mapMouseButton(button, down: false)
                if let ev = CGEvent(mouseEventSource: self.eventSource, mouseType: eventType, mouseCursorPosition: pt, mouseButton: cgButton) {
                    if let buttonNumber {
                        ev.setIntegerValueField(.mouseEventButtonNumber, value: buttonNumber)
                    }
                    ev.post(tap: .cghidEventTap)
                }
            }
            self.pressedButtons.removeAll()

            let nonModKeys = self.pressedKeys.filter { !Self.isModifierHid($0) }
            let modKeys = self.pressedKeys.filter { Self.isModifierHid($0) }
            self.pressedKeys.removeAll()
            self.recomputeActiveModifiers()

            for hid in nonModKeys {
                if let code = Self.usbHidToCGKeyCode(hid),
                   let ev = CGEvent(keyboardEventSource: self.eventSource, virtualKey: code, keyDown: false) {
                    ev.flags = self.activeModifiers
                    ev.post(tap: .cghidEventTap)
                }
            }
            for hid in modKeys {
                if let code = Self.usbHidToCGKeyCode(hid),
                   let ev = CGEvent(keyboardEventSource: self.eventSource, virtualKey: code, keyDown: false) {
                    ev.type = .flagsChanged
                    ev.flags = self.activeModifiers
                    ev.post(tap: .cghidEventTap)
                }
            }
        }
    }

    // MARK: - Clipboard

    enum ClipboardUpdate {
        case text(String)
        case image(Data)
    }

    func resetClipboardTracking() {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let pb = NSPasteboard.general
            self.lastChangeCount = pb.changeCount
            if let text = pb.string(forType: .string) {
                self.lastClipboardHash = MacProto.sha256(Data(text.utf8))
            } else if let png = Self.readPasteboardPNG(pb) {
                self.lastClipboardHash = MacProto.sha256(png)
            } else {
                self.lastClipboardHash = nil
            }
        }
    }

    func setClipboardText(_ text: String) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(text, forType: .string)
            self.lastChangeCount = pb.changeCount
            self.lastClipboardHash = MacProto.sha256(Data(text.utf8))
        }
    }

    func setClipboardImage(_ pngData: Data) {
        guard !pngData.isEmpty, pngData.count <= MacProto.maxClipboardImage else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setData(pngData, forType: .png)
            if let img = NSImage(data: pngData), let tiff = img.tiffRepresentation {
                pb.setData(tiff, forType: .tiff)
            }
            self.lastChangeCount = pb.changeCount
            self.lastClipboardHash = MacProto.sha256(pngData)
        }
    }

    func pollClipboard(completion: @escaping (ClipboardUpdate) -> Void) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let pb = NSPasteboard.general
            let currentCount = pb.changeCount
            guard currentCount != self.lastChangeCount else { return }
            self.lastChangeCount = currentCount
            if let text = pb.string(forType: .string), !text.isEmpty, text.utf8.count <= 256 * 1024 {
                let hash = MacProto.sha256(Data(text.utf8))
                guard hash != self.lastClipboardHash else { return }
                self.lastClipboardHash = hash
                completion(.text(text))
                return
            }
            if let png = Self.readPasteboardPNG(pb), !png.isEmpty, png.count <= MacProto.maxClipboardImage {
                let hash = MacProto.sha256(png)
                guard hash != self.lastClipboardHash else { return }
                self.lastClipboardHash = hash
                completion(.image(png))
            }
        }
    }

    private static func readPasteboardPNG(_ pb: NSPasteboard) -> Data? {
        if let png = pb.data(forType: .png), !png.isEmpty {
            return png
        }
        if let tiff = pb.data(forType: .tiff),
           let rep = NSBitmapImageRep(data: tiff),
           let png = rep.representation(using: .png, properties: [:]) {
            return png
        }
        return nil
    }

    // MARK: - Helpers

    private func postPointerMove(to pt: CGPoint, deltaX: Int64, deltaY: Int64) {
        let moveType: CGEventType
        let cgButton: CGMouseButton
        var buttonNumber: Int64? = nil
        if pressedButtons.contains(.left) {
            moveType = .leftMouseDragged
            cgButton = .left
        } else if pressedButtons.contains(.right) {
            moveType = .rightMouseDragged
            cgButton = .right
        } else if pressedButtons.contains(.middle) {
            moveType = .otherMouseDragged
            cgButton = .center
            buttonNumber = 2
        } else if pressedButtons.contains(.back) {
            moveType = .otherMouseDragged
            cgButton = .center
            buttonNumber = 3
        } else if pressedButtons.contains(.forward) {
            moveType = .otherMouseDragged
            cgButton = .center
            buttonNumber = 4
        } else {
            moveType = .mouseMoved
            cgButton = .left
        }

        if let ev = CGEvent(mouseEventSource: eventSource, mouseType: moveType, mouseCursorPosition: pt, mouseButton: cgButton) {
            ev.flags = activeModifiers
            if deltaX != 0 {
                ev.setIntegerValueField(.mouseEventDeltaX, value: deltaX)
            }
            if deltaY != 0 {
                ev.setIntegerValueField(.mouseEventDeltaY, value: deltaY)
            }
            if let buttonNumber {
                ev.setIntegerValueField(.mouseEventButtonNumber, value: buttonNumber)
            }
            ev.post(tap: .cghidEventTap)
        }
    }

    private static func mapMouseButton(_ button: MacProto.MouseButton, down: Bool) -> (CGEventType, CGMouseButton, Int64?) {
        switch button {
        case .left:
            return (down ? .leftMouseDown : .leftMouseUp, .left, nil)
        case .right:
            return (down ? .rightMouseDown : .rightMouseUp, .right, nil)
        case .middle:
            return (down ? .otherMouseDown : .otherMouseUp, .center, 2)
        case .back:
            return (down ? .otherMouseDown : .otherMouseUp, .center, 3)
        case .forward:
            return (down ? .otherMouseDown : .otherMouseUp, .center, 4)
        }
    }

    private static func isModifierHid(_ usbHid: UInt16) -> Bool {
        (0xE0...0xE7).contains(usbHid)
    }

    /// Recomputes combined Quartz + device-side modifier flags from independent left/right keys.
    private func recomputeActiveModifiers() {
        var raw: UInt64 = 0
        if capsLockOn {
            raw |= CGEventFlags.maskAlphaShift.rawValue
        }
        if pressedKeys.contains(0xE0) {
            raw |= CGEventFlags.maskControl.rawValue | 0x0000_0001 // NX_DEVICELCTLKEYMASK
        }
        if pressedKeys.contains(0xE4) {
            raw |= CGEventFlags.maskControl.rawValue | 0x0000_2000 // NX_DEVICERCTLKEYMASK
        }
        if pressedKeys.contains(0xE1) {
            raw |= CGEventFlags.maskShift.rawValue | 0x0000_0002 // NX_DEVICELSHIFTKEYMASK
        }
        if pressedKeys.contains(0xE5) {
            raw |= CGEventFlags.maskShift.rawValue | 0x0000_0004 // NX_DEVICERSHIFTKEYMASK
        }
        if pressedKeys.contains(0xE2) {
            raw |= CGEventFlags.maskAlternate.rawValue | 0x0000_0020 // NX_DEVICELALTKEYMASK
        }
        if pressedKeys.contains(0xE6) {
            raw |= CGEventFlags.maskAlternate.rawValue | 0x0000_0040 // NX_DEVICERALTKEYMASK
        }
        if pressedKeys.contains(0xE3) {
            raw |= CGEventFlags.maskCommand.rawValue | 0x0000_0008 // NX_DEVICELCMDKEYMASK
        }
        if pressedKeys.contains(0xE7) {
            raw |= CGEventFlags.maskCommand.rawValue | 0x0000_0010 // NX_DEVICERCMDKEYMASK
        }
        activeModifiers = CGEventFlags(rawValue: raw)
    }

    /// Hardware Mac keyboards attach NumericPad and/or SecondaryFn flags to arrows, F-keys,
    /// navigation keys, and keypad keys; macOS system shortcuts rely on these flags.
    private static func extraFlags(for usbHid: UInt16) -> CGEventFlags {
        switch usbHid {
        case 0x4F...0x52:
            return [.maskNumericPad, .maskSecondaryFn]
        case 0x3A...0x45, 0x49...0x4E:
            return .maskSecondaryFn
        case 0x54...0x63:
            return .maskNumericPad
        default:
            return []
        }
    }

    /// Maps USB HID Keyboard/Keypad usage code (Page 0x07) to Carbon virtual key code (CGKeyCode).
    static func usbHidToCGKeyCode(_ usbHid: UInt16) -> CGKeyCode? {
        switch usbHid {
        // Letters A..Z
        case 0x04: return 0x00 // A
        case 0x05: return 0x0B // B
        case 0x06: return 0x08 // C
        case 0x07: return 0x02 // D
        case 0x08: return 0x0E // E
        case 0x09: return 0x03 // F
        case 0x0A: return 0x05 // G
        case 0x0B: return 0x04 // H
        case 0x0C: return 0x22 // I
        case 0x0D: return 0x26 // J
        case 0x0E: return 0x28 // K
        case 0x0F: return 0x25 // L
        case 0x10: return 0x2E // M
        case 0x11: return 0x2D // N
        case 0x12: return 0x1F // O
        case 0x13: return 0x23 // P
        case 0x14: return 0x0C // Q
        case 0x15: return 0x0F // R
        case 0x16: return 0x01 // S
        case 0x17: return 0x11 // T
        case 0x18: return 0x20 // U
        case 0x19: return 0x09 // V
        case 0x1A: return 0x0D // W
        case 0x1B: return 0x07 // X
        case 0x1C: return 0x10 // Y
        case 0x1D: return 0x06 // Z

        // Numbers 1..0
        case 0x1E: return 0x12 // 1
        case 0x1F: return 0x13 // 2
        case 0x20: return 0x14 // 3
        case 0x21: return 0x15 // 4
        case 0x22: return 0x17 // 5
        case 0x23: return 0x16 // 6
        case 0x24: return 0x1A // 7
        case 0x25: return 0x1C // 8
        case 0x26: return 0x19 // 9
        case 0x27: return 0x1D // 0

        // Core keys
        case 0x28: return 0x24 // Return
        case 0x29: return 0x35 // Escape
        case 0x2A: return 0x33 // Backspace (Delete)
        case 0x2B: return 0x30 // Tab
        case 0x2C: return 0x31 // Space
        case 0x2D: return 0x1B // -
        case 0x2E: return 0x18 // =
        case 0x2F: return 0x21 // [
        case 0x30: return 0x1E // ]
        case 0x31, 0x32: return 0x2A // \
        case 0x33: return 0x29 // ;
        case 0x34: return 0x27 // '
        case 0x35: return 0x32 // `
        case 0x36: return 0x2B // ,
        case 0x37: return 0x2F // .
        case 0x38: return 0x2C // /
        case 0x39: return 0x39 // CapsLock

        // Function F1..F12
        case 0x3A: return 0x7A // F1
        case 0x3B: return 0x78 // F2
        case 0x3C: return 0x63 // F3
        case 0x3D: return 0x76 // F4
        case 0x3E: return 0x60 // F5
        case 0x3F: return 0x61 // F6
        case 0x40: return 0x62 // F7
        case 0x41: return 0x64 // F8
        case 0x42: return 0x65 // F9
        case 0x43: return 0x6D // F10
        case 0x44: return 0x67 // F11
        case 0x45: return 0x6F // F12

        // Navigation
        case 0x49: return 0x72 // Insert / Help
        case 0x4A: return 0x73 // Home
        case 0x4B: return 0x74 // PageUp
        case 0x4C: return 0x75 // Forward Delete
        case 0x4D: return 0x77 // End
        case 0x4E: return 0x79 // PageDown
        case 0x4F: return 0x7C // Right
        case 0x50: return 0x7B // Left
        case 0x51: return 0x7D // Down
        case 0x52: return 0x7E // Up

        // Keypad (Numpad)
        case 0x54: return 0x4B // Keypad /
        case 0x55: return 0x43 // Keypad *
        case 0x56: return 0x4E // Keypad -
        case 0x57: return 0x45 // Keypad +
        case 0x58: return 0x4C // Keypad Enter
        case 0x59: return 0x53 // Keypad 1
        case 0x5A: return 0x54 // Keypad 2
        case 0x5B: return 0x55 // Keypad 3
        case 0x5C: return 0x56 // Keypad 4
        case 0x5D: return 0x57 // Keypad 5
        case 0x5E: return 0x58 // Keypad 6
        case 0x5F: return 0x59 // Keypad 7
        case 0x60: return 0x5B // Keypad 8
        case 0x61: return 0x5C // Keypad 9
        case 0x62: return 0x52 // Keypad 0
        case 0x63: return 0x41 // Keypad .

        // Modifiers
        case 0xE0: return 0x3B // Left Control
        case 0xE1: return 0x38 // Left Shift
        case 0xE2: return 0x3A // Left Option (Alt)
        case 0xE3: return 0x37 // Left Command (Win/Meta)
        case 0xE4: return 0x3E // Right Control
        case 0xE5: return 0x3C // Right Shift
        case 0xE6: return 0x3D // Right Option
        case 0xE7: return 0x36 // Right Command
        default: return nil
        }
    }
}
