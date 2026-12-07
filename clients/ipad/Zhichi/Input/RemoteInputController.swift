import Combine
import GameController
import MetalKit
import SwiftUI
import UIKit

/// Minimalist monochrome pointer view tracking Windows remote cursor coordinates
/// when using hardware mouse or virtual trackpad; auto-hides in 3D game lock mode.
private final class RemoteCursorView: UIView {
    override init(frame: CGRect) {
        super.init(frame: CGRect(x: 0, y: 0, width: 18, height: 22))
        backgroundColor = .clear
        isUserInteractionEnabled = false
    }

    required init?(coder: NSCoder) { fatalError() }

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        let path = UIBezierPath()
        path.move(to: CGPoint(x: 1, y: 1))
        path.addLine(to: CGPoint(x: 1, y: 18))
        path.addLine(to: CGPoint(x: 5.5, y: 13.8))
        path.addLine(to: CGPoint(x: 9.2, y: 20))
        path.addLine(to: CGPoint(x: 11.4, y: 18.8))
        path.addLine(to: CGPoint(x: 7.8, y: 12.6))
        path.addLine(to: CGPoint(x: 14, y: 12.6))
        path.close()

        ctx.setFillColor(UIColor.white.cgColor)
        ctx.setStrokeColor(UIColor.black.cgColor)
        ctx.setLineWidth(1.4)
        ctx.addPath(path.cgPath)
        ctx.drawPath(using: .fillStroke)
    }
}

/// Native UIKit view controller hosting the Metal video surface, hardware pointer lock
/// (`GCMouse`), raw hardware keyboard passthrough (`GCKeyboard`), full 10-finger native
/// Windows touch pass-through (zero gesture conflict), native Windows Ink Apple Pencil
/// pressure input, complete relative-mouse touch gestures, remote cursor overlay,
/// and automatic IME/keyboard avoidance.
final class RemoteCanvasViewController: UIViewController {
    let session: ZhichiSession
    let mtkView = MTKView()
    private(set) var renderer: MetalVideoRenderer?
    private let cursorView = RemoteCursorView()

    var touchMode: Bool = true {
        didSet {
            if oldValue != touchMode {
                releaseAllActiveTouches()
                updateRemoteCursorAppearance()
            }
        }
    }
    var canvasLocked: Bool = false
    var virtualMouseActive: Bool = false {
        didSet { updateRemoteCursorAppearance() }
    }
    var mouseSpeed: Double = 2.2
    var scrollSpeed: Double = 2.5
    var pointerLockEnabled: Bool = true {
        didSet { setNeedsUpdateOfPrefersPointerLocked() }
    }

    private var keyboardAvoidanceActive = false
    private var activeKeyboardHeight: CGFloat = 0
    private var savedPanBeforeKeyboard: CGPoint = .zero
    private var pendingCaretFallback: DispatchWorkItem?

    private var lastRemoteInteractionPoint: CGPoint?
    private var lastInteractionAt: Date?

    // Native 10-finger Windows touch + Apple Pencil state
    private var touchSlots: [ObjectIdentifier: UInt8] = [:]
    private var slotLastRemote: [UInt8: CGPoint] = [:]
    private var activePencilTouch: ObjectIdentifier?
    private var pencilLastRemote: CGPoint = .zero

    // Relative-mouse touch gesture state (when touchMode == false)
    private var mouseTouches: [ObjectIdentifier: CGPoint] = [:]
    private var mousePrimaryTouch: ObjectIdentifier?
    private var mousePrimaryDownPoint: CGPoint = .zero
    private var mousePrimaryMoved: Bool = false
    private var mouseLongPressFired: Bool = false
    private var mouseLongPressWork: DispatchWorkItem?
    private var mouseTouchRemX: Double = 0
    private var mouseTouchRemY: Double = 0

    private var twoFingerActive: Bool = false
    private var twoFingerStartTime: Date = .distantPast
    private var twoFingerStartDist: CGFloat = 1
    private var twoFingerPrevDist: CGFloat = 1
    private var twoFingerStartMid: CGPoint = .zero
    private var twoFingerPrevMid: CGPoint = .zero
    private var twoFingerIsZoom: Bool = false
    private var twoFingerMoved: Bool = false
    private var twoFingerScrollRemX: Double = 0
    private var twoFingerScrollRemY: Double = 0

    // Hardware mouse/keyboard state
    private var mouseMoveRemainderX: Double = 0
    private var mouseMoveRemainderY: Double = 0
    private var scrollRemainderX: Double = 0
    private var scrollRemainderY: Double = 0
    private var boundMouse: GCMouse?
    private var boundKeyboard: GCKeyboard?
    private var cancellables: Set<AnyCancellable> = []

    init(session: ZhichiSession) {
        self.session = session
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not supported") }

    override var prefersPointerLocked: Bool {
        pointerLockEnabled && GCMouse.current != nil
    }

    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = UIColor(white: 0.05, alpha: 1.0)
        view.isMultipleTouchEnabled = true

        mtkView.frame = view.bounds
        mtkView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        mtkView.isMultipleTouchEnabled = true
        view.addSubview(mtkView)

        cursorView.isHidden = true
        view.addSubview(cursorView)

        renderer = MetalVideoRenderer(mtkView: mtkView)
        session.decoder.onPixelBuffer = { [weak self] pb in
            guard let self else { return }
            self.session.markFrameRendered()
            self.renderer?.updateFrame(pb, in: self.mtkView)
        }
        session.onTextCaretRect = { [weak self] rect in
            self?.handleTextCaretResponse(rect)
        }

        // Observe remote cursor updates for hardware/virtual mouse cursor overlay
        session.$cursorPosition
            .combineLatest(session.$cursorVisible)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _, _ in
                self?.updateRemoteCursorAppearance()
            }
            .store(in: &cancellables)

        observeGameControllers()
        bindExistingControllers()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        setNeedsUpdateOfPrefersPointerLocked()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        releaseAllActiveTouches()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        updateRemoteCursorAppearance()
    }

    deinit {
        pendingCaretFallback?.cancel()
        mouseLongPressWork?.cancel()
        releaseAllActiveTouches()
        NotificationCenter.default.removeObserver(self)
        unbindMouse()
        unbindKeyboard()
    }

    func resetCanvasTransform() {
        renderer?.zoomScale = 1.0
        renderer?.panOffset = .zero
        savedPanBeforeKeyboard = .zero
        mtkView.setNeedsDisplay()
        updateRemoteCursorAppearance()
    }

    func releaseAllActiveTouches() {
        cancelMouseLongPress()
        if activePencilTouch != nil {
            activePencilTouch = nil
            session.send(.penEvent(
                phase: .up,
                flags: 0,
                x: Int32(pencilLastRemote.x),
                y: Int32(pencilLastRemote.y),
                pressure: 0
            ))
        }
        if !touchSlots.isEmpty {
            let slots = Array(touchSlots.values)
            touchSlots.removeAll()
            for slot in slots {
                let pt = slotLastRemote.removeValue(forKey: slot) ?? .zero
                session.send(.touchEvent(slot: slot, phase: .up, x: Int32(pt.x), y: Int32(pt.y)))
            }
        }
        slotLastRemote.removeAll()
        mouseTouches.removeAll()
        mousePrimaryTouch = nil
        twoFingerActive = false
        twoFingerIsZoom = false
        twoFingerMoved = false
    }

    // MARK: - Keyboard + IME Candidate Window Avoidance

    func setKeyboardAvoidance(visible: Bool, keyboardHeight: CGFloat) {
        if visible {
            let wasActive = keyboardAvoidanceActive
            if !wasActive {
                savedPanBeforeKeyboard = renderer?.panOffset ?? .zero
                keyboardAvoidanceActive = true
            }
            activeKeyboardHeight = keyboardHeight

            pendingCaretFallback?.cancel()
            session.queryTextCaret()
            let fallback = DispatchWorkItem { [weak self] in
                self?.applyAvoidanceForRect(nil)
            }
            pendingCaretFallback = fallback
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.18, execute: fallback)
        } else {
            pendingCaretFallback?.cancel()
            pendingCaretFallback = nil
            if keyboardAvoidanceActive {
                keyboardAvoidanceActive = false
                activeKeyboardHeight = 0
                renderer?.panOffset = savedPanBeforeKeyboard
                mtkView.setNeedsDisplay()
                updateRemoteCursorAppearance()
            }
        }
    }

    private func handleTextCaretResponse(_ rect: CGRect?) {
        guard keyboardAvoidanceActive else { return }
        pendingCaretFallback?.cancel()
        pendingCaretFallback = nil
        applyAvoidanceForRect(rect)
    }

    private func applyAvoidanceForRect(_ caretRect: CGRect?) {
        guard keyboardAvoidanceActive, let renderer else { return }
        let viewSize = mtkView.bounds.size
        guard viewSize.width > 0, viewSize.height > 0 else { return }

        let dt = lastInteractionAt.map { Date().timeIntervalSince($0) }
        var targetRect: CGRect?
        if let rect = caretRect,
           isPlausibleRemoteCaretRect(rect, recentTapPoint: lastRemoteInteractionPoint, timeSinceTap: dt) {
            targetRect = rect
        } else if let tap = lastRemoteInteractionPoint {
            targetRect = CGRect(x: tap.x - 4, y: tap.y - 24, width: 8, height: 32)
        } else if session.cursorPosition != .zero {
            let c = session.cursorPosition
            targetRect = CGRect(x: c.x - 4, y: c.y - 24, width: 8, height: 32)
        }

        guard let target = targetRect else { return }
        let effScale = renderer.effectiveScale(for: viewSize)
        let baseOrigin = renderer.drawnOrigin(for: viewSize, panOverride: savedPanBeforeKeyboard)
        let nextPan = computeKeyboardAvoidancePanOffset(
            basePan: savedPanBeforeKeyboard,
            effScale: effScale,
            baseOrigin: baseOrigin,
            viewportSize: viewSize,
            keyboardHeight: activeKeyboardHeight,
            targetRemoteRect: target
        )
        renderer.panOffset = nextPan
        mtkView.setNeedsDisplay()
        updateRemoteCursorAppearance()
    }

    private func recordRemoteInteraction(_ pt: CGPoint) {
        lastRemoteInteractionPoint = pt
        lastInteractionAt = Date()
    }

    // MARK: - Remote Cursor Overlay

    private func updateRemoteCursorAppearance() {
        guard let renderer else { return }
        let shouldShow = session.state == .connected
            && session.cursorVisible
            && (!touchMode || virtualMouseActive || boundMouse != nil)
        cursorView.isHidden = !shouldShow
        guard shouldShow else { return }
        let pt = renderer.remotePointToView(session.cursorPosition, viewSize: mtkView.bounds.size)
        cursorView.frame.origin = CGPoint(x: pt.x - 1, y: pt.y - 1)
    }

    // MARK: - Native Multi-Touch, Apple Pencil & Relative-Mouse Gestures

    private func allocSlot(for touch: UITouch) -> UInt8? {
        let key = ObjectIdentifier(touch)
        if let existing = touchSlots[key] { return existing }
        let used = Set(touchSlots.values)
        for s in UInt8(0)..<10 where !used.contains(s) {
            touchSlots[key] = s
            return s
        }
        return nil
    }

    private func extractPenPressure(_ touch: UITouch) -> UInt16 {
        if touch.maximumPossibleForce > 0.01 {
            let norm = max(0.0, min(1.0, touch.force / touch.maximumPossibleForce))
            return UInt16(max(1, min(1024, Int((norm * 1024.0).rounded()))))
        }
        return 512
    }

    private func cancelMouseLongPress() {
        mouseLongPressWork?.cancel()
        mouseLongPressWork = nil
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let renderer else { return }
        for touch in touches {
            let key = ObjectIdentifier(touch)
            let loc = touch.location(in: mtkView)

            // Apple Pencil always streams directly to native Windows Ink (PT_PEN)
            if touch.type == .pencil {
                guard let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) else { continue }
                recordRemoteInteraction(remote)
                activePencilTouch = key
                pencilLastRemote = remote
                let p = extractPenPressure(touch)
                session.send(.penEvent(phase: .down, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
                continue
            }

            // Full native 10-finger Windows touch mode: zero local pinch/pan interception
            if touchMode {
                guard let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) else { continue }
                recordRemoteInteraction(remote)
                if let slot = allocSlot(for: touch) {
                    slotLastRemote[slot] = remote
                    session.send(.touchEvent(slot: slot, phase: .down, x: Int32(remote.x), y: Int32(remote.y)))
                }
                continue
            }

            // Relative-mouse touch mode (1-finger move/tap/long-press-right-click + 2-finger scroll/zoom/right-tap)
            mouseTouches[key] = loc
            if mouseTouches.count == 1 && !twoFingerActive {
                if let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    recordRemoteInteraction(remote)
                }
                mousePrimaryTouch = key
                mousePrimaryDownPoint = loc
                mousePrimaryMoved = false
                mouseLongPressFired = false
                mouseTouchRemX = 0
                mouseTouchRemY = 0
                scheduleMouseLongPress(for: key)
            } else if mouseTouches.count == 2 {
                cancelMouseLongPress()
                let pts = Array(mouseTouches.values)
                let mid = CGPoint(x: (pts[0].x + pts[1].x) * 0.5, y: (pts[0].y + pts[1].y) * 0.5)
                let dist = max(1.0, hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y))
                twoFingerActive = true
                twoFingerStartTime = Date()
                twoFingerStartDist = dist
                twoFingerPrevDist = dist
                twoFingerStartMid = mid
                twoFingerPrevMid = mid
                twoFingerIsZoom = false
                twoFingerMoved = false
                twoFingerScrollRemX = 0
                twoFingerScrollRemY = 0
            } else if mouseTouches.count > 2 {
                cancelMouseLongPress()
                twoFingerMoved = true
            }
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let renderer else { return }
        var mouseModeMoved = false

        for touch in touches {
            let key = ObjectIdentifier(touch)
            let loc = touch.location(in: mtkView)

            if touch.type == .pencil && activePencilTouch == key {
                if let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    pencilLastRemote = remote
                    let p = extractPenPressure(touch)
                    session.send(.penEvent(phase: .move, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
                }
                continue
            }

            if touchMode {
                if let slot = touchSlots[key],
                   let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    slotLastRemote[slot] = remote
                    session.send(.touchEvent(slot: slot, phase: .move, x: Int32(remote.x), y: Int32(remote.y)))
                }
                continue
            }

            if mouseTouches[key] != nil {
                if !twoFingerActive && mousePrimaryTouch == key, let prev = mouseTouches[key] {
                    let totalDist = hypot(loc.x - mousePrimaryDownPoint.x, loc.y - mousePrimaryDownPoint.y)
                    if totalDist > 8 {
                        mousePrimaryMoved = true
                        cancelMouseLongPress()
                    }
                    mouseTouchRemX += Double(loc.x - prev.x) * mouseSpeed
                    mouseTouchRemY += Double(loc.y - prev.y) * mouseSpeed
                    let ix = Int(mouseTouchRemX.rounded(.towardZero))
                    let iy = Int(mouseTouchRemY.rounded(.towardZero))
                    mouseTouchRemX -= Double(ix)
                    mouseTouchRemY -= Double(iy)
                    if ix != 0 || iy != 0 {
                        let cdx = Int16(max(-32000, min(32000, ix)))
                        let cdy = Int16(max(-32000, min(32000, iy)))
                        session.send(.mouseMoveRelative(dx: cdx, dy: cdy))
                    }
                }
                mouseTouches[key] = loc
                mouseModeMoved = true
            }
        }

        if mouseModeMoved && twoFingerActive && mouseTouches.count == 2 {
            handleTwoFingerMouseMove(renderer: renderer)
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        finishTouches(touches, phase: .up)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        finishTouches(touches, phase: .cancel)
    }

    private func finishTouches(_ touches: Set<UITouch>, phase: ZhichiProto.TouchPhase) {
        guard let renderer else { return }
        for touch in touches {
            let key = ObjectIdentifier(touch)
            let loc = touch.location(in: mtkView)

            if touch.type == .pencil && activePencilTouch == key {
                activePencilTouch = nil
                let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) ?? pencilLastRemote
                session.send(.penEvent(phase: phase, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: 0))
                continue
            }

            if touchMode {
                if let slot = touchSlots.removeValue(forKey: key) {
                    let fallback = slotLastRemote.removeValue(forKey: slot) ?? .zero
                    let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) ?? fallback
                    session.send(.touchEvent(slot: slot, phase: phase, x: Int32(remote.x), y: Int32(remote.y)))
                }
                continue
            }

            if mouseTouches.removeValue(forKey: key) != nil {
                if mousePrimaryTouch == key {
                    cancelMouseLongPress()
                    if phase == .up && !twoFingerActive && !mousePrimaryMoved && !mouseLongPressFired {
                        recordRemoteInteraction(session.cursorPosition)
                        session.send(.mouseButton(button: .left, down: true))
                        session.send(.mouseButton(button: .left, down: false))
                    }
                    mousePrimaryTouch = nil
                }

                if mouseTouches.isEmpty {
                    if phase == .up && twoFingerActive && !twoFingerMoved {
                        let elapsed = Date().timeIntervalSince(twoFingerStartTime)
                        if elapsed < 0.28 {
                            session.send(.mouseButton(button: .right, down: true))
                            session.send(.mouseButton(button: .right, down: false))
                        }
                    }
                    twoFingerActive = false
                    twoFingerIsZoom = false
                    twoFingerMoved = false
                }
            }
        }
    }

    private func scheduleMouseLongPress(for touchKey: ObjectIdentifier) {
        cancelMouseLongPress()
        let work = DispatchWorkItem { [weak self] in
            guard let self,
                  !self.touchMode,
                  self.mouseTouches.count == 1,
                  self.mousePrimaryTouch == touchKey,
                  !self.mousePrimaryMoved,
                  !self.twoFingerActive else { return }
            self.mouseLongPressFired = true
            let gen = UIImpactFeedbackGenerator(style: .medium)
            gen.impactOccurred()
            self.session.send(.mouseButton(button: .right, down: true))
            self.session.send(.mouseButton(button: .right, down: false))
        }
        mouseLongPressWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: work)
    }

    private func handleTwoFingerMouseMove(renderer: MetalVideoRenderer) {
        let pts = Array(mouseTouches.values)
        guard pts.count == 2 else { return }
        let mid = CGPoint(x: (pts[0].x + pts[1].x) * 0.5, y: (pts[0].y + pts[1].y) * 0.5)
        let dist = max(1.0, hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y))

        let midTravel = hypot(mid.x - twoFingerStartMid.x, mid.y - twoFingerStartMid.y)
        let distDeltaTotal = abs(dist - twoFingerStartDist)
        if midTravel > 10 || distDeltaTotal > 12 {
            twoFingerMoved = true
        }

        // Decide pinch-zoom vs remote two-finger scroll
        if !twoFingerIsZoom && !canvasLocked {
            let ratio = dist / max(1.0, twoFingerStartDist)
            if abs(ratio - 1.0) > 0.14 && distDeltaTotal > midTravel * 0.9 {
                twoFingerIsZoom = true
            }
        }

        if twoFingerIsZoom && !canvasLocked {
            let factor = dist / max(1.0, twoFingerPrevDist)
            let nextScale = max(1.0, min(4.0, renderer.zoomScale * factor))
            renderer.zoomScale = nextScale
            if nextScale <= 1.01 {
                renderer.panOffset = .zero
            } else {
                renderer.panOffset = CGPoint(
                    x: renderer.panOffset.x + (mid.x - twoFingerPrevMid.x),
                    y: renderer.panOffset.y + (mid.y - twoFingerPrevMid.y)
                )
            }
            mtkView.setNeedsDisplay()
            updateRemoteCursorAppearance()
        } else if renderer.zoomScale > 1.02 && !canvasLocked {
            // Two-finger pan canvas while zoomed in
            renderer.panOffset = CGPoint(
                x: renderer.panOffset.x + (mid.x - twoFingerPrevMid.x),
                y: renderer.panOffset.y + (mid.y - twoFingerPrevMid.y)
            )
            mtkView.setNeedsDisplay()
            updateRemoteCursorAppearance()
        } else {
            // Two-finger remote mouse wheel scroll
            let dMidX = Double(mid.x - twoFingerPrevMid.x) * scrollSpeed * 2.2
            let dMidY = Double(mid.y - twoFingerPrevMid.y) * scrollSpeed * 2.2
            twoFingerScrollRemX += dMidX
            twoFingerScrollRemY += dMidY
            let sx = Int(twoFingerScrollRemX.rounded(.towardZero))
            let sy = Int(twoFingerScrollRemY.rounded(.towardZero))
            twoFingerScrollRemX -= Double(sx)
            twoFingerScrollRemY -= Double(sy)
            if sx != 0 || sy != 0 {
                session.send(.mouseWheel(
                    dx: Int16(max(-32000, min(32000, sx))),
                    dy: Int16(max(-32000, min(32000, sy)))
                ))
            }
        }

        twoFingerPrevDist = dist
        twoFingerPrevMid = mid
    }

    // MARK: - Hardware Mouse & Keyboard (GameController)

    private func observeGameControllers() {
        let nc = NotificationCenter.default
        nc.addObserver(self, selector: #selector(onMouseConnected(_:)), name: .GCMouseDidConnect, object: nil)
        nc.addObserver(self, selector: #selector(onMouseDisconnected(_:)), name: .GCMouseDidDisconnect, object: nil)
        nc.addObserver(self, selector: #selector(onKeyboardConnected(_:)), name: .GCKeyboardDidConnect, object: nil)
        nc.addObserver(self, selector: #selector(onKeyboardDisconnected(_:)), name: .GCKeyboardDidDisconnect, object: nil)
    }

    private func bindExistingControllers() {
        if let mouse = GCMouse.current { bindMouse(mouse) }
        if let kb = GCKeyboard.coalesced { bindKeyboard(kb) }
    }

    @objc private func onMouseConnected(_ n: Notification) {
        if let mouse = n.object as? GCMouse { bindMouse(mouse) }
    }

    @objc private func onMouseDisconnected(_ n: Notification) {
        unbindMouse()
        setNeedsUpdateOfPrefersPointerLocked()
        updateRemoteCursorAppearance()
    }

    @objc private func onKeyboardConnected(_ n: Notification) {
        if let kb = n.object as? GCKeyboard { bindKeyboard(kb) }
    }

    @objc private func onKeyboardDisconnected(_ n: Notification) {
        unbindKeyboard()
    }

    private func bindMouse(_ mouse: GCMouse) {
        unbindMouse()
        boundMouse = mouse
        setNeedsUpdateOfPrefersPointerLocked()
        updateRemoteCursorAppearance()

        guard let input = mouse.mouseInput else { return }
        input.mouseMovedHandler = { [weak self] _, dx, dy in
            guard let self else { return }
            self.mouseMoveRemainderX += Double(dx) * self.mouseSpeed
            self.mouseMoveRemainderY += Double(-dy) * self.mouseSpeed
            let ix = Int(self.mouseMoveRemainderX.rounded(.towardZero))
            let iy = Int(self.mouseMoveRemainderY.rounded(.towardZero))
            self.mouseMoveRemainderX -= Double(ix)
            self.mouseMoveRemainderY -= Double(iy)
            if ix != 0 || iy != 0 {
                let cdx = Int16(max(-32000, min(32000, ix)))
                let cdy = Int16(max(-32000, min(32000, iy)))
                self.session.send(.mouseMoveRelative(dx: cdx, dy: cdy))
            }
        }
        input.leftButton.pressedChangedHandler = { [weak self] _, _, pressed in
            guard let self else { return }
            if pressed {
                self.recordRemoteInteraction(self.session.cursorPosition)
            }
            self.session.send(.mouseButton(button: .left, down: pressed))
        }
        input.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.session.send(.mouseButton(button: .right, down: pressed))
        }
        input.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.session.send(.mouseButton(button: .middle, down: pressed))
        }
        if let aux = input.auxiliaryButtons {
            if aux.count > 0 {
                aux[0].pressedChangedHandler = { [weak self] _, _, pressed in
                    self?.session.send(.mouseButton(button: .back, down: pressed))
                }
            }
            if aux.count > 1 {
                aux[1].pressedChangedHandler = { [weak self] _, _, pressed in
                    self?.session.send(.mouseButton(button: .forward, down: pressed))
                }
            }
        }
        input.scroll.valueChangedHandler = { [weak self] _, xVal, yVal in
            guard let self else { return }
            self.scrollRemainderX += Double(xVal) * self.scrollSpeed * 40.0
            self.scrollRemainderY += Double(yVal) * self.scrollSpeed * 40.0
            let sx = Int(self.scrollRemainderX.rounded(.towardZero))
            let sy = Int(self.scrollRemainderY.rounded(.towardZero))
            self.scrollRemainderX -= Double(sx)
            self.scrollRemainderY -= Double(sy)
            if sx != 0 || sy != 0 {
                self.session.send(.mouseWheel(
                    dx: Int16(max(-32000, min(32000, sx))),
                    dy: Int16(max(-32000, min(32000, sy)))
                ))
            }
        }
    }

    private func unbindMouse() {
        boundMouse?.mouseInput?.mouseMovedHandler = nil
        boundMouse?.mouseInput?.leftButton.pressedChangedHandler = nil
        boundMouse?.mouseInput?.rightButton?.pressedChangedHandler = nil
        boundMouse?.mouseInput?.middleButton?.pressedChangedHandler = nil
        boundMouse?.mouseInput?.auxiliaryButtons?.forEach { $0.pressedChangedHandler = nil }
        boundMouse?.mouseInput?.scroll.valueChangedHandler = nil
        boundMouse = nil
    }

    private func bindKeyboard(_ kb: GCKeyboard) {
        unbindKeyboard()
        boundKeyboard = kb
        kb.keyboardInput?.keyChangedHandler = { [weak self] _, _, keyCode, pressed in
            self?.session.send(.keyEvent(usbHid: UInt16(keyCode.rawValue), down: pressed))
        }
    }

    private func unbindKeyboard() {
        boundKeyboard?.keyboardInput?.keyChangedHandler = nil
        boundKeyboard = nil
    }
}

struct RemoteCanvasRepresentable: UIViewControllerRepresentable {
    let session: ZhichiSession
    let touchMode: Bool
    let canvasLocked: Bool
    let virtualMouseActive: Bool
    let mouseSpeed: Double
    let scrollSpeed: Double
    let pointerLockEnabled: Bool
    let keyboardVisible: Bool
    let keyboardHeight: CGFloat
    let resetTrigger: Int

    func makeUIViewController(context: Context) -> RemoteCanvasViewController {
        RemoteCanvasViewController(session: session)
    }

    func updateUIViewController(_ uiViewController: RemoteCanvasViewController, context: Context) {
        uiViewController.touchMode = touchMode
        uiViewController.canvasLocked = canvasLocked
        uiViewController.virtualMouseActive = virtualMouseActive
        uiViewController.mouseSpeed = mouseSpeed
        uiViewController.scrollSpeed = scrollSpeed
        uiViewController.pointerLockEnabled = pointerLockEnabled

        if context.coordinator.lastResetTrigger != resetTrigger {
            context.coordinator.lastResetTrigger = resetTrigger
            uiViewController.resetCanvasTransform()
        }
        if context.coordinator.lastKeyboardVisible != keyboardVisible
            || (keyboardVisible && abs(context.coordinator.lastKeyboardHeight - keyboardHeight) > 4) {
            context.coordinator.lastKeyboardVisible = keyboardVisible
            context.coordinator.lastKeyboardHeight = keyboardHeight
            uiViewController.setKeyboardAvoidance(visible: keyboardVisible, keyboardHeight: keyboardHeight)
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    final class Coordinator {
        var lastResetTrigger: Int = 0
        var lastKeyboardVisible: Bool = false
        var lastKeyboardHeight: CGFloat = 0
    }
}
