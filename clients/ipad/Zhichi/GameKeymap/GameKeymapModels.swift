import Foundation
import SwiftUI

enum KeymapControlType: String, Codable, CaseIterable, Identifiable {
    case joystick
    case keyButton
    case cameraPad
    case toggleGroup

    var id: String { rawValue }
    var displayName: String {
        switch self {
        case .joystick: return "摇杆"
        case .keyButton: return "按键"
        case .cameraPad: return "视角区"
        case .toggleGroup: return "显隐键"
        }
    }
}

enum KeymapBindingKind: String, Codable {
    case keyboard
    case mouseButton
    case mouseWheel
}

struct KeymapBindingSpec: Identifiable, Hashable {
    let id: String
    let label: String
    let group: String
    let kind: KeymapBindingKind
    let usbHid: UInt16
    let mouseButton: ZhichiProto.MouseButton?
    let wheelDeltaY: Int16

    init(
        id: String,
        label: String,
        group: String,
        kind: KeymapBindingKind,
        usbHid: UInt16 = 0,
        mouseButton: ZhichiProto.MouseButton? = nil,
        wheelDeltaY: Int16 = 0
    ) {
        self.id = id
        self.label = label
        self.group = group
        self.kind = kind
        self.usbHid = usbHid
        self.mouseButton = mouseButton
        self.wheelDeltaY = wheelDeltaY
    }
}

enum GameKeyCatalog {
    static let all: [KeymapBindingSpec] = {
        var items: [KeymapBindingSpec] = [
            // Mouse
            KeymapBindingSpec(id: "mouse_left", label: "LMB", group: "鼠标", kind: .mouseButton, mouseButton: .left),
            KeymapBindingSpec(id: "mouse_right", label: "RMB", group: "鼠标", kind: .mouseButton, mouseButton: .right),
            KeymapBindingSpec(id: "mouse_middle", label: "MMB", group: "鼠标", kind: .mouseButton, mouseButton: .middle),
            KeymapBindingSpec(id: "mouse_back", label: "MB4", group: "鼠标", kind: .mouseButton, mouseButton: .back),
            KeymapBindingSpec(id: "mouse_forward", label: "MB5", group: "鼠标", kind: .mouseButton, mouseButton: .forward),
            KeymapBindingSpec(id: "wheel_up", label: "滚轮+", group: "鼠标", kind: .mouseWheel, wheelDeltaY: 120),
            KeymapBindingSpec(id: "wheel_down", label: "滚轮-", group: "鼠标", kind: .mouseWheel, wheelDeltaY: -120),

            // Common
            KeymapBindingSpec(id: "space", label: "SPACE", group: "常用", kind: .keyboard, usbHid: 0x2C),
            KeymapBindingSpec(id: "shift", label: "SHIFT", group: "常用", kind: .keyboard, usbHid: 0xE1),
            KeymapBindingSpec(id: "ctrl", label: "CTRL", group: "常用", kind: .keyboard, usbHid: 0xE0),
            KeymapBindingSpec(id: "alt", label: "ALT", group: "常用", kind: .keyboard, usbHid: 0xE2),
            KeymapBindingSpec(id: "tab", label: "TAB", group: "常用", kind: .keyboard, usbHid: 0x2B),
            KeymapBindingSpec(id: "esc", label: "ESC", group: "常用", kind: .keyboard, usbHid: 0x29),
            KeymapBindingSpec(id: "enter", label: "ENTER", group: "常用", kind: .keyboard, usbHid: 0x28),
            KeymapBindingSpec(id: "backspace", label: "BACK", group: "常用", kind: .keyboard, usbHid: 0x2A),
            KeymapBindingSpec(id: "grave", label: "`", group: "常用", kind: .keyboard, usbHid: 0x35),
        ]

        // Letters A-Z (USB HID 0x04..0x1D)
        let letters = Array("abcdefghijklmnopqrstuvwxyz")
        for (idx, ch) in letters.enumerated() {
            items.append(KeymapBindingSpec(
                id: String(ch),
                label: String(ch).uppercased(),
                group: "字母",
                kind: .keyboard,
                usbHid: UInt16(0x04 + idx)
            ))
        }

        // Digits 1-9, 0 (USB HID 0x1E..0x27)
        let digits: [(String, UInt16)] = [
            ("1", 0x1E), ("2", 0x1F), ("3", 0x20), ("4", 0x21), ("5", 0x22),
            ("6", 0x23), ("7", 0x24), ("8", 0x25), ("9", 0x26), ("0", 0x27),
        ]
        for (d, hid) in digits {
            items.append(KeymapBindingSpec(id: d, label: d, group: "数字", kind: .keyboard, usbHid: hid))
        }

        // F1-F12 (USB HID 0x3A..0x45)
        for i in 1...12 {
            items.append(KeymapBindingSpec(
                id: "f\(i)",
                label: "F\(i)",
                group: "功能",
                kind: .keyboard,
                usbHid: UInt16(0x39 + i)
            ))
        }

        // Arrows
        items.append(KeymapBindingSpec(id: "up", label: "↑", group: "方向", kind: .keyboard, usbHid: 0x52))
        items.append(KeymapBindingSpec(id: "down", label: "↓", group: "方向", kind: .keyboard, usbHid: 0x51))
        items.append(KeymapBindingSpec(id: "left", label: "←", group: "方向", kind: .keyboard, usbHid: 0x50))
        items.append(KeymapBindingSpec(id: "right", label: "→", group: "方向", kind: .keyboard, usbHid: 0x4F))

        return items
    }()

    static let byId: [String: KeymapBindingSpec] = Dictionary(uniqueKeysWithValues: all.map { ($0.id, $0) })
    static let groups: [String] = ["鼠标", "常用", "字母", "数字", "功能", "方向"]

    static func spec(for id: String) -> KeymapBindingSpec? {
        byId[id]
    }
}

struct KeymapControl: Identifiable, Codable, Equatable {
    var id: String = UUID().uuidString
    var type: KeymapControlType
    var label: String
    /// Normalized center position in canvas (`0.0...1.0`)
    var x: Double
    var y: Double
    /// Diameter/side in points for circular/square controls
    var size: Double = 60
    /// Normalized dimensions for `cameraPad`
    var widthRatio: Double = 0.45
    var heightRatio: Double = 0.72
    var opacity: Double = 0.72

    /// Primary binding id (`GameKeyCatalog.id`) for `keyButton`
    var bindingId: String = "space"
    /// Optional additional bindings pressed together as a combo
    var comboBindingIds: [String] = []
    /// Optional outer-ring sprint key for `joystick` (e.g. `"shift"`)
    var sprintBindingId: String? = "shift"
    /// Look sensitivity multiplier for `cameraPad` / `holdToAim`
    var sensitivity: Double = 2.0
    /// Toggle latch mode for `keyButton`
    var toggleMode: Bool = false
    /// Allow dragging finger while holding button to pan camera (`mouseMoveRelative`)
    var holdToAim: Bool = false
    /// Optional group tag that can be hidden/restored by a `toggleGroup` control
    var groupId: String = ""
    /// Group tag controlled by a `toggleGroup` button (empty = hide all non-toggleGroup controls)
    var targetGroupId: String = ""

    init(
        id: String = UUID().uuidString,
        type: KeymapControlType,
        label: String,
        x: Double,
        y: Double,
        size: Double = 60,
        widthRatio: Double = 0.45,
        heightRatio: Double = 0.72,
        opacity: Double = 0.72,
        bindingId: String = "space",
        comboBindingIds: [String] = [],
        sprintBindingId: String? = "shift",
        sensitivity: Double = 2.0,
        toggleMode: Bool = false,
        holdToAim: Bool = false,
        groupId: String = "",
        targetGroupId: String = ""
    ) {
        self.id = id
        self.type = type
        self.label = label
        self.x = x
        self.y = y
        self.size = size
        self.widthRatio = widthRatio
        self.heightRatio = heightRatio
        self.opacity = opacity
        self.bindingId = bindingId
        self.comboBindingIds = comboBindingIds
        self.sprintBindingId = sprintBindingId
        self.sensitivity = sensitivity
        self.toggleMode = toggleMode
        self.holdToAim = holdToAim
        self.groupId = groupId
        self.targetGroupId = targetGroupId
    }

    private enum CodingKeys: String, CodingKey {
        case id, type, label, x, y, size, widthRatio, heightRatio, opacity
        case bindingId, comboBindingIds, sprintBindingId
        case sensitivity, toggleMode, holdToAim, groupId, targetGroupId
        // Legacy RustDesk Flutter keymap JSON keys
        case bindings, autoSprint, targetControlIds
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawType = (try? c.decode(String.self, forKey: .type)) ?? "keyButton"
        let decodedType = KeymapControlType(rawValue: rawType) ?? .keyButton
        self.type = decodedType

        let rawId = (try? c.decode(String.self, forKey: .id)) ?? ""
        self.id = rawId.isEmpty ? UUID().uuidString : rawId

        // Support both Zhichi (`bindingId` + `comboBindingIds`) and legacy RustDesk (`bindings: [String]`)
        let legacyBindings = (try? c.decode([String].self, forKey: .bindings)) ?? []
        let primaryBinding: String
        let extraBindings: [String]
        if let bid = try? c.decode(String.self, forKey: .bindingId), !bid.isEmpty {
            primaryBinding = bid
            extraBindings = (try? c.decode([String].self, forKey: .comboBindingIds)) ?? []
        } else if !legacyBindings.isEmpty {
            primaryBinding = legacyBindings[0]
            extraBindings = Array(legacyBindings.dropFirst())
        } else {
            primaryBinding = "space"
            extraBindings = []
        }
        self.bindingId = primaryBinding
        self.comboBindingIds = extraBindings

        let fallbackLabel: String
        switch decodedType {
        case .toggleGroup:
            fallbackLabel = "显隐"
        case .cameraPad:
            fallbackLabel = "视角"
        case .joystick:
            fallbackLabel = "WASD"
        case .keyButton:
            fallbackLabel = GameKeyCatalog.spec(for: primaryBinding)?.label ?? primaryBinding.uppercased()
        }
        let rawLabel = try? c.decode(String.self, forKey: .label)
        self.label = (rawLabel?.isEmpty == false) ? rawLabel! : fallbackLabel

        self.x = min(0.98, max(0.02, (try? c.decode(Double.self, forKey: .x)) ?? 0.5))
        self.y = min(0.96, max(0.04, (try? c.decode(Double.self, forKey: .y)) ?? 0.5))
        let defaultSize: Double = decodedType == .joystick ? 144 : 56
        self.size = min(220, max(36, (try? c.decode(Double.self, forKey: .size)) ?? defaultSize))
        self.widthRatio = min(0.95, max(0.15, (try? c.decode(Double.self, forKey: .widthRatio)) ?? 0.48))
        self.heightRatio = min(0.95, max(0.15, (try? c.decode(Double.self, forKey: .heightRatio)) ?? 0.82))
        let defaultOpacity: Double = decodedType == .cameraPad ? 0.16 : 0.72
        self.opacity = min(1.0, max(0.10, (try? c.decode(Double.self, forKey: .opacity)) ?? defaultOpacity))

        if c.contains(.sprintBindingId) {
            self.sprintBindingId = try? c.decode(String.self, forKey: .sprintBindingId)
        } else if let autoSprint = try? c.decode(Bool.self, forKey: .autoSprint) {
            self.sprintBindingId = autoSprint ? "shift" : nil
        } else {
            self.sprintBindingId = decodedType == .joystick ? "shift" : nil
        }

        self.sensitivity = min(6.0, max(0.3, (try? c.decode(Double.self, forKey: .sensitivity)) ?? 1.6))
        self.toggleMode = (try? c.decode(Bool.self, forKey: .toggleMode)) ?? false
        self.holdToAim = (try? c.decode(Bool.self, forKey: .holdToAim)) ?? false
        self.groupId = (try? c.decode(String.self, forKey: .groupId)) ?? ""
        self.targetGroupId = (try? c.decode(String.self, forKey: .targetGroupId)) ?? ""
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(type, forKey: .type)
        try c.encode(label, forKey: .label)
        try c.encode(x, forKey: .x)
        try c.encode(y, forKey: .y)
        try c.encode(size, forKey: .size)
        try c.encode(widthRatio, forKey: .widthRatio)
        try c.encode(heightRatio, forKey: .heightRatio)
        try c.encode(opacity, forKey: .opacity)
        try c.encode(bindingId, forKey: .bindingId)
        try c.encode(comboBindingIds, forKey: .comboBindingIds)
        try c.encodeIfPresent(sprintBindingId, forKey: .sprintBindingId)
        try c.encode(sensitivity, forKey: .sensitivity)
        try c.encode(toggleMode, forKey: .toggleMode)
        try c.encode(holdToAim, forKey: .holdToAim)
        try c.encode(groupId, forKey: .groupId)
        try c.encode(targetGroupId, forKey: .targetGroupId)
    }
}

struct KeymapScheme: Identifiable, Codable, Equatable {
    var id: String = UUID().uuidString
    var name: String
    var controls: [KeymapControl]

    static func defaultFpsScheme() -> KeymapScheme {
        KeymapScheme(
            id: "default-fps",
            name: "通用动作 / FPS",
            controls: [
                KeymapControl(
                    id: "cam",
                    type: .cameraPad,
                    label: "视角",
                    x: 0.72,
                    y: 0.48,
                    size: 120,
                    widthRatio: 0.50,
                    heightRatio: 0.76,
                    opacity: 0.16,
                    sensitivity: 2.2,
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "wasd",
                    type: .joystick,
                    label: "WASD",
                    x: 0.16,
                    y: 0.72,
                    size: 132,
                    opacity: 0.70,
                    sprintBindingId: "shift",
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "fire",
                    type: .keyButton,
                    label: "开火",
                    x: 0.86,
                    y: 0.70,
                    size: 68,
                    opacity: 0.78,
                    bindingId: "mouse_left",
                    holdToAim: true,
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "aim",
                    type: .keyButton,
                    label: "瞄准",
                    x: 0.76,
                    y: 0.76,
                    size: 56,
                    opacity: 0.74,
                    bindingId: "mouse_right",
                    holdToAim: true,
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "jump",
                    type: .keyButton,
                    label: "跳",
                    x: 0.90,
                    y: 0.54,
                    size: 54,
                    opacity: 0.72,
                    bindingId: "space",
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "reload",
                    type: .keyButton,
                    label: "R",
                    x: 0.80,
                    y: 0.58,
                    size: 50,
                    opacity: 0.72,
                    bindingId: "r",
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "interact",
                    type: .keyButton,
                    label: "F",
                    x: 0.71,
                    y: 0.62,
                    size: 50,
                    opacity: 0.72,
                    bindingId: "f",
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "crouch",
                    type: .keyButton,
                    label: "蹲",
                    x: 0.84,
                    y: 0.84,
                    size: 50,
                    opacity: 0.72,
                    bindingId: "c",
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "bag",
                    type: .keyButton,
                    label: "Tab",
                    x: 0.10,
                    y: 0.24,
                    size: 48,
                    opacity: 0.70,
                    bindingId: "tab",
                    groupId: "combat"
                ),
                KeymapControl(
                    id: "esc",
                    type: .keyButton,
                    label: "Esc",
                    x: 0.06,
                    y: 0.12,
                    size: 44,
                    opacity: 0.68,
                    bindingId: "esc",
                    groupId: ""
                ),
                KeymapControl(
                    id: "toggle_combat",
                    type: .toggleGroup,
                    label: "显隐",
                    x: 0.94,
                    y: 0.20,
                    size: 48,
                    opacity: 0.76,
                    targetGroupId: "combat"
                ),
            ]
        )
    }
}

final class GameKeymapStore: ObservableObject {
    @Published var schemes: [KeymapScheme] = []
    @Published var activeSchemeId: String = ""
    @Published var enabled: Bool = false
    @Published var editing: Bool = false
    @Published var hiddenGroups: Set<String> = []
    @Published var hideAllNonToggle: Bool = false

    private let schemesKey = "zhichi.game_keymap.schemes.v1"
    private let activeKey = "zhichi.game_keymap.active.v1"

    init() {
        load()
    }

    var activeScheme: KeymapScheme? {
        schemes.first(where: { $0.id == activeSchemeId }) ?? schemes.first
    }

    var activeSchemeIndex: Int? {
        schemes.firstIndex(where: { $0.id == activeSchemeId }) ?? (schemes.isEmpty ? nil : 0)
    }

    func resetForSessionBoundary() {
        enabled = false
        editing = false
        hiddenGroups.removeAll()
        hideAllNonToggle = false
    }

    func isControlVisible(_ control: KeymapControl) -> Bool {
        if editing { return true }
        if control.type == .toggleGroup { return true }
        if hideAllNonToggle { return false }
        if !control.groupId.isEmpty && hiddenGroups.contains(control.groupId) {
            return false
        }
        return true
    }

    func toggleVisibilityGroup(_ targetGroupId: String) {
        if targetGroupId.isEmpty {
            hideAllNonToggle.toggle()
        } else if hiddenGroups.contains(targetGroupId) {
            hiddenGroups.remove(targetGroupId)
        } else {
            hiddenGroups.insert(targetGroupId)
        }
    }

    func isGroupCurrentlyHidden(_ targetGroupId: String) -> Bool {
        if targetGroupId.isEmpty {
            return hideAllNonToggle
        }
        return hiddenGroups.contains(targetGroupId)
    }

    func selectScheme(_ id: String) {
        activeSchemeId = id
        hiddenGroups.removeAll()
        hideAllNonToggle = false
        save()
    }

    func createScheme(name: String) {
        let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let scheme = KeymapScheme(
            id: UUID().uuidString,
            name: clean.isEmpty ? "方案 \(schemes.count + 1)" : clean,
            controls: [
                KeymapControl(type: .joystick, label: "WASD", x: 0.16, y: 0.72, size: 130, opacity: 0.72, sprintBindingId: "shift"),
                KeymapControl(type: .cameraPad, label: "视角", x: 0.72, y: 0.48, size: 120, widthRatio: 0.48, heightRatio: 0.74, opacity: 0.16, sensitivity: 2.0),
                KeymapControl(type: .toggleGroup, label: "显隐", x: 0.94, y: 0.20, size: 48, opacity: 0.76),
            ]
        )
        schemes.append(scheme)
        activeSchemeId = scheme.id
        save()
    }

    func duplicateActiveScheme() {
        guard var copy = activeScheme else { return }
        copy.id = UUID().uuidString
        copy.name = "\(copy.name) 副本"
        copy.controls = copy.controls.map {
            var c = $0
            c.id = UUID().uuidString
            return c
        }
        schemes.append(copy)
        activeSchemeId = copy.id
        save()
    }

    func renameActiveScheme(_ newName: String) {
        guard let idx = activeSchemeIndex else { return }
        let clean = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        schemes[idx].name = clean
        save()
    }

    func deleteScheme(_ id: String) {
        guard schemes.count > 1 else { return }
        schemes.removeAll { $0.id == id }
        if activeSchemeId == id {
            activeSchemeId = schemes.first?.id ?? ""
        }
        save()
    }

    func addControl(type: KeymapControlType) -> KeymapControl? {
        guard let idx = activeSchemeIndex else { return nil }
        let control: KeymapControl
        switch type {
        case .keyButton:
            control = KeymapControl(type: .keyButton, label: "SPACE", x: 0.5, y: 0.5, size: 56, opacity: 0.74, bindingId: "space")
        case .joystick:
            control = KeymapControl(type: .joystick, label: "WASD", x: 0.2, y: 0.68, size: 130, opacity: 0.72, sprintBindingId: "shift")
        case .cameraPad:
            control = KeymapControl(type: .cameraPad, label: "视角", x: 0.7, y: 0.48, size: 120, widthRatio: 0.45, heightRatio: 0.70, opacity: 0.16, sensitivity: 2.0)
        case .toggleGroup:
            control = KeymapControl(type: .toggleGroup, label: "显隐", x: 0.92, y: 0.22, size: 48, opacity: 0.78)
        }
        schemes[idx].controls.append(control)
        save()
        return control
    }

    func updateControl(_ updated: KeymapControl) {
        guard let sIdx = activeSchemeIndex,
              let cIdx = schemes[sIdx].controls.firstIndex(where: { $0.id == updated.id }) else { return }
        schemes[sIdx].controls[cIdx] = updated
        save()
    }

    func deleteControl(_ controlId: String) {
        guard let sIdx = activeSchemeIndex else { return }
        schemes[sIdx].controls.removeAll { $0.id == controlId }
        save()
    }

    func exportActiveSchemeJSON() -> String? {
        guard let scheme = activeScheme else { return nil }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? encoder.encode(scheme) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    func importSchemeJSON(_ json: String) -> Bool {
        let trimmed = json
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "\u{FEFF}", with: "")
        guard let data = trimmed.data(using: .utf8),
              let rawObj = try? JSONSerialization.jsonObject(with: data) else {
            return false
        }

        // Accept either a single scheme object `{ ... }` or an array of schemes `[ { ... }, ... ]`
        let schemeDicts: [[String: Any]]
        if let dict = rawObj as? [String: Any] {
            if let nested = dict["schemes"] as? [[String: Any]] {
                schemeDicts = nested
            } else {
                schemeDicts = [dict]
            }
        } else if let arr = rawObj as? [[String: Any]] {
            schemeDicts = arr
        } else {
            return false
        }

        var importedAny = false
        for dict in schemeDicts {
            guard let parsed = parseFlexibleSchemeDict(dict) else { continue }
            schemes.append(parsed)
            activeSchemeId = parsed.id
            importedAny = true
        }
        if importedAny {
            save()
        }
        return importedAny
    }

    /// Downloads a keymap JSON from an HTTP/HTTPS URL (auto-converting GitHub `blob` URLs to raw)
    /// and imports it via `importSchemeJSON`.
    func importSchemeFromURL(
        _ rawUrl: String,
        completion: @escaping (Result<Int, Error>) -> Void
    ) {
        let trimmed = rawUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let normalized = Self.normalizeImportURL(trimmed)
        guard let url = URL(string: normalized),
              let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https" else {
            DispatchQueue.main.async {
                completion(.failure(NSError(domain: "ZhichiKeymap", code: 1, userInfo: [NSLocalizedDescriptionKey: "链接无效"])))
            }
            return
        }

        var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 12)
        req.setValue("application/json, text/plain, */*", forHTTPHeaderField: "Accept")

        URLSession.shared.dataTask(with: req) { [weak self] data, response, error in
            if let error {
                DispatchQueue.main.async { completion(.failure(error)) }
                return
            }
            if let http = response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
                let err = NSError(
                    domain: "ZhichiKeymap",
                    code: http.statusCode,
                    userInfo: [NSLocalizedDescriptionKey: "HTTP \(http.statusCode)"]
                )
                DispatchQueue.main.async { completion(.failure(err)) }
                return
            }
            guard let data, let text = String(data: data, encoding: .utf8) else {
                let err = NSError(domain: "ZhichiKeymap", code: 2, userInfo: [NSLocalizedDescriptionKey: "内容为空"])
                DispatchQueue.main.async { completion(.failure(err)) }
                return
            }

            DispatchQueue.main.async {
                guard let self else { return }
                let before = self.schemes.count
                if self.importSchemeJSON(text) {
                    let added = max(1, self.schemes.count - before)
                    completion(.success(added))
                } else {
                    let err = NSError(domain: "ZhichiKeymap", code: 3, userInfo: [NSLocalizedDescriptionKey: "JSON 格式无效"])
                    completion(.failure(err))
                }
            }
        }.resume()
    }

    private static func normalizeImportURL(_ input: String) -> String {
        // Convert GitHub web blob URL -> raw content URL automatically
        if input.contains("github.com/") && input.contains("/blob/") {
            return input
                .replacingOccurrences(of: "https://github.com/", with: "https://raw.githubusercontent.com/")
                .replacingOccurrences(of: "http://github.com/", with: "https://raw.githubusercontent.com/")
                .replacingOccurrences(of: "/blob/", with: "/")
        }
        return input
    }

    /// Parses both Zhichi JSON and legacy RustDesk Flutter keymap JSON (`bindings`, `autoSprint`,
    /// scheme-level `opacity`, and `toggleGroup.targetControlIds`).
    private func parseFlexibleSchemeDict(_ dict: [String: Any]) -> KeymapScheme? {
        guard let rawAnyControls = dict["controls"] as? [Any] else { return nil }
        let rawControls = rawAnyControls.compactMap { $0 as? [String: Any] }
        let rawName = (dict["name"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
        let schemeName = (rawName?.isEmpty == false) ? rawName! : "导入方案"
        let schemeOpacity = (dict["opacity"] as? NSNumber)?.doubleValue

        var controls: [KeymapControl] = []
        var legacyToggleTargets: [(toggleIdx: Int, targetIds: [String])] = []

        for ctrlDict in rawControls {
            guard let ctrlData = try? JSONSerialization.data(withJSONObject: ctrlDict),
                  var ctrl = try? JSONDecoder().decode(KeymapControl.self, from: ctrlData) else {
                continue
            }
            // Inherit legacy scheme-level opacity when control-level opacity is omitted
            if ctrlDict["opacity"] == nil, let op = schemeOpacity {
                ctrl.opacity = ctrl.type == .cameraPad ? min(0.24, max(0.10, op * 0.30)) : min(1.0, max(0.15, op))
            }
            let idx = controls.count
            controls.append(ctrl)
            if ctrl.type == .toggleGroup,
               let rawTargets = ctrlDict["targetControlIds"] as? [Any] {
                let targets = rawTargets.map { "\($0)" }
                if !targets.isEmpty {
                    legacyToggleTargets.append((idx, targets))
                }
            }
        }

        // Translate legacy RustDesk `targetControlIds` into Zhichi `groupId` / `targetGroupId`
        for (groupNum, entry) in legacyToggleTargets.enumerated() {
            let groupTag = "grp_\(groupNum + 1)"
            let targetSet = Set(entry.targetIds)
            controls[entry.toggleIdx].targetGroupId = groupTag
            for i in controls.indices where targetSet.contains(controls[i].id) {
                controls[i].groupId = groupTag
            }
        }

        // Regenerate fresh unique control IDs so importing duplicates never collides
        for i in controls.indices {
            controls[i].id = UUID().uuidString
        }

        return KeymapScheme(
            id: UUID().uuidString,
            name: schemeName,
            controls: controls
        )
    }

    private func load() {
        if let data = UserDefaults.standard.data(forKey: schemesKey),
           let decoded = try? JSONDecoder().decode([KeymapScheme].self, from: data),
           !decoded.isEmpty {
            schemes = decoded
        } else {
            schemes = [KeymapScheme.defaultFpsScheme()]
        }
        let savedActive = UserDefaults.standard.string(forKey: activeKey) ?? ""
        if schemes.contains(where: { $0.id == savedActive }) {
            activeSchemeId = savedActive
        } else {
            activeSchemeId = schemes.first?.id ?? ""
        }
    }

    func save() {
        if let data = try? JSONEncoder().encode(schemes) {
            UserDefaults.standard.set(data, forKey: schemesKey)
        }
        UserDefaults.standard.set(activeSchemeId, forKey: activeKey)
    }
}
