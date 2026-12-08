import GameController
import SwiftUI
import UIKit

/// Global bridge driving `prefersPointerLocked`, edge-gesture deferral, home-indicator
/// auto-hide, and hardware keyboard shortcut interception on the actual window root
/// `UIViewController` (the ONLY VC where iPadOS honors `prefersPointerLocked`).
final class ZhichiPointerLockBridge {
    static let shared = ZhichiPointerLockBridge()

    weak var rootController: ZhichiRootHostingController?
    var onHardwareScroll: ((CGFloat, CGFloat) -> Void)?
    private(set) var inRemoteSession: Bool = false
    private(set) var allowPointerLock: Bool = false
    private(set) var captureHardwareKeyboard: Bool = false
    private var appActive: Bool = true
    private var observers: [NSObjectProtocol] = []

    private init() {
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.refreshRootController()
        })
        observers.append(nc.addObserver(forName: .GCMouseDidBecomeCurrent, object: nil, queue: .main) { [weak self] _ in
            self?.refreshRootController()
        })
        observers.append(nc.addObserver(forName: .GCMouseDidDisconnect, object: nil, queue: .main) { [weak self] _ in
            self?.refreshRootController()
        })
        observers.append(nc.addObserver(forName: .GCKeyboardDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.refreshRootController()
        })
        observers.append(nc.addObserver(forName: .GCKeyboardDidDisconnect, object: nil, queue: .main) { [weak self] _ in
            self?.refreshRootController()
        })
        observers.append(nc.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.appActive = true
            self?.refreshRootController()
        })
        observers.append(nc.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.appActive = false
            self?.refreshRootController()
        })
    }

    var shouldLockPointer: Bool {
        appActive && inRemoteSession && allowPointerLock && !GCMouse.mice().isEmpty
    }

    var shouldCaptureKeyboard: Bool {
        appActive && inRemoteSession && captureHardwareKeyboard && GCKeyboard.coalesced != nil
    }

    var shouldCaptureHardwareScroll: Bool {
        appActive && inRemoteSession && allowPointerLock
    }

    func update(inSession: Bool, allowPointerLock: Bool, captureKeyboard: Bool) {
        DispatchQueue.main.async {
            self.inRemoteSession = inSession
            self.allowPointerLock = allowPointerLock
            self.captureHardwareKeyboard = captureKeyboard
            self.refreshRootController()
        }
    }

    func refreshRootController() {
        DispatchQueue.main.async {
            UIApplication.shared.isIdleTimerDisabled = self.inRemoteSession && self.appActive
            guard let vc = self.rootController else { return }
            vc.applySystemInputState(
                inSession: self.inRemoteSession,
                lockPointer: self.shouldLockPointer,
                captureKeyboard: self.shouldCaptureKeyboard,
                captureScroll: self.shouldCaptureHardwareScroll
            )
        }
    }
}

final class ZhichiRootHostingController: UIHostingController<ZhichiRootView>, UIGestureRecognizerDelegate {
    private var pointerLocked: Bool = false
    private var inSession: Bool = false
    private var captureKeyboard: Bool = false

    /// Captures discrete external mouse wheel & trackpad scroll events via UIKit even under
    /// `prefersPointerLocked = true` (fixes iPadOS versions/mice where `GCMouseInput.scroll` is silent).
    private lazy var hardwareScrollRecognizer: UIPanGestureRecognizer = {
        let pan = UIPanGestureRecognizer(target: self, action: #selector(handleHardwareScroll(_:)))
        pan.allowedTouchTypes = []
        pan.allowedScrollTypesMask = .all
        pan.cancelsTouchesInView = false
        pan.delaysTouchesBegan = false
        pan.delaysTouchesEnded = false
        pan.isEnabled = false
        pan.delegate = self
        return pan
    }()

    override func viewDidLoad() {
        super.viewDidLoad()
        view.addGestureRecognizer(hardwareScrollRecognizer)
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        true
    }

    @objc private func handleHardwareScroll(_ gesture: UIPanGestureRecognizer) {
        switch gesture.state {
        case .began, .changed, .ended:
            let delta = gesture.translation(in: view)
            gesture.setTranslation(.zero, in: view)
            if delta.x != 0 || delta.y != 0 {
                ZhichiPointerLockBridge.shared.onHardwareScroll?(delta.x, delta.y)
            }
        default:
            break
        }
    }

    override var prefersPointerLocked: Bool { pointerLocked }
    override var prefersStatusBarHidden: Bool { inSession }
    override var prefersHomeIndicatorAutoHidden: Bool { inSession }
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge {
        inSession ? .all : []
    }
    override var canBecomeFirstResponder: Bool { true }

    private lazy var interceptedKeyCommands: [UIKeyCommand] = {
        let pairs: [(String, UIKeyModifierFlags)] = [
            (".", [.command]),
            (UIKeyCommand.inputEscape, [.control, .shift]),
            (UIKeyCommand.inputEscape, [.control]),
            (UIKeyCommand.inputEscape, [.command]),
            (UIKeyCommand.inputEscape, []),
            ("v", [.command]),
            ("c", [.command]),
            ("x", [.command]),
            ("a", [.command]),
            ("z", [.command]),
            ("z", [.command, .shift]),
            ("d", [.command]),
            ("e", [.command]),
            ("r", [.command]),
            ("l", [.command]),
            (" ", [.command]),
            ("\t", [.command]),
            ("\t", [.command, .shift]),
            ("\t", [.alternate]),
            ("\t", [.alternate, .shift]),
        ]
        return pairs.map { input, flags in
            let cmd = UIKeyCommand(
                input: input,
                modifierFlags: flags,
                action: #selector(handleInterceptedKeyCommand(_:))
            )
            cmd.wantsPriorityOverSystemBehavior = true
            return cmd
        }
    }()

    override var keyCommands: [UIKeyCommand]? {
        captureKeyboard ? interceptedKeyCommands : super.keyCommands
    }

    @objc private func handleInterceptedKeyCommand(_ sender: UIKeyCommand) {
        // Raw USB HID key events are already forwarded via GCKeyboard.coalesced.
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if captureKeyboard { return }
        super.pressesBegan(presses, with: event)
    }

    override func pressesChanged(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if captureKeyboard { return }
        super.pressesChanged(presses, with: event)
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if captureKeyboard { return }
        super.pressesEnded(presses, with: event)
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        if captureKeyboard { return }
        super.pressesCancelled(presses, with: event)
    }

    func applySystemInputState(
        inSession: Bool,
        lockPointer: Bool,
        captureKeyboard: Bool,
        captureScroll: Bool
    ) {
        let sessionChanged = self.inSession != inSession
        let lockChanged = self.pointerLocked != lockPointer
        self.inSession = inSession
        self.pointerLocked = lockPointer
        self.captureKeyboard = captureKeyboard
        hardwareScrollRecognizer.isEnabled = captureScroll

        if captureKeyboard && !isFirstResponder {
            becomeFirstResponder()
        }
        if sessionChanged {
            setNeedsStatusBarAppearanceUpdate()
            setNeedsUpdateOfHomeIndicatorAutoHidden()
            setNeedsUpdateOfScreenEdgesDeferringSystemGestures()
        }
        if lockChanged || lockPointer {
            setNeedsUpdateOfPrefersPointerLocked()
        }
    }
}

struct ZhichiRootView: View {
    @StateObject private var store = HostStore()
    @State private var activeHost: HostProfile?

    var body: some View {
        Group {
            if let host = activeHost {
                let latest = store.hosts.first(where: { $0.id == host.id }) ?? host
                RemoteSessionView(profile: latest, hostStore: store) {
                    activeHost = nil
                }
            } else {
                HostListView(store: store) { selected in
                    activeHost = selected
                }
            }
        }
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        true
    }

    func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: "Default Configuration", sessionRole: connectingSceneSession.role)
        config.delegateClass = SceneDelegate.self
        return config
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: windowScene)
        let rootVC = ZhichiRootHostingController(rootView: ZhichiRootView())
        ZhichiPointerLockBridge.shared.rootController = rootVC
        window.rootViewController = rootVC
        window.makeKeyAndVisible()
        self.window = window
    }
}
