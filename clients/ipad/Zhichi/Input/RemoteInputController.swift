import Combine
import GameController
import MetalKit
import SwiftUI
import UIKit

/// Native UIKit view controller hosting the Metal video surface, hardware pointer lock
/// (`GCMouse`, coordinated with root `ZhichiRootHostingController`), raw hardware keyboard
/// passthrough (`GCKeyboard`), full 10-finger native Windows touch pass-through (zero gesture
/// conflict), native Windows Ink Apple Pencil pressure input, complete relative-mouse touch
/// gestures, and automatic IME/keyboard avoidance.
///
/// NOTE: The real Windows cursor (including custom cursor themes, I-beam, hand, animated
/// cursors, and automatic hide in 3D games) is composited directly by the Windows host
/// into the video stream, so no fake local cursor arrow is ever drawn on iPad.
final class RemoteCanvasViewController: UIViewController, UIGestureRecognizerDelegate {
    let session: ZhichiSession
    let mtkView = MTKView()
    private(set) var renderer: MetalVideoRenderer?

    var touchMode: Bool = true {
        didSet {
            if oldValue != touchMode {
                releaseAllActiveTouches()
            }
        }
    }
    var canvasLocked: Bool = false
    var mouseSpeed: Double = 2.2
    var scrollSpeed: Double = 2.5
    var reverseScroll: Bool = false
    var pointerLockEnabled: Bool = true {
        didSet {
            if oldValue != pointerLockEnabled {
                updateHardwareScrollRecognizers()
                syncRootPointerLock()
            }
        }
    }
    var sharpness: Float = 0.55 {
        didSet {
            if abs(oldValue - sharpness) > 0.001 {
                renderer?.sharpness = sharpness
                mtkView.setNeedsDisplay()
            }
        }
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
    private var lastMouseTapUpTime: Date = .distantPast
    private var lastMouseTapUpPoint: CGPoint = .zero
    private var mouseDragArmed: Bool = false
    private var mouseDragActive: Bool = false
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

    // Hardware mouse/keyboard state (coalesced & thread-safe like verified RustDesk iOS bridge)
    private let mouseDeltaLock = NSLock()
    private var pendingMouseDx: Double = 0
    private var pendingMouseDy: Double = 0
    private var mouseDeltaScheduled: Bool = false
    private var mouseMoveRemainderX: Double = 0
    private var mouseMoveRemainderY: Double = 0
    private var scrollRemainderX: Double = 0
    private var scrollRemainderY: Double = 0
    private var lastDiscreteScrollTranslation: CGPoint = .zero
    private var lastContinuousScrollTranslation: CGPoint = .zero
    private var boundMice: [GCMouse] = []
    private var boundKeyboard: GCKeyboard?

    /// Discrete external mouse scroll wheel (notched wheel) captured via UIKit.
    /// Matches Moonlight iOS / UTM: `maximumNumberOfTouches = 0` + `.indirectPointer`
    /// works reliably under `prefersPointerLocked = true` where `GCMouseInput.scroll` drops ticks.
    private lazy var discreteScrollRecognizer: UIPanGestureRecognizer = {
        let pan = UIPanGestureRecognizer(target: self, action: #selector(handleDiscreteScroll(_:)))
        pan.minimumNumberOfTouches = 0
        pan.maximumNumberOfTouches = 0
        pan.allowedScrollTypesMask = .discrete
        pan.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]
        pan.cancelsTouchesInView = false
        pan.delaysTouchesBegan = false
        pan.delaysTouchesEnded = false
        pan.delegate = self
        return pan
    }()

    /// Continuous scroll (Magic Trackpad, Magic Mouse, free-spin wheel) captured via UIKit.
    private lazy var continuousScrollRecognizer: UIPanGestureRecognizer = {
        let pan = UIPanGestureRecognizer(target: self, action: #selector(handleContinuousScroll(_:)))
        pan.minimumNumberOfTouches = 0
        pan.maximumNumberOfTouches = 0
        pan.allowedScrollTypesMask = .continuous
        pan.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]
        pan.cancelsTouchesInView = false
        pan.delaysTouchesBegan = false
        pan.delaysTouchesEnded = false
        pan.delegate = self
        return pan
    }()

    init(session: ZhichiSession) {
        self.session = session
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not supported") }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = UIColor(white: 0.05, alpha: 1.0)
        view.isMultipleTouchEnabled = true

        mtkView.frame = view.bounds
        mtkView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        mtkView.isUserInteractionEnabled = false
        view.addSubview(mtkView)

        renderer = MetalVideoRenderer(mtkView: mtkView)
        renderer?.sharpness = sharpness
        session.decoder.onPixelBuffer = { [weak self] pb in
            guard let self else { return }
            self.session.markFrameRendered()
            self.renderer?.updateFrame(pb, in: self.mtkView)
        }
        session.onTextCaretRect = { [weak self] rect in
            self?.handleTextCaretResponse(rect)
        }

        observeGameControllers()
        bindExistingControllers()
        view.addGestureRecognizer(discreteScrollRecognizer)
        view.addGestureRecognizer(continuousScrollRecognizer)
        updateHardwareScrollRecognizers()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        let nativeScale = view.window?.screen.nativeScale ?? UIScreen.main.nativeScale
        if abs(mtkView.contentScaleFactor - nativeScale) > 0.01 {
            mtkView.contentScaleFactor = nativeScale
        }
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        updateHardwareScrollRecognizers()
        syncRootPointerLock()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        releaseAllActiveTouches()
        discreteScrollRecognizer.isEnabled = false
        continuousScrollRecognizer.isEnabled = false
        lastDiscreteScrollTranslation = .zero
        lastContinuousScrollTranslation = .zero
        ZhichiPointerLockBridge.shared.update(inSession: false, allowPointerLock: false, captureKeyboard: false)
    }

    deinit {
        pendingCaretFallback?.cancel()
        mouseLongPressWork?.cancel()
        releaseAllActiveTouches()
        ZhichiPointerLockBridge.shared.update(inSession: false, allowPointerLock: false, captureKeyboard: false)
        NotificationCenter.default.removeObserver(self)
        unbindMouse()
        unbindKeyboard()
    }

    private func updateHardwareScrollRecognizers() {
        if discreteScrollRecognizer.isEnabled != pointerLockEnabled {
            discreteScrollRecognizer.isEnabled = pointerLockEnabled
        }
        if continuousScrollRecognizer.isEnabled != pointerLockEnabled {
            continuousScrollRecognizer.isEnabled = pointerLockEnabled
        }
        if !pointerLockEnabled {
            lastDiscreteScrollTranslation = .zero
            lastContinuousScrollTranslation = .zero
        }
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        true
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRequireFailureOf otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        false
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldBeRequiredToFailBy otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        false
    }

    private func syncRootPointerLock() {
        ZhichiPointerLockBridge.shared.update(
            inSession: true,
            allowPointerLock: pointerLockEnabled,
            captureKeyboard: pointerLockEnabled
        )
    }

    func resetCanvasTransform() {
        renderer?.zoomScale = 1.0
        renderer?.panOffset = .zero
        savedPanBeforeKeyboard = .zero
        mtkView.setNeedsDisplay()
    }

    func releaseAllActiveTouches() {
        cancelMouseLongPress()
        if activePencilTouch != nil {
            activePencilTouch = nil
            if session.hostOs == .macOS {
                session.send(.mouseButton(button: .left, down: false))
            } else {
                session.send(.penEvent(
                    phase: .up,
                    flags: 0,
                    x: Int32(pencilLastRemote.x),
                    y: Int32(pencilLastRemote.y),
                    pressure: 0
                ))
            }
        }
        if mouseDragActive {
            mouseDragActive = false
            session.send(.mouseButton(button: .left, down: false))
        }
        mouseDragArmed = false
        lastMouseTapUpTime = .distantPast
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
            if session.hostOs == .macOS {
                applyAvoidanceForRect(nil)
            } else {
                session.queryTextCaret()
                let fallback = DispatchWorkItem { [weak self] in
                    self?.applyAvoidanceForRect(nil)
                }
                pendingCaretFallback = fallback
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.18, execute: fallback)
            }
        } else {
            pendingCaretFallback?.cancel()
            pendingCaretFallback = nil
            if keyboardAvoidanceActive {
                keyboardAvoidanceActive = false
                activeKeyboardHeight = 0
                renderer?.panOffset = savedPanBeforeKeyboard
                mtkView.setNeedsDisplay()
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
    }

    private func recordRemoteInteraction(_ pt: CGPoint) {
        lastRemoteInteractionPoint = pt
        lastInteractionAt = Date()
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
            // CRITICAL: Ignore .indirectPointer / .indirect touches synthesized by iPadOS
            // for external mice/trackpads (while pointer-locked their location is pinned at (0,0),
            // which would yank the Windows cursor to top-left!). External mice go solely via GCMouse.
            guard touch.type == .direct || touch.type == .pencil else { continue }
            let key = ObjectIdentifier(touch)
            let loc = touch.location(in: mtkView)

            // Apple Pencil streams directly to Windows Ink (PT_PEN), or absolute mouse on macOS
            if touch.type == .pencil {
                guard let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) else { continue }
                recordRemoteInteraction(remote)
                activePencilTouch = key
                pencilLastRemote = remote
                if session.hostOs == .macOS {
                    session.send(.mouseMoveAbsolute(x: Int32(remote.x), y: Int32(remote.y)))
                    session.send(.mouseButton(button: .left, down: true))
                } else {
                    let p = extractPenPressure(touch)
                    session.send(.penEvent(phase: .down, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
                }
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

            // Relative-mouse touch mode (1-finger move/tap/tap-and-drag/long-press-right-click + 2-finger scroll/zoom/right-tap)
            mouseTouches[key] = loc
            if mouseTouches.count == 1 && !twoFingerActive {
                if let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    recordRemoteInteraction(remote)
                }
                let sinceLastTap = Date().timeIntervalSince(lastMouseTapUpTime)
                let distFromLastTap = hypot(loc.x - lastMouseTapUpPoint.x, loc.y - lastMouseTapUpPoint.y)
                mouseDragArmed = sinceLastTap < 0.30 && distFromLastTap < 36
                mouseDragActive = false
                mousePrimaryTouch = key
                mousePrimaryDownPoint = loc
                mousePrimaryMoved = false
                mouseLongPressFired = false
                mouseTouchRemX = 0
                mouseTouchRemY = 0
                if !mouseDragArmed {
                    scheduleMouseLongPress(for: key)
                }
            } else if mouseTouches.count == 2 {
                cancelMouseLongPress()
                if mouseDragActive {
                    mouseDragActive = false
                    session.send(.mouseButton(button: .left, down: false))
                }
                mouseDragArmed = false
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
            guard touch.type == .direct || touch.type == .pencil else { continue }
            let key = ObjectIdentifier(touch)
            let loc = touch.location(in: mtkView)

            if touch.type == .pencil && activePencilTouch == key {
                if let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) {
                    pencilLastRemote = remote
                    if session.hostOs == .macOS {
                        session.send(.mouseMoveAbsolute(x: Int32(remote.x), y: Int32(remote.y)))
                    } else {
                        let p = extractPenPressure(touch)
                        session.send(.penEvent(phase: .move, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: p))
                    }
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
                    if mouseDragArmed && !mouseDragActive && totalDist > 5 {
                        mouseDragActive = true
                        mousePrimaryMoved = true
                        cancelMouseLongPress()
                        let gen = UIImpactFeedbackGenerator(style: .light)
                        gen.impactOccurred()
                        session.send(.mouseButton(button: .left, down: true))
                    } else if totalDist > 8 {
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
            guard touch.type == .direct || touch.type == .pencil else { continue }
            let key = ObjectIdentifier(touch)
            let loc = touch.location(in: mtkView)

            if touch.type == .pencil && activePencilTouch == key {
                activePencilTouch = nil
                if session.hostOs == .macOS {
                    session.send(.mouseButton(button: .left, down: false))
                } else {
                    let remote = renderer.viewPointToRemote(loc, viewSize: mtkView.bounds.size) ?? pencilLastRemote
                    session.send(.penEvent(phase: phase, flags: 0, x: Int32(remote.x), y: Int32(remote.y), pressure: 0))
                }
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
                    if mouseDragActive {
                        mouseDragActive = false
                        session.send(.mouseButton(button: .left, down: false))
                        lastMouseTapUpTime = .distantPast
                    } else if phase == .up && !twoFingerActive && !mousePrimaryMoved && !mouseLongPressFired {
                        recordRemoteInteraction(session.cursorPosition)
                        session.send(.mouseButton(button: .left, down: true))
                        session.send(.mouseButton(button: .left, down: false))
                        if mouseDragArmed {
                            lastMouseTapUpTime = .distantPast
                        } else {
                            lastMouseTapUpTime = Date()
                            lastMouseTapUpPoint = loc
                        }
                    } else if mousePrimaryMoved || mouseLongPressFired {
                        lastMouseTapUpTime = .distantPast
                    }
                    mouseDragArmed = false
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
        } else if renderer.zoomScale > 1.02 && !canvasLocked {
            // Two-finger pan canvas while zoomed in
            renderer.panOffset = CGPoint(
                x: renderer.panOffset.x + (mid.x - twoFingerPrevMid.x),
                y: renderer.panOffset.y + (mid.y - twoFingerPrevMid.y)
            )
            mtkView.setNeedsDisplay()
        } else {
            // Two-finger remote mouse wheel scroll
            let sign = reverseScroll ? -1.0 : 1.0
            let dMidX = Double(mid.x - twoFingerPrevMid.x) * scrollSpeed * 2.2 * sign
            let dMidY = Double(mid.y - twoFingerPrevMid.y) * scrollSpeed * 2.2 * sign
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
        nc.addObserver(self, selector: #selector(onMouseConnected(_:)), name: .GCMouseDidBecomeCurrent, object: nil)
        nc.addObserver(self, selector: #selector(onMouseDisconnected(_:)), name: .GCMouseDidDisconnect, object: nil)
        nc.addObserver(self, selector: #selector(onKeyboardConnected(_:)), name: .GCKeyboardDidConnect, object: nil)
        nc.addObserver(self, selector: #selector(onKeyboardDisconnected(_:)), name: .GCKeyboardDidDisconnect, object: nil)
    }

    private func bindExistingControllers() {
        bindAllMice()
        if let kb = GCKeyboard.coalesced { bindKeyboard(kb) }
    }

    @objc private func onMouseConnected(_ n: Notification) {
        bindAllMice()
    }

    @objc private func onMouseDisconnected(_ n: Notification) {
        bindAllMice()
        syncRootPointerLock()
    }

    @objc private func onKeyboardConnected(_ n: Notification) {
        if let kb = n.object as? GCKeyboard { bindKeyboard(kb) }
        syncRootPointerLock()
    }

    @objc private func onKeyboardDisconnected(_ n: Notification) {
        unbindKeyboard()
        syncRootPointerLock()
    }

    private func enqueueHardwareMouseDelta(dx: Double, dy: Double) {
        var schedule = false
        mouseDeltaLock.lock()
        pendingMouseDx += dx
        pendingMouseDy += dy
        if !mouseDeltaScheduled {
            mouseDeltaScheduled = true
            schedule = true
        }
        mouseDeltaLock.unlock()
        if schedule {
            DispatchQueue.main.async { [weak self] in
                self?.flushHardwareMouseDelta()
            }
        }
    }

    private func flushHardwareMouseDelta() {
        mouseDeltaLock.lock()
        let dx = pendingMouseDx
        let dy = pendingMouseDy
        pendingMouseDx = 0
        pendingMouseDy = 0
        mouseDeltaScheduled = false
        mouseDeltaLock.unlock()

        guard ZhichiPointerLockBridge.shared.shouldLockPointer, (dx != 0 || dy != 0) else { return }
        mouseMoveRemainderX += dx * mouseSpeed
        mouseMoveRemainderY += dy * mouseSpeed
        let ix = Int(mouseMoveRemainderX.rounded(.towardZero))
        let iy = Int(mouseMoveRemainderY.rounded(.towardZero))
        mouseMoveRemainderX -= Double(ix)
        mouseMoveRemainderY -= Double(iy)
        if ix != 0 || iy != 0 {
            let cdx = Int16(max(-32000, min(32000, ix)))
            let cdy = Int16(max(-32000, min(32000, iy)))
            session.send(.mouseMoveRelative(dx: cdx, dy: cdy))
        }
    }

    @objc private func handleDiscreteScroll(_ gesture: UIPanGestureRecognizer) {
        guard pointerLockEnabled else {
            lastDiscreteScrollTranslation = .zero
            return
        }
        switch gesture.state {
        case .began, .changed, .ended:
            let current = gesture.translation(in: view)
            let dx = current.x - lastDiscreteScrollTranslation.x
            let dy = current.y - lastDiscreteScrollTranslation.y
            lastDiscreteScrollTranslation = (gesture.state == .ended) ? .zero : current

            let dir = reverseScroll ? -1 : 1
            // 120 = 1 standard Windows WHEEL_DELTA notch at default scrollSpeed (2.5x).
            let step = max(24, Int((120.0 * (scrollSpeed / 2.5)).rounded()))

            var sendX = 0
            var sendY = 0
            if abs(dy) > 0.001 {
                sendY = (dy > 0 ? step : -step) * dir
            }
            if abs(dx) > 0.001 {
                // Horizontal scroll translation is opposite to Windows HWHEEL (+ = right).
                sendX = (dx < 0 ? step : -step) * dir
            }
            if sendX != 0 || sendY != 0 {
                flushHardwareMouseDelta()
                session.send(.mouseWheel(
                    dx: Int16(max(-32000, min(32000, sendX))),
                    dy: Int16(max(-32000, min(32000, sendY)))
                ))
            }
        default:
            lastDiscreteScrollTranslation = .zero
        }
    }

    @objc private func handleContinuousScroll(_ gesture: UIPanGestureRecognizer) {
        guard pointerLockEnabled else {
            lastContinuousScrollTranslation = .zero
            return
        }
        switch gesture.state {
        case .began, .changed, .ended:
            let current = gesture.translation(in: view)
            let dx = current.x - lastContinuousScrollTranslation.x
            let dy = current.y - lastContinuousScrollTranslation.y
            lastContinuousScrollTranslation = (gesture.state == .ended) ? .zero : current

            if dx != 0 || dy != 0 {
                let sign = reverseScroll ? -1.0 : 1.0
                flushHardwareMouseDelta()
                emitHardwareScroll(
                    deltaX: Double(-dx) * scrollSpeed * 1.6 * sign,
                    deltaY: Double(dy) * scrollSpeed * 1.6 * sign
                )
            }
        default:
            lastContinuousScrollTranslation = .zero
        }
    }

    private func emitHardwareScroll(deltaX: Double, deltaY: Double) {
        scrollRemainderX += deltaX
        scrollRemainderY += deltaY
        let sx = Int(scrollRemainderX.rounded(.towardZero))
        let sy = Int(scrollRemainderY.rounded(.towardZero))
        scrollRemainderX -= Double(sx)
        scrollRemainderY -= Double(sy)
        if sx != 0 || sy != 0 {
            session.send(.mouseWheel(
                dx: Int16(max(-32000, min(32000, sx))),
                dy: Int16(max(-32000, min(32000, sy)))
            ))
        }
    }

    private func bindAllMice() {
        unbindMouse()
        var mice = GCMouse.mice()
        if let cur = GCMouse.current, !mice.contains(where: { $0 === cur }) {
            mice.append(cur)
        }
        boundMice = mice
        syncRootPointerLock()

        for mouse in mice {
            guard let input = mouse.mouseInput else { continue }
            input.mouseMovedHandler = { [weak self] _, dx, dy in
                guard let self, ZhichiPointerLockBridge.shared.shouldLockPointer else { return }
                if dx == 0 && dy == 0 { return }
                self.enqueueHardwareMouseDelta(dx: Double(dx), dy: Double(-dy))
            }
            input.leftButton.pressedChangedHandler = { [weak self] _, _, pressed in
                guard let self, ZhichiPointerLockBridge.shared.shouldLockPointer else { return }
                DispatchQueue.main.async {
                    self.flushHardwareMouseDelta()
                    if pressed {
                        self.recordRemoteInteraction(self.session.cursorPosition)
                    }
                    self.session.send(.mouseButton(button: .left, down: pressed))
                }
            }
            input.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
                guard let self, ZhichiPointerLockBridge.shared.shouldLockPointer else { return }
                DispatchQueue.main.async {
                    self.flushHardwareMouseDelta()
                    self.session.send(.mouseButton(button: .right, down: pressed))
                }
            }
            input.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
                guard let self, ZhichiPointerLockBridge.shared.shouldLockPointer else { return }
                DispatchQueue.main.async {
                    self.flushHardwareMouseDelta()
                    self.session.send(.mouseButton(button: .middle, down: pressed))
                }
            }
            if let aux = input.auxiliaryButtons {
                if aux.count > 0 {
                    aux[0].pressedChangedHandler = { [weak self] _, _, pressed in
                        guard let self, ZhichiPointerLockBridge.shared.shouldLockPointer else { return }
                        DispatchQueue.main.async {
                            self.flushHardwareMouseDelta()
                            self.session.send(.mouseButton(button: .back, down: pressed))
                        }
                    }
                }
                if aux.count > 1 {
                    aux[1].pressedChangedHandler = { [weak self] _, _, pressed in
                        guard let self, ZhichiPointerLockBridge.shared.shouldLockPointer else { return }
                        DispatchQueue.main.async {
                            self.flushHardwareMouseDelta()
                            self.session.send(.mouseButton(button: .forward, down: pressed))
                        }
                    }
                }
            }
            // On iPadOS, GCMouseInput.scroll drops discrete mouse wheel ticks, fails to repeat
            // same-direction single ticks, and swaps axes on some OS versions. All external mouse
            // wheel and trackpad scrolling is captured via UIKit discrete/continuous recognizers.
            input.scroll.valueChangedHandler = nil
            input.scroll.xAxis.valueChangedHandler = nil
            input.scroll.yAxis.valueChangedHandler = nil
        }
    }

    private func unbindMouse() {
        mouseDeltaLock.lock()
        pendingMouseDx = 0
        pendingMouseDy = 0
        mouseDeltaScheduled = false
        mouseDeltaLock.unlock()
        for mouse in boundMice {
            guard let input = mouse.mouseInput else { continue }
            input.mouseMovedHandler = nil
            input.leftButton.pressedChangedHandler = nil
            input.rightButton?.pressedChangedHandler = nil
            input.middleButton?.pressedChangedHandler = nil
            input.auxiliaryButtons?.forEach { $0.pressedChangedHandler = nil }
            input.scroll.valueChangedHandler = nil
            input.scroll.xAxis.valueChangedHandler = nil
            input.scroll.yAxis.valueChangedHandler = nil
        }
        boundMice.removeAll()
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
    let mouseSpeed: Double
    let scrollSpeed: Double
    let reverseScroll: Bool
    let pointerLockEnabled: Bool
    let sharpness: Double
    let keyboardVisible: Bool
    let keyboardHeight: CGFloat
    let resetTrigger: Int

    func makeUIViewController(context: Context) -> RemoteCanvasViewController {
        RemoteCanvasViewController(session: session)
    }

    func updateUIViewController(_ uiViewController: RemoteCanvasViewController, context: Context) {
        uiViewController.touchMode = touchMode
        uiViewController.canvasLocked = canvasLocked
        uiViewController.mouseSpeed = mouseSpeed
        uiViewController.scrollSpeed = scrollSpeed
        uiViewController.reverseScroll = reverseScroll
        uiViewController.pointerLockEnabled = pointerLockEnabled
        uiViewController.sharpness = Float(sharpness)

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
