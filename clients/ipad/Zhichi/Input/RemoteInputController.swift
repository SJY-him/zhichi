import GameController
import MetalKit
import SwiftUI
import UIKit

/// Native UIKit view controller hosting the Metal video surface, hardware pointer lock
/// (`GCMouse`), raw hardware keyboard passthrough (`GCKeyboard`), 10-finger native touch,
/// and Apple Pencil pressure input.
final class RemoteCanvasViewController: UIViewController {
    let session: ZhichiSession
    let mtkView = MTKView()
    private(set) var renderer: MetalVideoRenderer?

    var touchMode: Bool = true
    var mouseSpeed: Double = 2.2
    var scrollSpeed: Double = 2.5
    var pointerLockEnabled: Bool = true {
        didSet { setNeedsUpdateOfPrefersPointerLocked() }
    }

    private var touchSlots: [ObjectIdentifier: UInt8] = [:]
    private var mouseDragLastPoint: CGPoint?
    private var mouseMoveRemainderX: Double = 0
    private var mouseMoveRemainderY: Double = 0
    private var scrollRemainderX: Double = 0
    private var scrollRemainderY: Double = 0
    private var boundMouse: GCMouse?
    private var boundKeyboard: GCKeyboard?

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

        renderer = MetalVideoRenderer(mtkView: mtkView)
        session.decoder.onPixelBuffer = { [weak self] pb in
            guard let self else { return }
            self.session.markFrameRendered()
            self.renderer?.updateFrame(pb, in: self.mtkView)
        }

        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        pinch.cancelsTouchesInView = false
        view.addGestureRecognizer(pinch)

        observeGameControllers()
        bindExistingControllers()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        setNeedsUpdateOfPrefersPointerLocked()
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
        unbindMouse()
        unbindKeyboard()
    }

    func resetCanvasTransform() {
        renderer?.zoomScale = 1.0
        renderer?.panOffset = .zero
        mtkView.setNeedsDisplay()
    }

    // MARK: - Pinch Zoom

    @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
        guard let renderer else { return }
        if gr.state == .changed {
            let next = max(1.0, min(4.0, renderer.zoomScale * gr.scale))
            renderer.zoomScale = next
            if next <= 1.01 {
                renderer.panOffset = .zero
            }
            gr.scale = 1.0
            mtkView.setNeedsDisplay()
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
            if touch.type == .pencil {
                let p = UInt16(max(1, min(1024, Int((touch.force / max(0.01, touch.maximumPossibleForce)) * 1024))))
                session.send(.penEvent(phase: .down, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
            } else if touchMode {
                if let slot = allocSlot(for: touch) {
                    session.send(.touchEvent(slot: slot, phase: .down, x: Int32(remote.x), y: Int32(remote.y)))
                }
            } else {
                mouseDragLastPoint = loc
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
                if phase == .up, let prev = mouseDragLastPoint, hypot(loc.x - prev.x, loc.y - prev.y) < 6 {
                    session.send(.mouseButton(button: .left, down: true))
                    session.send(.mouseButton(button: .left, down: false))
                }
                mouseDragLastPoint = nil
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
            self?.session.send(.mouseButton(button: .left, down: pressed))
        }
        input.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.session.send(.mouseButton(button: .right, down: pressed))
        }
        input.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
            self?.session.send(.mouseButton(button: .middle, down: pressed))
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
    let mouseSpeed: Double
    let scrollSpeed: Double
    let pointerLockEnabled: Bool
    let resetTrigger: Int

    func makeUIViewController(context: Context) -> RemoteCanvasViewController {
        RemoteCanvasViewController(session: session)
    }

    func updateUIViewController(_ uiViewController: RemoteCanvasViewController, context: Context) {
        uiViewController.touchMode = touchMode
        uiViewController.mouseSpeed = mouseSpeed
        uiViewController.scrollSpeed = scrollSpeed
        uiViewController.pointerLockEnabled = pointerLockEnabled
        if context.coordinator.lastResetTrigger != resetTrigger {
            context.coordinator.lastResetTrigger = resetTrigger
            uiViewController.resetCanvasTransform()
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    final class Coordinator {
        var lastResetTrigger: Int = 0
    }
}
