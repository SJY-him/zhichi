import SwiftUI
import UIKit

// MARK: - Native Multi-Touch Runtime Overlay (UIKit)

struct GameKeymapRuntimeRepresentable: UIViewRepresentable {
    @ObservedObject var store: GameKeymapStore
    let session: ZhichiSession

    func makeUIView(context: Context) -> GameKeymapRuntimeUIView {
        let view = GameKeymapRuntimeUIView()
        view.session = session
        view.store = store
        return view
    }

    func updateUIView(_ uiView: GameKeymapRuntimeUIView, context: Context) {
        uiView.session = session
        uiView.store = store
        uiView.syncFromStore()
    }

    static func dismantleUIView(_ uiView: GameKeymapRuntimeUIView, coordinator: ()) {
        uiView.releaseAllBindings()
    }
}

final class GameKeymapRuntimeUIView: UIView {
    weak var session: ZhichiSession?
    weak var store: GameKeymapStore?

    private var visibleControls: [KeymapControl] = []

    private enum TouchRole {
        case joystick(control: KeymapControl, center: CGPoint, knobOffset: CGPoint, activeHids: Set<UInt16>, sprintActive: Bool)
        case keyButton(control: KeymapControl, lastPoint: CGPoint, remX: Double, remY: Double)
        case cameraPad(control: KeymapControl, lastPoint: CGPoint, remX: Double, remY: Double)
        case toggleGroup(control: KeymapControl)
    }

    private var activeTouches: [ObjectIdentifier: TouchRole] = [:]
    private var toggledControlIds: Set<String> = []
    private var pressedControlIds: Set<String> = []
    private var joystickKnobOffsets: [String: CGPoint] = [:]
    private var joystickSprinting: Set<String> = []

    // Reference-counted hardware state so overlapping controls never conflict
    private var keyRefCount: [UInt16: Int] = [:]
    private var mouseRefCount: [ZhichiProto.MouseButton: Int] = [:]

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        isOpaque = false
        isMultipleTouchEnabled = true
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        releaseAllBindings()
    }

    func syncFromStore() {
        guard let store, store.enabled, !store.editing, let scheme = store.activeScheme else {
            if !visibleControls.isEmpty {
                releaseAllBindings()
                visibleControls = []
                setNeedsDisplay()
            }
            return
        }
        let next = scheme.controls.filter { store.isControlVisible($0) }
        // If any toggled controls became hidden, release their bindings immediately
        let visibleIds = Set(next.map(\.id))
        for ctrl in visibleControls where !visibleIds.contains(ctrl.id) && toggledControlIds.contains(ctrl.id) {
            toggledControlIds.remove(ctrl.id)
            setControlBindings(ctrl, down: false)
        }
        visibleControls = next
        setNeedsDisplay()
    }

    private func frameFor(_ control: KeymapControl) -> CGRect {
        let w = bounds.width
        let h = bounds.height
        let cx = CGFloat(control.x) * w
        let cy = CGFloat(control.y) * h
        if control.type == .cameraPad {
            let pw = max(80, CGFloat(control.widthRatio) * w)
            let ph = max(80, CGFloat(control.heightRatio) * h)
            return CGRect(x: cx - pw * 0.5, y: cy - ph * 0.5, width: pw, height: ph)
        }
        let s = CGFloat(control.size)
        return CGRect(x: cx - s * 0.5, y: cy - s * 0.5, width: s, height: s)
    }

    private func hitControl(at point: CGPoint) -> KeymapControl? {
        // Check foreground buttons/joysticks first (reverse order = topmost)
        for ctrl in visibleControls.reversed() where ctrl.type != .cameraPad {
            let f = frameFor(ctrl)
            if ctrl.type == .joystick || ctrl.type == .keyButton || ctrl.type == .toggleGroup {
                let r = max(f.width, f.height) * 0.54
                if hypot(point.x - f.midX, point.y - f.midY) <= r {
                    return ctrl
                }
            }
        }
        // Fallback to transparent camera pads
        for ctrl in visibleControls.reversed() where ctrl.type == .cameraPad {
            if frameFor(ctrl).contains(point) {
                return ctrl
            }
        }
        return nil
    }

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        if event?.type == .scroll { return nil }
        guard !visibleControls.isEmpty else { return nil }
        return hitControl(at: point) != nil ? self : nil
    }

    // MARK: - Multi-Touch Handling

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            let pt = touch.location(in: self)
            guard let ctrl = hitControl(at: pt) else { continue }
            let key = ObjectIdentifier(touch)

            switch ctrl.type {
            case .joystick:
                let f = frameFor(ctrl)
                let center = CGPoint(x: f.midX, y: f.midY)
                activeTouches[key] = .joystick(
                    control: ctrl,
                    center: center,
                    knobOffset: .zero,
                    activeHids: [],
                    sprintActive: false
                )
                pressedControlIds.insert(ctrl.id)
                updateJoystick(touchKey: key, point: pt)

            case .keyButton:
                activeTouches[key] = .keyButton(control: ctrl, lastPoint: pt, remX: 0, remY: 0)
                pressedControlIds.insert(ctrl.id)
                if ctrl.toggleMode {
                    if toggledControlIds.contains(ctrl.id) {
                        toggledControlIds.remove(ctrl.id)
                        setControlBindings(ctrl, down: false)
                    } else {
                        toggledControlIds.insert(ctrl.id)
                        setControlBindings(ctrl, down: true)
                    }
                } else {
                    setControlBindings(ctrl, down: true)
                }

            case .cameraPad:
                activeTouches[key] = .cameraPad(control: ctrl, lastPoint: pt, remX: 0, remY: 0)

            case .toggleGroup:
                activeTouches[key] = .toggleGroup(control: ctrl)
                pressedControlIds.insert(ctrl.id)
            }
        }
        setNeedsDisplay()
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        var needsRedraw = false
        for touch in touches {
            let key = ObjectIdentifier(touch)
            guard let role = activeTouches[key] else { continue }
            let pt = touch.location(in: self)

            switch role {
            case .joystick:
                updateJoystick(touchKey: key, point: pt)
                needsRedraw = true

            case let .keyButton(ctrl, lastPt, remX, remY):
                if ctrl.holdToAim {
                    let (nRemX, nRemY) = emitRelativeMouse(
                        dx: Double(pt.x - lastPt.x) * ctrl.sensitivity,
                        dy: Double(pt.y - lastPt.y) * ctrl.sensitivity,
                        remX: remX,
                        remY: remY
                    )
                    activeTouches[key] = .keyButton(control: ctrl, lastPoint: pt, remX: nRemX, remY: nRemY)
                }

            case let .cameraPad(ctrl, lastPt, remX, remY):
                let (nRemX, nRemY) = emitRelativeMouse(
                    dx: Double(pt.x - lastPt.x) * ctrl.sensitivity,
                    dy: Double(pt.y - lastPt.y) * ctrl.sensitivity,
                    remX: remX,
                    remY: remY
                )
                activeTouches[key] = .cameraPad(control: ctrl, lastPoint: pt, remX: nRemX, remY: nRemY)

            case .toggleGroup:
                break
            }
        }
        if needsRedraw {
            setNeedsDisplay()
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        endTouches(touches, cancelled: false)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        endTouches(touches, cancelled: true)
    }

    private func endTouches(_ touches: Set<UITouch>, cancelled: Bool) {
        for touch in touches {
            let key = ObjectIdentifier(touch)
            guard let role = activeTouches.removeValue(forKey: key) else { continue }
            switch role {
            case let .joystick(ctrl, _, _, activeHids, sprintActive):
                for hid in activeHids { releaseHid(hid) }
                if sprintActive, let spId = ctrl.sprintBindingId, let spSpec = GameKeyCatalog.spec(for: spId) {
                    applySpec(spSpec, down: false)
                }
                pressedControlIds.remove(ctrl.id)
                joystickKnobOffsets.removeValue(forKey: ctrl.id)
                joystickSprinting.remove(ctrl.id)

            case let .keyButton(ctrl, _, _, _):
                pressedControlIds.remove(ctrl.id)
                if !ctrl.toggleMode {
                    setControlBindings(ctrl, down: false)
                }

            case .cameraPad:
                break

            case let .toggleGroup(ctrl):
                pressedControlIds.remove(ctrl.id)
                if !cancelled {
                    DispatchQueue.main.async { [weak self] in
                        self?.store?.toggleVisibilityGroup(ctrl.targetGroupId)
                        self?.syncFromStore()
                    }
                }
            }
        }
        setNeedsDisplay()
    }

    private func updateJoystick(touchKey: ObjectIdentifier, point: CGPoint) {
        guard case let .joystick(ctrl, center, _, prevHids, prevSprint) = activeTouches[touchKey] else { return }
        let radius = max(30, CGFloat(ctrl.size) * 0.5)
        let dx = point.x - center.x
        let dy = point.y - center.y
        let dist = hypot(dx, dy)
        let clampedDist = min(dist, radius)
        let scale = dist > 0.001 ? (clampedDist / dist) : 0
        let knob = CGPoint(x: dx * scale, y: dy * scale)
        joystickKnobOffsets[ctrl.id] = knob

        // 8-way WASD mapping with deadzone
        var desiredHids: Set<UInt16> = []
        if dist >= radius * 0.18 {
            let angle = atan2(dy, dx) // -pi..pi, 0 = right, -pi/2 = up
            let deg = angle * 180.0 / .pi
            // Up (W = 0x1A): -157.5 .. -22.5
            if deg > -157.5 && deg < -22.5 { desiredHids.insert(0x1A) }
            // Down (S = 0x16): 22.5 .. 157.5
            if deg > 22.5 && deg < 157.5 { desiredHids.insert(0x16) }
            // Right (D = 0x07): -67.5 .. 67.5
            if deg > -67.5 && deg < 67.5 { desiredHids.insert(0x07) }
            // Left (A = 0x04): > 112.5 or < -112.5
            if deg > 112.5 || deg < -112.5 { desiredHids.insert(0x04) }
        }

        for hid in prevHids.subtracting(desiredHids) { releaseHid(hid) }
        for hid in desiredHids.subtracting(prevHids) { pressHid(hid) }

        // Outer-ring sprint trigger
        let wantSprint = dist >= radius * 0.86 && !(ctrl.sprintBindingId?.isEmpty ?? true)
        if wantSprint != prevSprint, let spId = ctrl.sprintBindingId, let spSpec = GameKeyCatalog.spec(for: spId) {
            applySpec(spSpec, down: wantSprint)
        }
        if wantSprint {
            joystickSprinting.insert(ctrl.id)
        } else {
            joystickSprinting.remove(ctrl.id)
        }

        activeTouches[touchKey] = .joystick(
            control: ctrl,
            center: center,
            knobOffset: knob,
            activeHids: desiredHids,
            sprintActive: wantSprint
        )
    }

    // MARK: - Binding Emission (Reference-Counted)

    private func setControlBindings(_ ctrl: KeymapControl, down: Bool) {
        if let primary = GameKeyCatalog.spec(for: ctrl.bindingId) {
            applySpec(primary, down: down)
        }
        for extraId in ctrl.comboBindingIds {
            if let spec = GameKeyCatalog.spec(for: extraId) {
                applySpec(spec, down: down)
            }
        }
    }

    private func applySpec(_ spec: KeymapBindingSpec, down: Bool) {
        switch spec.kind {
        case .keyboard:
            if down { pressHid(spec.usbHid) } else { releaseHid(spec.usbHid) }
        case .mouseButton:
            guard let btn = spec.mouseButton else { return }
            if down { pressMouse(btn) } else { releaseMouse(btn) }
        case .mouseWheel:
            if down {
                session?.send(.mouseWheel(dx: 0, dy: spec.wheelDeltaY))
            }
        }
    }

    private func pressHid(_ hid: UInt16) {
        let count = keyRefCount[hid] ?? 0
        keyRefCount[hid] = count + 1
        if count == 0 {
            session?.send(.keyEvent(usbHid: hid, down: true))
        }
    }

    private func releaseHid(_ hid: UInt16) {
        let count = keyRefCount[hid] ?? 0
        if count <= 1 {
            keyRefCount.removeValue(forKey: hid)
            if count == 1 {
                session?.send(.keyEvent(usbHid: hid, down: false))
            }
        } else {
            keyRefCount[hid] = count - 1
        }
    }

    private func pressMouse(_ btn: ZhichiProto.MouseButton) {
        let count = mouseRefCount[btn] ?? 0
        mouseRefCount[btn] = count + 1
        if count == 0 {
            session?.send(.mouseButton(button: btn, down: true))
        }
    }

    private func releaseMouse(_ btn: ZhichiProto.MouseButton) {
        let count = mouseRefCount[btn] ?? 0
        if count <= 1 {
            mouseRefCount.removeValue(forKey: btn)
            if count == 1 {
                session?.send(.mouseButton(button: btn, down: false))
            }
        } else {
            mouseRefCount[btn] = count - 1
        }
    }

    private func emitRelativeMouse(dx: Double, dy: Double, remX: Double, remY: Double) -> (Double, Double) {
        let totalX = remX + dx
        let totalY = remY + dy
        let ix = Int(totalX.rounded(.towardZero))
        let iy = Int(totalY.rounded(.towardZero))
        if ix != 0 || iy != 0 {
            let cdx = Int16(max(-32000, min(32000, ix)))
            let cdy = Int16(max(-32000, min(32000, iy)))
            session?.send(.mouseMoveRelative(dx: cdx, dy: cdy))
        }
        return (totalX - Double(ix), totalY - Double(iy))
    }

    func releaseAllBindings() {
        for (hid, _) in keyRefCount {
            session?.send(.keyEvent(usbHid: hid, down: false))
        }
        keyRefCount.removeAll()
        for (btn, _) in mouseRefCount {
            session?.send(.mouseButton(button: btn, down: false))
        }
        mouseRefCount.removeAll()
        activeTouches.removeAll()
        toggledControlIds.removeAll()
        pressedControlIds.removeAll()
        joystickKnobOffsets.removeAll()
        joystickSprinting.removeAll()
    }

    // MARK: - Minimalist Monochrome Rendering

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }

        for ctrl in visibleControls {
            let f = frameFor(ctrl)
            let alpha = CGFloat(max(0.05, min(1.0, ctrl.opacity)))
            let isPressed = pressedControlIds.contains(ctrl.id) || toggledControlIds.contains(ctrl.id)

            switch ctrl.type {
            case .cameraPad:
                // Ultra-subtle dashed border only when opacity > 0.25; nearly invisible in play
                if alpha > 0.22 {
                    let path = UIBezierPath(roundedRect: f, cornerRadius: 14)
                    ctx.saveGState()
                    ctx.setStrokeColor(UIColor.white.withAlphaComponent(alpha * 0.4).cgColor)
                    ctx.setLineWidth(1.0)
                    ctx.setLineDash(phase: 0, lengths: [5, 5])
                    ctx.addPath(path.cgPath)
                    ctx.strokePath()
                    ctx.restoreGState()
                }

            case .joystick:
                let sprinting = joystickSprinting.contains(ctrl.id)
                let ringPath = UIBezierPath(ovalIn: f)
                ctx.setFillColor(UIColor(white: 0.08, alpha: alpha * 0.52).cgColor)
                ctx.addPath(ringPath.cgPath)
                ctx.fillPath()

                ctx.setStrokeColor(UIColor.white.withAlphaComponent(sprinting ? 0.95 : alpha * 0.65).cgColor)
                ctx.setLineWidth(sprinting ? 2.0 : 1.2)
                ctx.addPath(ringPath.cgPath)
                ctx.strokePath()

                // Thumbstick knob
                let knobOff = joystickKnobOffsets[ctrl.id] ?? .zero
                let knobR = min(f.width, f.height) * 0.22
                let knobRect = CGRect(
                    x: f.midX + knobOff.x - knobR,
                    y: f.midY + knobOff.y - knobR,
                    width: knobR * 2,
                    height: knobR * 2
                )
                ctx.setFillColor(UIColor.white.withAlphaComponent(isPressed ? 0.92 : alpha * 0.72).cgColor)
                ctx.fillEllipse(in: knobRect)

                drawCenteredLabel(
                    sprinting ? "冲刺" : ctrl.label,
                    in: CGRect(x: f.minX, y: f.minY + 6, width: f.width, height: 18),
                    fontSize: 10,
                    color: UIColor.white.withAlphaComponent(alpha * 0.75)
                )

            case .keyButton, .toggleGroup:
                let isHiddenToggle = ctrl.type == .toggleGroup && (store?.isGroupCurrentlyHidden(ctrl.targetGroupId) ?? false)
                let fillActive = isPressed || isHiddenToggle
                let path = UIBezierPath(ovalIn: f)
                ctx.setFillColor(
                    (fillActive
                        ? UIColor.white.withAlphaComponent(min(0.92, alpha + 0.2))
                        : UIColor(white: 0.10, alpha: alpha * 0.68)).cgColor
                )
                ctx.addPath(path.cgPath)
                ctx.fillPath()

                ctx.setStrokeColor(UIColor.white.withAlphaComponent(fillActive ? 0.98 : alpha * 0.72).cgColor)
                ctx.setLineWidth(fillActive ? 1.8 : 1.1)
                ctx.addPath(path.cgPath)
                ctx.strokePath()

                let title = ctrl.type == .toggleGroup
                    ? (isHiddenToggle ? "显示" : ctrl.label)
                    : ctrl.label
                drawCenteredLabel(
                    title,
                    in: f.insetBy(dx: 4, dy: 4),
                    fontSize: title.count > 3 ? 11 : 13,
                    color: fillActive ? UIColor.black : UIColor.white.withAlphaComponent(min(1.0, alpha + 0.2))
                )
            }
        }
    }

    private func drawCenteredLabel(_ text: String, in rect: CGRect, fontSize: CGFloat, color: UIColor) {
        let style = NSMutableParagraphStyle()
        style.alignment = .center
        style.lineBreakMode = .byTruncatingTail
        let attrs: [NSAttributedString.Key: Any] = [
            .font: UIFont.systemFont(ofSize: fontSize, weight: .semibold),
            .foregroundColor: color,
            .paragraphStyle: style,
        ]
        let ns = text as NSString
        let size = ns.boundingRect(
            with: rect.size,
            options: [.usesLineFragmentOrigin],
            attributes: attrs,
            context: nil
        ).size
        let drawRect = CGRect(
            x: rect.minX,
            y: rect.midY - size.height * 0.5,
            width: rect.width,
            height: size.height
        )
        ns.draw(in: drawRect, withAttributes: attrs)
    }
}

// MARK: - Visual Layout Editor Overlay (SwiftUI)

struct GameKeymapEditorOverlay: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var store: GameKeymapStore
    @State private var selectedControlId: String?
    @State private var inspectingControl: KeymapControl?
    @State private var dragStartNorm: [String: CGPoint] = [:]

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    var body: some View {
        GeometryReader { geo in
            ZStack {
                Color.black.opacity(0.32)
                    .ignoresSafeArea()
                    .onTapGesture { selectedControlId = nil }

                if let scheme = store.activeScheme {
                    ForEach(scheme.controls) { ctrl in
                        editableControlView(ctrl, canvasSize: geo.size)
                    }
                }

                // Top minimalist editor bar (adaptive frosted glass)
                VStack {
                    HStack(spacing: 8) {
                        Text(store.activeScheme?.name ?? "布局编辑")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundColor(palette.primaryText)
                            .lineLimit(1)

                        Spacer()

                        addChip("按键", type: .keyButton)
                        addChip("摇杆", type: .joystick)
                        addChip("视角区", type: .cameraPad)
                        addChip("显隐键", type: .toggleGroup)

                        if let selId = selectedControlId,
                           let ctrl = store.activeScheme?.controls.first(where: { $0.id == selId }) {
                            Button {
                                inspectingControl = ctrl
                            } label: {
                                Text("属性")
                                    .font(.system(size: 12.5, weight: .semibold))
                                    .foregroundColor(palette.primaryText)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 7)
                                    .background(palette.controlFillStrong)
                                    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                            }
                        }

                        Button {
                            store.save()
                            store.editing = false
                        } label: {
                            Text("完成")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundColor(palette.accentForeground)
                                .padding(.horizontal, 14)
                                .padding(.vertical, 7)
                                .background(palette.accentFill)
                                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(.ultraThinMaterial)
                    .background(palette.overlayTint)
                    .overlay(
                        Rectangle()
                            .frame(height: 0.6)
                            .foregroundColor(palette.strongBorder),
                        alignment: .bottom
                    )
                    Spacer()
                }
            }
        }
        .sheet(item: $inspectingControl) { ctrl in
            KeymapControlInspectorSheet(
                control: ctrl,
                onSave: { updated in
                    store.updateControl(updated)
                    inspectingControl = nil
                },
                onDelete: {
                    store.deleteControl(ctrl.id)
                    if selectedControlId == ctrl.id { selectedControlId = nil }
                    inspectingControl = nil
                },
                onCancel: { inspectingControl = nil }
            )
        }
    }

    private func addChip(_ title: String, type: KeymapControlType) -> some View {
        Button {
            if let created = store.addControl(type: type) {
                selectedControlId = created.id
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "plus")
                    .font(.system(size: 10.5, weight: .bold))
                Text(title)
                    .font(.system(size: 12, weight: .medium))
            }
            .foregroundColor(palette.primaryText)
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .background(palette.controlFill)
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .stroke(palette.border, lineWidth: 0.6)
            )
            .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
    }

    @ViewBuilder
    private func editableControlView(_ ctrl: KeymapControl, canvasSize: CGSize) -> some View {
        let isSelected = selectedControlId == ctrl.id
        let cx = CGFloat(ctrl.x) * canvasSize.width
        let cy = CGFloat(ctrl.y) * canvasSize.height
        let w = ctrl.type == .cameraPad ? max(80, CGFloat(ctrl.widthRatio) * canvasSize.width) : CGFloat(ctrl.size)
        let h = ctrl.type == .cameraPad ? max(80, CGFloat(ctrl.heightRatio) * canvasSize.height) : CGFloat(ctrl.size)

        ZStack {
            if ctrl.type == .cameraPad {
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .fill(Color.white.opacity(isSelected ? 0.16 : 0.08))
                    .overlay(
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .stroke(Color.white.opacity(isSelected ? 0.95 : 0.45), style: StrokeStyle(lineWidth: isSelected ? 1.8 : 1.0, dash: [6, 4]))
                    )
            } else {
                Circle()
                    .fill(Color(white: 0.12).opacity(0.78))
                    .overlay(
                        Circle()
                            .stroke(Color.white.opacity(isSelected ? 1.0 : 0.6), lineWidth: isSelected ? 2.2 : 1.1)
                    )
            }

            VStack(spacing: 2) {
                Text(ctrl.label)
                    .font(.system(size: ctrl.label.count > 3 ? 11 : 13, weight: .semibold))
                    .foregroundColor(.white)
                    .lineLimit(1)
                if ctrl.type == .keyButton, let spec = GameKeyCatalog.spec(for: ctrl.bindingId) {
                    Text(spec.label)
                        .font(.system(size: 9.5, design: .monospaced))
                        .foregroundColor(.white.opacity(0.6))
                }
            }
            .padding(4)
        }
        .frame(width: w, height: h)
        .position(x: cx, y: cy)
        .onTapGesture {
            if selectedControlId == ctrl.id {
                inspectingControl = ctrl
            } else {
                selectedControlId = ctrl.id
            }
        }
        .gesture(
            DragGesture()
                .onChanged { val in
                    selectedControlId = ctrl.id
                    let start = dragStartNorm[ctrl.id] ?? CGPoint(x: ctrl.x, y: ctrl.y)
                    if dragStartNorm[ctrl.id] == nil {
                        dragStartNorm[ctrl.id] = start
                    }
                    let nx = max(0.03, min(0.97, Double(start.x) + Double(val.translation.width / max(1, canvasSize.width))))
                    let ny = max(0.06, min(0.94, Double(start.y) + Double(val.translation.height / max(1, canvasSize.height))))
                    var updated = ctrl
                    updated.x = nx
                    updated.y = ny
                    store.updateControl(updated)
                }
                .onEnded { _ in
                    dragStartNorm.removeValue(forKey: ctrl.id)
                }
        )
    }
}
