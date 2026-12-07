import SwiftUI
import UIKit

// MARK: - Keyboard Avoidance Geometry (Caret + IME Candidate Clearance)

/// Filters out bogus `(0, 0)` dummy carets emitted by Electron/Chromium/Qt apps
/// when the user just tapped a textbox far lower on the screen.
func isPlausibleRemoteCaretRect(
    _ caretRect: CGRect,
    recentTapPoint: CGPoint?,
    timeSinceTap: TimeInterval?
) -> Bool {
    guard caretRect.width >= 0, caretRect.height > 0 else { return false }
    if caretRect.minX == 0 && caretRect.minY == 0 && caretRect.maxX == 0 && caretRect.maxY == 0 {
        return false
    }
    if let tap = recentTapPoint, let dt = timeSinceTap, dt >= 0 && dt <= 8.0 {
        let looksLikeOriginDummy = caretRect.minY <= 24 && caretRect.minX <= 24 && caretRect.height <= 48
        if looksLikeOriginDummy && abs(tap.y - caretRect.maxY) > 320 {
            return false
        }
    }
    return true
}

/// Computes the Metal canvas `panOffset` needed to keep `targetRemoteRect` — plus
/// Chinese IME candidate popup clearance below it — visible above the bottom keyboard.
func computeKeyboardAvoidancePanOffset(
    basePan: CGPoint,
    effScale: CGFloat,
    baseOrigin: CGPoint,
    viewportSize: CGSize,
    keyboardHeight: CGFloat,
    targetRemoteRect: CGRect,
    bottomMargin: CGFloat = 120.0,
    imeCandidateRemoteHeight: CGFloat = 220.0,
    topMargin: CGFloat = 16.0,
    horizontalMargin: CGFloat = 24.0
) -> CGPoint {
    guard effScale > 0, viewportSize.width > 0, viewportSize.height > 0 else {
        return basePan
    }

    let keyboardTopY = max(topMargin + 40.0, min(viewportSize.height, viewportSize.height - keyboardHeight))
    let availableAbove = max(60.0, min(2000.0, keyboardTopY - topMargin))
    let imeSpaceScreen = imeCandidateRemoteHeight * effScale + 20.0
    let rawBottomMargin = max(bottomMargin, imeSpaceScreen)
    let maxSafeMargin = max(40.0, min(240.0, availableAbove * 0.48))
    let effectiveBottomMargin = min(rawBottomMargin, maxSafeMargin)
    let allowedMaxBottomY = keyboardTopY - effectiveBottomMargin

    let baseTopScreenY = baseOrigin.y + targetRemoteRect.minY * effScale
    let baseBottomScreenY = baseOrigin.y + targetRemoteRect.maxY * effScale

    var nextY = basePan.y
    if baseBottomScreenY > allowedMaxBottomY {
        var shiftY = allowedMaxBottomY - baseBottomScreenY // negative = pan upward
        let shiftedTopY = baseTopScreenY + shiftY
        if shiftedTopY < topMargin {
            let maxUpWithoutClippingTop = topMargin - baseTopScreenY
            let boxScreenH = abs(targetRemoteRect.height * effScale)
            if boxScreenH <= (allowedMaxBottomY - topMargin) {
                shiftY = max(shiftY, maxUpWithoutClippingTop)
            }
        }
        nextY = basePan.y + shiftY
    }

    var nextX = basePan.x
    let baseCenterX = baseOrigin.x + targetRemoteRect.midX * effScale
    if baseCenterX < horizontalMargin {
        nextX = basePan.x + (horizontalMargin - baseCenterX)
    } else if baseCenterX > viewportSize.width - horizontalMargin {
        nextX = basePan.x - (baseCenterX - (viewportSize.width - horizontalMargin))
    }

    return CGPoint(x: nextX, y: nextY)
}

// MARK: - Keyboard Spec & Multi-Touch Controller

enum NativeModifierKind: Hashable {
    case ctrl
    case shift
    case alt
    case meta
}

enum ModifierLatchState: Equatable {
    case off
    case held
    case oneShot
    case locked
}

struct NativeKeySpec: Identifiable {
    let id: String
    let label: String
    let shiftLabel: String?
    let usbHid: UInt16
    let flex: CGFloat
    let modifier: NativeModifierKind?
    let repeatable: Bool
    let isCapsLock: Bool

    init(
        id: String,
        label: String,
        usbHid: UInt16,
        shiftLabel: String? = nil,
        flex: CGFloat = 1.0,
        modifier: NativeModifierKind? = nil,
        repeatable: Bool = false,
        isCapsLock: Bool = false
    ) {
        self.id = id
        self.label = label
        self.shiftLabel = shiftLabel
        self.usbHid = usbHid
        self.flex = flex
        self.modifier = modifier
        self.repeatable = repeatable
        self.isCapsLock = isCapsLock
    }

    var isModifier: Bool { modifier != nil }
}

struct NativeShortcutCombo: Identifiable {
    let id: String
    let label: String
    let usbHids: [UInt16]
}

final class NativeKeyboardController: ObservableObject {
    @Published var showNavPage: Bool = false
    @Published var capsLockActive: Bool = false
    @Published private(set) var pressedIds: Set<String> = []
    @Published private(set) var modifierStates: [NativeModifierKind: ModifierLatchState] = [
        .ctrl: .off,
        .shift: .off,
        .alt: .off,
        .meta: .off,
    ]

    var onKeyEvent: ((UInt16, Bool) -> Void)?
    private var activeModifierHid: [NativeModifierKind: UInt16] = [:]
    private var modifierTouchDownTime: [String: Date] = [:]
    private var modifierLastTapTime: [NativeModifierKind: Date] = [:]
    private var modifierUsedWithOtherKey: Set<NativeModifierKind> = []
    private var activeRegularKeys: [String: UInt16] = [:]
    private var repeatDelayItems: [String: DispatchWorkItem] = [:]
    private var repeatTimers: [String: Timer] = [:]

    init(sendKey: ((UInt16, Bool) -> Void)? = nil) {
        self.onKeyEvent = sendKey
    }

    private func sendKey(_ hid: UInt16, _ down: Bool) {
        onKeyEvent?(hid, down)
    }

    deinit {
        releaseAllKeys()
    }

    var shiftVisuallyActive: Bool {
        let st = modifierStates[.shift] ?? .off
        return st != .off || capsLockActive
    }

    func modifierState(_ kind: NativeModifierKind) -> ModifierLatchState {
        modifierStates[kind] ?? .off
    }

    func keyDown(_ spec: NativeKeySpec) {
        if let mod = spec.modifier {
            handleModifierDown(spec, kind: mod)
            return
        }

        // Mark currently held modifiers as used in a chord so release won't toggle oneShot
        for (kind, st) in modifierStates where st == .held {
            modifierUsedWithOtherKey.insert(kind)
        }

        if spec.isCapsLock {
            capsLockActive.toggle()
        }

        pressedIds.insert(spec.id)
        activeRegularKeys[spec.id] = spec.usbHid
        sendKey(spec.usbHid, true)

        if spec.repeatable {
            scheduleRepeat(for: spec)
        }
    }

    func keyUp(_ spec: NativeKeySpec) {
        if let mod = spec.modifier {
            handleModifierUp(spec, kind: mod)
            return
        }

        cancelRepeat(for: spec.id)
        pressedIds.remove(spec.id)
        if let hid = activeRegularKeys.removeValue(forKey: spec.id) {
            sendKey(hid, false)
        }

        // Release any one-shot modifiers after a regular key completes
        consumeOneShotModifiers()
    }

    func triggerShortcut(_ combo: NativeShortcutCombo) {
        releaseOneShotAndHeldModifiers()
        for hid in combo.usbHids {
            sendKey(hid, true)
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.045) { [weak self] in
            guard let self else { return }
            for hid in combo.usbHids.reversed() {
                self.sendKey(hid, false)
            }
        }
    }

    func releaseAllKeys() {
        for (_, item) in repeatDelayItems { item.cancel() }
        repeatDelayItems.removeAll()
        for (_, timer) in repeatTimers { timer.invalidate() }
        repeatTimers.removeAll()

        for (_, hid) in activeRegularKeys {
            sendKey(hid, false)
        }
        activeRegularKeys.removeAll()
        pressedIds.removeAll()

        for (kind, hid) in activeModifierHid {
            sendKey(hid, false)
            modifierStates[kind] = .off
        }
        activeModifierHid.removeAll()
        modifierTouchDownTime.removeAll()
        modifierUsedWithOtherKey.removeAll()
    }

    private func handleModifierDown(_ spec: NativeKeySpec, kind: NativeModifierKind) {
        pressedIds.insert(spec.id)
        modifierTouchDownTime[spec.id] = Date()
        modifierUsedWithOtherKey.remove(kind)

        let current = modifierStates[kind] ?? .off
        if current == .off {
            modifierStates[kind] = .held
            activeModifierHid[kind] = spec.usbHid
            sendKey(spec.usbHid, true)
        }
    }

    private func handleModifierUp(_ spec: NativeKeySpec, kind: NativeModifierKind) {
        pressedIds.remove(spec.id)
        let downAt = modifierTouchDownTime.removeValue(forKey: spec.id) ?? .distantPast
        let duration = Date().timeIntervalSince(downAt)
        let current = modifierStates[kind] ?? .off
        let usedInChord = modifierUsedWithOtherKey.remove(kind) != nil

        if usedInChord || duration >= 0.30 {
            // Pure hold-and-release chord
            if current == .held {
                if let hid = activeModifierHid.removeValue(forKey: kind) {
                    sendKey(hid, false)
                }
                modifierStates[kind] = .off
            }
            return
        }

        // Quick tap transitions: off/held -> oneShot; double-tap -> locked; locked -> off
        let now = Date()
        let prevTap = modifierLastTapTime[kind] ?? .distantPast
        let isDoubleTap = now.timeIntervalSince(prevTap) < 0.36
        modifierLastTapTime[kind] = now

        switch current {
        case .held:
            // First quick tap: keep key logically down as oneShot
            modifierStates[kind] = .oneShot
        case .oneShot:
            if isDoubleTap {
                modifierStates[kind] = .locked
            } else {
                if let hid = activeModifierHid.removeValue(forKey: kind) {
                    sendKey(hid, false)
                }
                modifierStates[kind] = .off
            }
        case .locked:
            if let hid = activeModifierHid.removeValue(forKey: kind) {
                sendKey(hid, false)
            }
            modifierStates[kind] = .off
        case .off:
            break
        }
    }

    private func consumeOneShotModifiers() {
        for (kind, st) in modifierStates where st == .oneShot {
            if let hid = activeModifierHid.removeValue(forKey: kind) {
                sendKey(hid, false)
            }
            modifierStates[kind] = .off
        }
    }

    private func releaseOneShotAndHeldModifiers() {
        for (kind, st) in modifierStates where st == .oneShot || st == .held {
            if let hid = activeModifierHid.removeValue(forKey: kind) {
                sendKey(hid, false)
            }
            modifierStates[kind] = .off
        }
    }

    private func scheduleRepeat(for spec: NativeKeySpec) {
        cancelRepeat(for: spec.id)
        let delayWork = DispatchWorkItem { [weak self] in
            guard let self, self.activeRegularKeys[spec.id] != nil else { return }
            let timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
                guard let self, self.activeRegularKeys[spec.id] != nil else { return }
                self.sendKey(spec.usbHid, false)
                self.sendKey(spec.usbHid, true)
            }
            self.repeatTimers[spec.id] = timer
        }
        repeatDelayItems[spec.id] = delayWork
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.38, execute: delayWork)
    }

    private func cancelRepeat(for id: String) {
        repeatDelayItems.removeValue(forKey: id)?.cancel()
        repeatTimers.removeValue(forKey: id)?.invalidate()
    }

    // MARK: - Key Rows & Shortcuts

    func shortcuts(for hostOs: ZhichiProto.HostOs) -> [NativeShortcutCombo] {
        let mod: UInt16 = hostOs == .macOS ? 0xE3 : 0xE0 // Cmd or Left Ctrl
        var list: [NativeShortcutCombo] = [
            NativeShortcutCombo(id: "copy", label: "复制", usbHids: [mod, 0x06]),
            NativeShortcutCombo(id: "paste", label: "粘贴", usbHids: [mod, 0x19]),
            NativeShortcutCombo(id: "undo", label: "撤销", usbHids: [mod, 0x1D]),
            NativeShortcutCombo(id: "all", label: "全选", usbHids: [mod, 0x04]),
            NativeShortcutCombo(id: "ime", label: "中/英", usbHids: [0xE1]), // Shift toggle
        ]
        if hostOs == .windows {
            list.append(NativeShortcutCombo(id: "alttab", label: "切换窗口", usbHids: [0xE2, 0x2B]))
            list.append(NativeShortcutCombo(id: "desktop", label: "桌面", usbHids: [0xE3, 0x07]))
            list.append(NativeShortcutCombo(id: "taskmgr", label: "任务管理", usbHids: [0xE0, 0xE1, 0x29]))
        } else {
            list.append(NativeShortcutCombo(id: "cmdtab", label: "切换应用", usbHids: [0xE3, 0x2B]))
            list.append(NativeShortcutCombo(id: "spotlight", label: "聚焦", usbHids: [0xE3, 0x2C]))
        }
        return list
    }

    var fnRow: [NativeKeySpec] {
        if showNavPage {
            return [
                NativeKeySpec(id: "esc", label: "Esc", usbHid: 0x29, flex: 1.15),
                NativeKeySpec(id: "ins", label: "Ins", usbHid: 0x49, flex: 1.0),
                NativeKeySpec(id: "del", label: "Del", usbHid: 0x4C, flex: 1.0, repeatable: true),
                NativeKeySpec(id: "home", label: "Home", usbHid: 0x4A, flex: 1.1),
                NativeKeySpec(id: "end", label: "End", usbHid: 0x4D, flex: 1.0),
                NativeKeySpec(id: "pgup", label: "PgUp", usbHid: 0x4B, flex: 1.1),
                NativeKeySpec(id: "pgdn", label: "PgDn", usbHid: 0x4E, flex: 1.1),
                NativeKeySpec(id: "prtsc", label: "PrtSc", usbHid: 0x46, flex: 1.15),
                NativeKeySpec(id: "pause", label: "Pause", usbHid: 0x48, flex: 1.15),
                NativeKeySpec(id: "menu", label: "Menu", usbHid: 0x65, flex: 1.15),
            ]
        } else {
            return [
                NativeKeySpec(id: "esc", label: "Esc", usbHid: 0x29, flex: 1.15),
                NativeKeySpec(id: "f1", label: "F1", usbHid: 0x3A),
                NativeKeySpec(id: "f2", label: "F2", usbHid: 0x3B),
                NativeKeySpec(id: "f3", label: "F3", usbHid: 0x3C),
                NativeKeySpec(id: "f4", label: "F4", usbHid: 0x3D),
                NativeKeySpec(id: "f5", label: "F5", usbHid: 0x3E),
                NativeKeySpec(id: "f6", label: "F6", usbHid: 0x3F),
                NativeKeySpec(id: "f7", label: "F7", usbHid: 0x40),
                NativeKeySpec(id: "f8", label: "F8", usbHid: 0x41),
                NativeKeySpec(id: "f9", label: "F9", usbHid: 0x42),
                NativeKeySpec(id: "f10", label: "F10", usbHid: 0x43),
                NativeKeySpec(id: "f11", label: "F11", usbHid: 0x44),
                NativeKeySpec(id: "f12", label: "F12", usbHid: 0x45),
                NativeKeySpec(id: "del_fn", label: "Del", usbHid: 0x4C, flex: 1.15, repeatable: true),
            ]
        }
    }

    var numberRow: [NativeKeySpec] {
        [
            NativeKeySpec(id: "grave", label: "`", usbHid: 0x35, shiftLabel: "~", repeatable: true),
            NativeKeySpec(id: "1", label: "1", usbHid: 0x1E, shiftLabel: "!", repeatable: true),
            NativeKeySpec(id: "2", label: "2", usbHid: 0x1F, shiftLabel: "@", repeatable: true),
            NativeKeySpec(id: "3", label: "3", usbHid: 0x20, shiftLabel: "#", repeatable: true),
            NativeKeySpec(id: "4", label: "4", usbHid: 0x21, shiftLabel: "$", repeatable: true),
            NativeKeySpec(id: "5", label: "5", usbHid: 0x22, shiftLabel: "%", repeatable: true),
            NativeKeySpec(id: "6", label: "6", usbHid: 0x23, shiftLabel: "^", repeatable: true),
            NativeKeySpec(id: "7", label: "7", usbHid: 0x24, shiftLabel: "&", repeatable: true),
            NativeKeySpec(id: "8", label: "8", usbHid: 0x25, shiftLabel: "*", repeatable: true),
            NativeKeySpec(id: "9", label: "9", usbHid: 0x26, shiftLabel: "(", repeatable: true),
            NativeKeySpec(id: "0", label: "0", usbHid: 0x27, shiftLabel: ")", repeatable: true),
            NativeKeySpec(id: "minus", label: "-", usbHid: 0x2D, shiftLabel: "_", repeatable: true),
            NativeKeySpec(id: "equal", label: "=", usbHid: 0x2E, shiftLabel: "+", repeatable: true),
            NativeKeySpec(id: "bksp", label: "⌫", usbHid: 0x2A, flex: 1.65, repeatable: true),
        ]
    }

    var qwertyRow: [NativeKeySpec] {
        [
            NativeKeySpec(id: "tab", label: "Tab", usbHid: 0x2B, flex: 1.45, repeatable: true),
            NativeKeySpec(id: "q", label: "q", usbHid: 0x14, shiftLabel: "Q", repeatable: true),
            NativeKeySpec(id: "w", label: "w", usbHid: 0x1A, shiftLabel: "W", repeatable: true),
            NativeKeySpec(id: "e", label: "e", usbHid: 0x08, shiftLabel: "E", repeatable: true),
            NativeKeySpec(id: "r", label: "r", usbHid: 0x15, shiftLabel: "R", repeatable: true),
            NativeKeySpec(id: "t", label: "t", usbHid: 0x17, shiftLabel: "T", repeatable: true),
            NativeKeySpec(id: "y", label: "y", usbHid: 0x1C, shiftLabel: "Y", repeatable: true),
            NativeKeySpec(id: "u", label: "u", usbHid: 0x18, shiftLabel: "U", repeatable: true),
            NativeKeySpec(id: "i", label: "i", usbHid: 0x0C, shiftLabel: "I", repeatable: true),
            NativeKeySpec(id: "o", label: "o", usbHid: 0x12, shiftLabel: "O", repeatable: true),
            NativeKeySpec(id: "p", label: "p", usbHid: 0x13, shiftLabel: "P", repeatable: true),
            NativeKeySpec(id: "lbr", label: "[", usbHid: 0x2F, shiftLabel: "{", repeatable: true),
            NativeKeySpec(id: "rbr", label: "]", usbHid: 0x30, shiftLabel: "}", repeatable: true),
            NativeKeySpec(id: "bslash", label: "\\", usbHid: 0x31, shiftLabel: "|", flex: 1.2, repeatable: true),
        ]
    }

    var homeRow: [NativeKeySpec] {
        [
            NativeKeySpec(id: "caps", label: "Caps", usbHid: 0x39, flex: 1.75, isCapsLock: true),
            NativeKeySpec(id: "a", label: "a", usbHid: 0x04, shiftLabel: "A", repeatable: true),
            NativeKeySpec(id: "s", label: "s", usbHid: 0x16, shiftLabel: "S", repeatable: true),
            NativeKeySpec(id: "d", label: "d", usbHid: 0x07, shiftLabel: "D", repeatable: true),
            NativeKeySpec(id: "f", label: "f", usbHid: 0x09, shiftLabel: "F", repeatable: true),
            NativeKeySpec(id: "g", label: "g", usbHid: 0x0A, shiftLabel: "G", repeatable: true),
            NativeKeySpec(id: "h", label: "h", usbHid: 0x0B, shiftLabel: "H", repeatable: true),
            NativeKeySpec(id: "j", label: "j", usbHid: 0x0D, shiftLabel: "J", repeatable: true),
            NativeKeySpec(id: "k", label: "k", usbHid: 0x0E, shiftLabel: "K", repeatable: true),
            NativeKeySpec(id: "l", label: "l", usbHid: 0x0F, shiftLabel: "L", repeatable: true),
            NativeKeySpec(id: "semi", label: ";", usbHid: 0x33, shiftLabel: ":", repeatable: true),
            NativeKeySpec(id: "quote", label: "'", usbHid: 0x34, shiftLabel: "\"", repeatable: true),
            NativeKeySpec(id: "enter", label: "Enter", usbHid: 0x28, flex: 1.9),
        ]
    }

    var shiftRow: [NativeKeySpec] {
        [
            NativeKeySpec(id: "lshift", label: "Shift", usbHid: 0xE1, flex: 2.15, modifier: .shift),
            NativeKeySpec(id: "z", label: "z", usbHid: 0x1D, shiftLabel: "Z", repeatable: true),
            NativeKeySpec(id: "x", label: "x", usbHid: 0x1B, shiftLabel: "X", repeatable: true),
            NativeKeySpec(id: "c", label: "c", usbHid: 0x06, shiftLabel: "C", repeatable: true),
            NativeKeySpec(id: "v", label: "v", usbHid: 0x19, shiftLabel: "V", repeatable: true),
            NativeKeySpec(id: "b", label: "b", usbHid: 0x05, shiftLabel: "B", repeatable: true),
            NativeKeySpec(id: "n", label: "n", usbHid: 0x11, shiftLabel: "N", repeatable: true),
            NativeKeySpec(id: "m", label: "m", usbHid: 0x10, shiftLabel: "M", repeatable: true),
            NativeKeySpec(id: "comma", label: ",", usbHid: 0x36, shiftLabel: "<", repeatable: true),
            NativeKeySpec(id: "dot", label: ".", usbHid: 0x37, shiftLabel: ">", repeatable: true),
            NativeKeySpec(id: "slash", label: "/", usbHid: 0x38, shiftLabel: "?", repeatable: true),
            NativeKeySpec(id: "up", label: "↑", usbHid: 0x52, flex: 1.05, repeatable: true),
            NativeKeySpec(id: "rshift", label: "Shift", usbHid: 0xE5, flex: 1.45, modifier: .shift),
        ]
    }

    func bottomRow(for hostOs: ZhichiProto.HostOs) -> [NativeKeySpec] {
        let metaLabel = hostOs == .macOS ? "Cmd" : "Win"
        let altLabel = hostOs == .macOS ? "Opt" : "Alt"
        return [
            NativeKeySpec(id: "lctrl", label: "Ctrl", usbHid: 0xE0, flex: 1.35, modifier: .ctrl),
            NativeKeySpec(id: "lmeta", label: metaLabel, usbHid: 0xE3, flex: 1.2, modifier: .meta),
            NativeKeySpec(id: "lalt", label: altLabel, usbHid: 0xE2, flex: 1.2, modifier: .alt),
            NativeKeySpec(id: "space", label: "", usbHid: 0x2C, flex: 5.4, repeatable: true),
            NativeKeySpec(id: "ralt", label: altLabel, usbHid: 0xE6, flex: 1.15, modifier: .alt),
            NativeKeySpec(id: "rctrl", label: "Ctrl", usbHid: 0xE4, flex: 1.15, modifier: .ctrl),
            NativeKeySpec(id: "left", label: "←", usbHid: 0x50, flex: 1.05, repeatable: true),
            NativeKeySpec(id: "down", label: "↓", usbHid: 0x51, flex: 1.05, repeatable: true),
            NativeKeySpec(id: "right", label: "→", usbHid: 0x4F, flex: 1.05, repeatable: true),
        ]
    }
}

// MARK: - True Multi-Touch UIKit Keycap Backing

private struct MultiTouchKeyTrigger: UIViewRepresentable {
    let onDown: () -> Void
    let onUp: () -> Void

    func makeUIView(context: Context) -> TouchTriggerView {
        let v = TouchTriggerView()
        v.onDown = onDown
        v.onUp = onUp
        return v
    }

    func updateUIView(_ uiView: TouchTriggerView, context: Context) {
        uiView.onDown = onDown
        uiView.onUp = onUp
    }

    final class TouchTriggerView: UIView {
        var onDown: (() -> Void)?
        var onUp: (() -> Void)?
        private var activeTouch: UITouch?

        override init(frame: CGRect) {
            super.init(frame: frame)
            backgroundColor = .clear
            isMultipleTouchEnabled = true
        }

        required init?(coder: NSCoder) { fatalError() }

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
            guard activeTouch == nil, let first = touches.first else { return }
            activeTouch = first
            onDown?()
        }

        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
            if let t = activeTouch, touches.contains(t) {
                activeTouch = nil
                onUp?()
            }
        }

        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
            if let t = activeTouch, touches.contains(t) {
                activeTouch = nil
                onUp?()
            }
        }
    }
}

// MARK: - Minimalist Monochrome Frosted-Glass Native Virtual Keyboard View

struct NativeVirtualKeyboardView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var controller: NativeKeyboardController
    let hostOs: ZhichiProto.HostOs
    let onDismiss: () -> Void

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    static func preferredHeight(for containerHeight: CGFloat) -> CGFloat {
        let target = containerHeight * 0.36
        return max(255, min(330, target))
    }

    var body: some View {
        VStack(spacing: 5) {
            utilityBar
                .frame(height: 32)

            GeometryReader { geo in
                let rowGap: CGFloat = 5
                let weights: [CGFloat] = [0.78, 1.0, 1.0, 1.0, 1.0, 1.02]
                let totalWeight = weights.reduce(CGFloat(0), +)
                let usableH = max(60, geo.size.height - rowGap * CGFloat(weights.count - 1))
                let rows: [[NativeKeySpec]] = [
                    controller.fnRow,
                    controller.numberRow,
                    controller.qwertyRow,
                    controller.homeRow,
                    controller.shiftRow,
                    controller.bottomRow(for: hostOs),
                ]

                VStack(spacing: rowGap) {
                    ForEach(0..<rows.count, id: \.self) { idx in
                        let rowH = max(1, usableH * (weights[idx] / totalWeight))
                        keyRow(rows[idx], width: max(1, geo.size.width), height: rowH)
                    }
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.top, 6)
        .padding(.bottom, 8)
        .background(.ultraThinMaterial)
        .background(palette.keyboardTint)
        .overlay(
            Rectangle()
                .frame(height: 0.6)
                .foregroundColor(palette.strongBorder),
            alignment: .top
        )
    }

    private var utilityBar: some View {
        HStack(spacing: 6) {
            Button {
                controller.showNavPage.toggle()
            } label: {
                Text(controller.showNavPage ? "F1-12" : "导航")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundColor(controller.showNavPage ? palette.accentForeground : palette.primaryText)
                    .padding(.horizontal, 10)
                    .frame(height: 28)
                    .background(controller.showNavPage ? palette.accentFill : palette.controlFill)
                    .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(controller.shortcuts(for: hostOs)) { item in
                        Button {
                            controller.triggerShortcut(item)
                        } label: {
                            Text(item.label)
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundColor(palette.primaryText)
                                .padding(.horizontal, 10)
                                .frame(height: 28)
                                .background(palette.controlFill)
                                .overlay(
                                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                                        .stroke(palette.border, lineWidth: 0.6)
                                )
                                .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                        }
                    }
                }
            }

            Button(action: onDismiss) {
                Image(systemName: "keyboard.chevron.compact.down")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundColor(palette.primaryText)
                    .frame(width: 36, height: 28)
                    .background(palette.controlFill)
                    .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
        }
    }

    private func keyRow(_ specs: [NativeKeySpec], width: CGFloat, height: CGFloat) -> some View {
        let spacing: CGFloat = 4.5
        let totalFlex = specs.reduce(CGFloat(0)) { $0 + $1.flex }
        let usableW = max(1, width - spacing * CGFloat(max(0, specs.count - 1)))
        return HStack(spacing: spacing) {
            ForEach(specs) { spec in
                keycap(spec)
                    .frame(width: usableW * (spec.flex / max(1, totalFlex)), height: height)
            }
        }
        .frame(width: width, height: height)
    }

    @ViewBuilder
    private func keycap(_ spec: NativeKeySpec) -> some View {
        let isPressed = controller.pressedIds.contains(spec.id)
        let modState = spec.modifier.map { controller.modifierState($0) } ?? .off
        let isLocked = modState == .locked || (spec.isCapsLock && controller.capsLockActive)
        let isOneShot = modState == .oneShot
        let isActiveFill = isPressed || isLocked || modState == .held

        let displayText: String = {
            if let s = spec.shiftLabel, controller.shiftVisuallyActive {
                return s
            }
            return spec.label
        }()

        ZStack {
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(isActiveFill ? palette.accentFill : (spec.isModifier ? palette.keycapModifierFill : palette.keycapFill))
                .shadow(color: palette.keycapShadow, radius: 1, y: 1)
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .stroke(
                            isOneShot ? palette.accentFill : (isActiveFill ? palette.accentFill : palette.border),
                            lineWidth: isOneShot ? 1.5 : 0.6
                        )
                )

            VStack(spacing: 1) {
                if let shiftLbl = spec.shiftLabel, !spec.label.allSatisfy({ $0.isLetter }) {
                    Text(controller.shiftVisuallyActive ? spec.label : shiftLbl)
                        .font(.system(size: 8.5, weight: .regular))
                        .foregroundColor(isActiveFill ? palette.accentForeground.opacity(0.55) : palette.tertiaryText)
                        .lineLimit(1)
                }
                Text(displayText)
                    .font(.system(size: spec.label.count > 2 ? 11.5 : 14.5, weight: .medium))
                    .foregroundColor(isActiveFill ? palette.accentForeground : palette.primaryText)
                    .lineLimit(1)
                    .minimumScaleFactor(0.72)
            }
            .padding(.horizontal, 2)
            .allowsHitTesting(false)

            MultiTouchKeyTrigger(
                onDown: { controller.keyDown(spec) },
                onUp: { controller.keyUp(spec) }
            )
        }
    }
}
