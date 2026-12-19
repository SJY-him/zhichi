import Combine
import CoreHaptics
import GameController
import UIKit

// Session lifecycle, controller events, trailing sends and haptics all run on main.
final class GamepadManager: ObservableObject {
    @Published private(set) var connectedCount: Int = 0
    var enabled = true {
        didSet {
            guard enabled != oldValue else { return }
            if enabled { synchronize() } else { removeAll() }
        }
    }
    var rumbleEnabled = true {
        didSet {
            if !rumbleEnabled { slots.values.forEach { $0.silence() } }
        }
    }

    private var slots: [UInt8: ControllerSlot] = [:]
    private var send: ((ControlMessage) -> Void)?
    private var observers: [NSObjectProtocol] = []
    private var active = false
    private var hostReady = false

    func attach(send: @escaping (ControlMessage) -> Void) {
        detach()
        self.send = send
        active = UIApplication.shared.applicationState == .active
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] note in
                if let controller = note.object as? GCController { self?.add(controller) }
            },
            center.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] note in
                guard let self, let controller = note.object as? GCController else { return }
                if let key = self.slots.first(where: { $0.value.controller === controller })?.key {
                    self.slots.removeValue(forKey: key)?.disconnect()
                    self.connectedCount = self.slots.count
                    // Pick up a fifth controller that was previously waiting for a slot.
                    self.synchronize(excluding: controller)
                }
            },
            center.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
                self?.active = false
                self?.removeAll()
            },
            center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
                self?.active = true
                self?.synchronize()
            }
        ]
        synchronize()
    }

    func detach() {
        hostReady = false
        active = false
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
        observers.removeAll()
        removeAll()
        send = nil
    }

    deinit {
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
    }

    func applyRumble(slot: UInt8, largeMotor: UInt8, smallMotor: UInt8) {
        // A neutral frame after authentication announces the optional v4 extension.
        if !hostReady {
            hostReady = true
            synchronize()
        }
        guard active, enabled, rumbleEnabled else { return }
        slots[slot]?.rumble(large: largeMotor, small: smallMotor)
    }

    private func synchronize(excluding removed: GCController? = nil) {
        for controller in GCController.controllers() where controller !== removed {
            add(controller)
        }
    }

    private func add(_ controller: GCController) {
        guard enabled, active, hostReady, let send, let pad = controller.extendedGamepad,
              !slots.values.contains(where: { $0.controller === controller }),
              let index = (0..<ZhichiProto.maxGamepadSlots).first(where: { slots[$0] == nil }) else { return }
        slots[index] = ControllerSlot(controller, pad: pad, index: index, send: send)
        connectedCount = slots.count
    }

    private func removeAll() {
        for slot in slots.values { slot.disconnect() }
        slots.removeAll()
        connectedCount = 0
    }
}

private struct XboxState: Equatable {
    private(set) var buttons: UInt16 = 0
    let lt, rt: UInt8
    let lx, ly, rx, ry: Int16

    init(_ pad: GCExtendedGamepad) {
        func trigger(_ value: Float) -> UInt8 {
            UInt8((min(1, max(0, value)) * 255).rounded())
        }
        func axis(_ value: Float) -> Int16 {
            let x = min(1, max(-1, value))
            return Int16((x * (x < 0 ? 32768 : 32767)).rounded())
        }
        lt = trigger(pad.leftTrigger.value)
        rt = trigger(pad.rightTrigger.value)
        lx = axis(pad.leftThumbstick.xAxis.value)
        ly = axis(pad.leftThumbstick.yAxis.value)
        rx = axis(pad.rightThumbstick.xAxis.value)
        ry = axis(pad.rightThumbstick.yAxis.value)
        if pad.dpad.up.isPressed { buttons |= 0x0001 }
        if pad.dpad.down.isPressed { buttons |= 0x0002 }
        if pad.dpad.left.isPressed { buttons |= 0x0004 }
        if pad.dpad.right.isPressed { buttons |= 0x0008 }
        if pad.buttonMenu.isPressed { buttons |= 0x0010 }
        if pad.buttonOptions?.isPressed == true { buttons |= 0x0020 }
        if pad.leftThumbstickButton?.isPressed == true { buttons |= 0x0040 }
        if pad.rightThumbstickButton?.isPressed == true { buttons |= 0x0080 }
        if pad.leftShoulder.isPressed { buttons |= 0x0100 }
        if pad.rightShoulder.isPressed { buttons |= 0x0200 }
        if pad.buttonHome?.isPressed == true { buttons |= 0x0400 }
        if pad.buttonA.isPressed { buttons |= 0x1000 }
        if pad.buttonB.isPressed { buttons |= 0x2000 }
        if pad.buttonX.isPressed { buttons |= 0x4000 }
        if pad.buttonY.isPressed { buttons |= 0x8000 }
    }

    func hasEdge(since old: XboxState) -> Bool {
        func crossed(_ a: UInt8, _ b: UInt8) -> Bool {
            a != b && (a == 0 || b == 0 || a == 255 || b == 255)
        }
        return buttons != old.buttons || crossed(lt, old.lt) || crossed(rt, old.rt)
    }
}

private final class ControllerSlot {
    let controller: GCController
    private let index: UInt8
    private let send: (ControlMessage) -> Void
    private var last: XboxState?
    private var nextSend = DispatchTime.now()
    private var pending: XboxState?
    private var flush: DispatchWorkItem?
    private var motors: ControllerMotors?
    private var watchdog: DispatchWorkItem?

    init(_ controller: GCController, pad: GCExtendedGamepad, index: UInt8,
         send: @escaping (ControlMessage) -> Void) {
        self.controller = controller
        self.index = index
        self.send = send
        controller.handlerQueue = .main
        pad.valueChangedHandler = { [weak self] pad, _ in
            self?.capture(XboxState(pad))
        }
        send(.gamepadConnect(slot: index, connected: true))
        capture(XboxState(pad))
    }

    func disconnect() {
        controller.extendedGamepad?.valueChangedHandler = nil
        flush?.cancel()
        pending = nil
        silence()
        motors = nil
        send(.gamepadConnect(slot: index, connected: false))
    }

    private func capture(_ state: XboxState) {
        // Always replace the pending value, even when returning to the last sent state.
        pending = state
        if let last, !state.hasEdge(since: last), DispatchTime.now() < nextSend {
            guard flush == nil else { return }
            let work = DispatchWorkItem { [weak self] in self?.sendLatest() }
            flush = work
            DispatchQueue.main.asyncAfter(deadline: nextSend, execute: work)
        } else {
            flush?.cancel()
            sendLatest()
        }
    }

    private func sendLatest() {
        flush = nil
        guard let state = pending else { return }
        pending = nil
        guard state != last else { return }
        last = state
        nextSend = .now() + .milliseconds(8)
        send(.gamepadState(slot: index, buttons: state.buttons, leftTrigger: state.lt, rightTrigger: state.rt,
                           thumbLX: state.lx, thumbLY: state.ly, thumbRX: state.rx, thumbRY: state.ry))
    }

    func rumble(large: UInt8, small: UInt8) {
        guard large != 0 || small != 0 else { silence(); return }
        if motors == nil, let haptics = controller.haptics {
            motors = ControllerMotors(haptics)
        }
        guard let motors else { return }
        motors.update(large: Float(large) / 255, small: Float(small) / 255)
        watchdog?.cancel()
        let timeout = DispatchWorkItem { [weak self] in self?.silence() }
        watchdog = timeout
        DispatchQueue.main.asyncAfter(deadline: .now() + 5.0, execute: timeout)
    }

    func silence() {
        watchdog?.cancel()
        watchdog = nil
        motors?.update(large: 0, small: 0)
    }
}

private final class ControllerMotors {
    private let left: Motor
    private let right: Motor?

    init?(_ haptics: GCDeviceHaptics) {
        let localities = haptics.supportedLocalities
        if localities.contains(.leftHandle), localities.contains(.rightHandle),
           let low = haptics.createEngine(withLocality: .leftHandle),
           let high = haptics.createEngine(withLocality: .rightHandle) {
            left = Motor(engine: low, sharpness: 0.25)
            right = Motor(engine: high, sharpness: 0.85)
        } else if let combined = haptics.createEngine(withLocality: .default) {
            left = Motor(engine: combined, sharpness: 0.5)
            right = nil
        } else {
            return nil
        }
    }

    func update(large: Float, small: Float) {
        if let right {
            left.update(large)
            right.update(small)
        } else {
            left.update(max(large, small))
        }
    }
}

private final class Motor {
    private let engine: CHHapticEngine
    private let sharpness: Float
    private var player: CHHapticAdvancedPatternPlayer?
    private var intensity: Float = 0

    init(engine: CHHapticEngine, sharpness: Float) {
        self.engine = engine
        self.sharpness = sharpness
        engine.resetHandler = { [weak self] in
            DispatchQueue.main.async {
                guard let self else { return }
                let desired = self.intensity
                self.invalidate()
                self.update(desired)
            }
        }
        engine.stoppedHandler = { [weak self] _ in
            DispatchQueue.main.async { self?.invalidate() }
        }
    }

    deinit {
        engine.resetHandler = {}
        engine.stoppedHandler = { _ in }
        try? player?.stop(atTime: CHHapticTimeImmediate)
        engine.stop(completionHandler: nil)
    }

    private func invalidate() {
        try? player?.stop(atTime: CHHapticTimeImmediate)
        player = nil
        intensity = 0
    }

    private func makePlayer() throws -> CHHapticAdvancedPatternPlayer {
        try engine.start()
        let event = CHHapticEvent(eventType: .hapticContinuous, parameters: [
            CHHapticEventParameter(parameterID: .hapticIntensity, value: 1),
            CHHapticEventParameter(parameterID: .hapticSharpness, value: sharpness)
        ], relativeTime: 0, duration: 30.0)
        let pattern = try CHHapticPattern(events: [event], parameters: [])
        let player = try engine.makeAdvancedPlayer(with: pattern)
        player.loopEnabled = true
        player.loopEnd = 30.0
        return player
    }

    func update(_ value: Float) {
        guard value != intensity else { return }
        do {
            if value == 0 {
                try player?.stop(atTime: CHHapticTimeImmediate)
            } else {
                if player == nil { player = try makePlayer() }
                if intensity == 0 { try player?.start(atTime: CHHapticTimeImmediate) }
                let control = CHHapticDynamicParameter(parameterID: .hapticIntensityControl,
                                                       value: value, relativeTime: 0)
                try player?.sendParameters([control], atTime: CHHapticTimeImmediate)
            }
            intensity = value
        } catch {
            // A disconnect or engine interruption can invalidate the player mid-update.
            invalidate()
            engine.stop(completionHandler: nil)
        }
    }
}
