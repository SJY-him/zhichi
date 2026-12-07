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
/// (`GCMouse`), raw hardware keyboard passthrough (`GCKeyboard`), 10-finger native touch,
/// Apple Pencil pressure input, remote cursor overlay, and automatic IME/keyboard avoidance.
final class RemoteCanvasViewController: UIViewController, UIGestureRecognizerDelegate {
    let session: ZhichiSession
    let mtkView = MTKView()
    private(set) var renderer: MetalVideoRenderer?
    private let cursorView = RemoteCursorView()

    var touchMode: Bool = true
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

    private var touchSlots: [ObjectIdentifier: UInt8] = [:]
    private var mouseDragLastPoint: CGPoint?
    private var mouseDragStartPoint: CGPoint?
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

        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        pinch.cancelsTouchesInView = false
        pinch.delegate = self
        view.addGestureRecognizer(pinch)

        let twoFingerPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
        twoFingerPan.minimumNumberOfTouches = 2
        twoFingerPan.maximumNumberOfTouches = 2
        twoFingerPan.cancelsTouchesInView = false
        twoFingerPan.delegate = self
        view.addGestureRecognizer(twoFingerPan)

        observeGameControllers()
        bindExistingControllers()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        setNeedsUpdateOfPrefersPointerLocked()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        updateRemoteCursorAppearance()
    }

    deinit {
        pendingCaretFallback?.cancel()
        NotificationCenter.default.removeObserver(self)
        unbindMouse()
        unbindKeyboard()
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        true
    }

    func resetCanvasTransform() {
        renderer?.zoomScale = 1.0
        renderer?.panOffset = .zero
        savedPanBeforeKeyboard = .zero
        mtkView.setNeedsDisplay()
        updateRemoteCursorAppearance()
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

            // Query Windows Win32/UIA caret; also schedule fast 180ms fallback using last interaction point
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

    // MARK: - Pinch Zoom & Two-Finger Pan

    @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
        guard !canvasLocked, let renderer else { return }
        if gr.state == .changed {
            let next = max(1.0, min(4.0, renderer.zoomScale * gr.scale))
            renderer.zoomScale = next
            if next <= 1.01 {
                renderer.panOffset = .zero
            }
            gr.scale = 1.0
            mtkView.setNeedsDisplay()
            updateRemoteCursorAppearance()
        }
    }

    @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
        guard !canvasLocked, let renderer, renderer.zoomScale > 1.02 else { return }
        if gr.state == .changed {
            let delta = gr.translation(in: mtkView)
            renderer.panOffset = CGPoint(
                x: renderer.panOffset.x + delta.x,
                y: renderer.panOffset.y + delta.y
            )
            gr.setTranslation(.zero, in: mtkView)
            mtkView.setNeedsDisplay()
            updateRemoteCursorAppearance()
        }
    }

    // MARK: - Native Multi-Touch & Apple Pencil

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

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let renderer else { return }
        for touch in touches {
            let loc = touch.location(in: mtkView)
            guard let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) else { continue }
            recordRemoteInteraction(remote)
            if touch.type == .pencil {
                let p = UInt16(max(1, min(1024, Int((touch.force / max(0.01, touch.maximumPossibleForce)) * 1024))))
                session.send(.penEvent(phase: .down, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
            } else if touchMode {
                if let slot = allocSlot(for: touch) {
                    session.send(.touchEvent(slot: slot, phase: .down, x: Int32(remote.x), y: Int32(remote.y)))
                }
            } else {
                mouseDragLastPoint = loc
                mouseDragStartPoint = loc
            }
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let renderer else { return }
        for touch in touches {
            let loc = touch.location(in: mtkView)
            if touch.type == .pencil {
                if let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    let p = UInt16(max(1, min(1024, Int((touch.force / max(0.01, touch.maximumPossibleForce)) * 1024))))
                    session.send(.penEvent(phase: .move, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
                }
            } else if touchMode {
                if let slot = touchSlots[ObjectIdentifier(touch)],
                   let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    session.send(.touchEvent(slot: slot, phase: .move, x: Int32(remote.x), y: Int32(remote.y)))
                }
            } else if let prev = mouseDragLastPoint {
                let dx = Int16(max(-32000, min(32000, Int((loc.x - prev.x) * mouseSpeed))))
                let dy = Int16(max(-32000, min(32000, Int((loc.y - prev.y) * mouseSpeed))))
                mouseDragLastPoint = loc
                if dx != 0 || dy != 0 {
                    session.send(.mouseMoveRelative(dx: dx, dy: dy))
                }
            }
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
            let loc = touch.location(in: mtkView)
            let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) ?? .zero
            if touch.type == .pencil {
                session.send(.penEvent(phase: phase, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: 0))
            } else if touchMode {
                if let slot = touchSlots.removeValue(forKey: ObjectIdentifier(touch)) {
                    session.send(.touchEvent(slot: slot, phase: phase, x: Int32(remote.x), y: Int32(remote.y)))
                }
            } else {
                if phase == .up, let start = mouseDragStartPoint, hypot(loc.x - start.x, loc.y - start.y) < 8 {
                    recordRemoteInteraction(session.cursorPosition)
                    session.send(.mouseButton(button: .left, down: true))
                    session.send(.mouseButton(button: .left, down: false))
                }
                mouseDragLastPoint = nil
                mouseDragStartPoint = nil
            }
        }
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
