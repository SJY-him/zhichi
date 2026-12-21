import AppKit
import Foundation
import IOKit.pwr_mgt

/// Prevents macOS system sleep, display sleep, and App Nap while the headless host is active,
/// and wakes the display/WindowServer immediately when a remote client connects.
final class MacKeepAlive {
    private var displayAssertionID: IOPMAssertionID = 0
    private var systemAssertionID: IOPMAssertionID = 0
    private var activityToken: NSObjectProtocol?
    private var wakeObservers: [NSObjectProtocol] = []
    private(set) var active = false

    var onSystemWake: (() -> Void)?

    init() {
        let nc = NSWorkspace.shared.notificationCenter
        let sysWake = nc.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.onSystemWake?()
        }
        let scrWake = nc.addObserver(
            forName: NSWorkspace.screensDidWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.onSystemWake?()
        }
        wakeObservers = [sysWake, scrWake]
    }

    deinit {
        disable()
        let nc = NSWorkspace.shared.notificationCenter
        for obs in wakeObservers {
            nc.removeObserver(obs)
        }
    }

    func setEnabled(_ enabled: Bool) {
        if enabled {
            enable()
        } else {
            disable()
        }
    }

    func enable() {
        guard !active else { return }
        let reason = "Zhichi remote desktop host active" as CFString

        var dispID: IOPMAssertionID = 0
        if IOPMAssertionCreateWithName(
            kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
            IOPMAssertionLevel(kIOPMAssertionLevelOn),
            reason,
            &dispID
        ) == kIOReturnSuccess {
            displayAssertionID = dispID
        }

        var sysID: IOPMAssertionID = 0
        if IOPMAssertionCreateWithName(
            kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
            IOPMAssertionLevel(kIOPMAssertionLevelOn),
            reason,
            &sysID
        ) == kIOReturnSuccess {
            systemAssertionID = sysID
        }

        // Disable App Nap for menu-bar LSUIElement app so TCP listener and timers stay live.
        activityToken = ProcessInfo.processInfo.beginActivity(
            options: [.idleDisplaySleepDisabled, .idleSystemSleepDisabled, .latencyCritical],
            reason: "Zhichi remote desktop host"
        )
        active = true
    }

    func disable() {
        if displayAssertionID != 0 {
            IOPMAssertionRelease(displayAssertionID)
            displayAssertionID = 0
        }
        if systemAssertionID != 0 {
            IOPMAssertionRelease(systemAssertionID)
            systemAssertionID = 0
        }
        if let token = activityToken {
            ProcessInfo.processInfo.endActivity(token)
            activityToken = nil
        }
        active = false
    }

    /// Declares transient user activity to wake a dimmed/sleeping display when a client connects.
    func wakeDisplayForSession() {
        var activityID: IOPMAssertionID = 0
        let reason = "Zhichi remote session incoming" as CFString
        if IOPMAssertionDeclareUserActivity(reason, kIOPMUserActiveLocal, &activityID) == kIOReturnSuccess,
           activityID != 0 {
            IOPMAssertionRelease(activityID)
        }
    }
}
