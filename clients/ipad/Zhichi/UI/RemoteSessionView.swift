import SwiftUI

struct RemoteSessionView: View {
    @Environment(\.colorScheme) private var colorScheme
    let profile: HostProfile
    @ObservedObject var hostStore: HostStore
    let onExit: () -> Void

    @StateObject private var session = ZhichiSession()
    @StateObject private var keyboardController = NativeKeyboardController()
    @StateObject private var keymapStore = GameKeymapStore()

    // Persistent user preferences remembered across reconnects and app launches
    @AppStorage("zhichi.pref.touchMode") private var touchMode = true
    @AppStorage("zhichi.pref.audioEnabled") private var audioEnabled = true
    @AppStorage("zhichi.pref.gamepadEnabled") private var gamepadEnabled = true
    @AppStorage("zhichi.pref.gamepadRumble") private var gamepadRumble = true
    @AppStorage("zhichi.pref.autoClipboard") private var autoClipboardSync = true
    @AppStorage("zhichi.pref.virtualMouse") private var virtualMouseActive = false
    @AppStorage("zhichi.pref.canvasLocked") private var canvasLocked = false
    @AppStorage("zhichi.pref.mouseSpeed") private var mouseSpeed: Double = 2.2
    @AppStorage("zhichi.pref.scrollSpeed") private var scrollSpeed: Double = 2.5
    @AppStorage("zhichi.pref.reverseScroll") private var reverseScroll = false
    @AppStorage("zhichi.pref.sharpness") private var sharpness: Double = 0.55
    @AppStorage("zhichi.pref.vdispPreset") private var vdispPresetRaw: String = VirtualDisplayResolutionPreset.native.rawValue
    @AppStorage("zhichi.pref.vdispCustomW") private var vdispCustomW: Int = 2560
    @AppStorage("zhichi.pref.vdispCustomH") private var vdispCustomH: Int = 1600

    @Environment(\.displayScale) private var displayScale
    @State private var viewport: CGSize = .zero
    @State private var showToolbar = true
    @State private var showNativeKeyboard = false
    @State private var showControlMenu = false
    @State private var micToast: String?
    @State private var showKeymapMenu = false

    @State private var targetFps: Int = 60
    @State private var bitrateMbps: Int = 20
    @State private var resetTrigger = 0

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    @State private var mode: RemoteDisplayMode = .desktop
    @State private var returnMode: RemoteDisplayMode = .desktop
    private var windowOnly: Bool { mode == .window }
    private var isMacHost: Bool { session.hostOs == .macOS }
    private var effectiveTouchMode: Bool { isMacHost ? false : touchMode }

    private var pointerLockAllowed: Bool {
        session.state == .connected && !showControlMenu && !showKeymapMenu && !keymapStore.editing && !showNativeKeyboard
    }

    var body: some View {
        GeometryReader { geo in
            let kbHeight = NativeVirtualKeyboardView.preferredHeight(for: geo.size.height)

            ZStack {
                Color.black.ignoresSafeArea()

                // 1. Metal video + native input + IME avoidance (real host cursor is in video)
                RemoteCanvasRepresentable(
                    session: session,
                    touchMode: effectiveTouchMode,
                    canvasLocked: canvasLocked,
                    mouseSpeed: mouseSpeed,
                    scrollSpeed: scrollSpeed,
                    reverseScroll: reverseScroll,
                    pointerLockEnabled: pointerLockAllowed,
                    sharpness: sharpness,
                    keyboardVisible: showNativeKeyboard,
                    keyboardHeight: kbHeight,
                    resetTrigger: resetTrigger
                )
                .ignoresSafeArea()

                // 2. Game Keymap runtime multi-touch overlay (pass-through on empty areas)
                if session.state == .connected && keymapStore.enabled && !keymapStore.editing {
                    GameKeymapRuntimeRepresentable(store: keymapStore, session: session)
                        .ignoresSafeArea()
                }

                // 3. Floating virtual mouse trackpad
                if session.state == .connected && virtualMouseActive && !keymapStore.editing {
                    VirtualMouseOverlay(
                        session: session,
                        mouseSpeed: mouseSpeed,
                        scrollSpeed: scrollSpeed,
                        onClose: { virtualMouseActive = false }
                    )
                }

                // 4. Minimal adaptive telemetry pill (top-right)
                if session.state == .connected && !keymapStore.editing {
                    VStack {
                        HStack {
                            Spacer()
                            HStack(spacing: 7) {
                                if session.micEnabled {
                                    Image(systemName: "mic.fill")
                                        .font(.system(size: 10.5, weight: .semibold))
                                    Text("·").foregroundColor(palette.tertiaryText)
                                }
                                if session.cameraEnabled {
                                    Image(systemName: "video.fill")
                                        .font(.system(size: 10.5, weight: .semibold))
                                    Text("·").foregroundColor(palette.tertiaryText)
                                }
                                if gamepadEnabled && session.connectedGamepadCount > 0 {
                                    Image(systemName: "gamecontroller.fill")
                                        .font(.system(size: 10.5, weight: .semibold))
                                    Text("·").foregroundColor(palette.tertiaryText)
                                }
                                if session.privacyModeEnabled {
                                    Image(systemName: "eye.slash")
                                        .font(.system(size: 10.5, weight: .semibold))
                                    Text("·").foregroundColor(palette.tertiaryText)
                                }
                                Text("\(session.fps) FPS")
                                Text("·").foregroundColor(palette.tertiaryText)
                                Text("\(session.rttMs) ms")
                                if session.is444Active {
                                    Text("·").foregroundColor(palette.tertiaryText)
                                    Text("4:4:4")
                                }
                                Text("·").foregroundColor(palette.tertiaryText)
                                Text(session.useTcpVideo ? "TCP" : "UDP")
                            }
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundColor(palette.primaryText.opacity(0.88))
                            .padding(.horizontal, 11)
                            .padding(.vertical, 5)
                            .background(.ultraThinMaterial)
                            .background(palette.overlayTint.opacity(0.65))
                            .clipShape(Capsule())
                            .overlay(Capsule().stroke(palette.border, lineWidth: 0.6))
                            .shadow(color: palette.shadowColor, radius: 6, y: 2)
                        }
                        .padding(.top, 10)
                        .padding(.trailing, 14)
                        Spacer()
                    }
                    .allowsHitTesting(false)
                }

                // 5. Connection / waiting-for-first-frame status overlay
                if session.state != .connected || !session.hasReceivedFrame {
                    Color.black.ignoresSafeArea()
                    statusOverlay
                }

                // 6. Native full-function virtual keyboard OR sleek floating dock toolbar
                if !keymapStore.editing && session.state == .connected {
                    VStack(spacing: 0) {
                        Spacer()
                        if showNativeKeyboard {
                            NativeVirtualKeyboardView(
                                controller: keyboardController,
                                hostOs: session.hostOs,
                                onDismiss: { dismissNativeKeyboard() }
                            )
                            .frame(height: kbHeight)
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                        } else if showToolbar {
                            floatingBottomDock
                                .padding(.bottom, 14)
                                .transition(.move(edge: .bottom).combined(with: .opacity))
                        } else {
                            HStack {
                                Spacer()
                                Button {
                                    withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                                        showToolbar = true
                                    }
                                } label: {
                                    Image(systemName: "chevron.up")
                                        .font(.system(size: 14, weight: .semibold))
                                        .foregroundColor(palette.primaryText)
                                        .frame(width: 40, height: 40)
                                        .background(.ultraThinMaterial)
                                        .background(palette.overlayTint)
                                        .clipShape(Circle())
                                        .overlay(Circle().stroke(palette.strongBorder, lineWidth: 0.65))
                                        .shadow(color: palette.shadowColor, radius: 10, y: 4)
                                }
                                .padding(.trailing, 18)
                                .padding(.bottom, 18)
                            }
                        }
                    }
                }

                // 7. Visual Game Keymap layout editor
                if keymapStore.editing {
                    GameKeymapEditorOverlay(store: keymapStore)
                }

                // 8. Unified monochrome frosted-glass control center
                if showControlMenu && session.state == .connected {
                    RemoteControlMenuView(
                        session: session,
                        mode: mode,
                        onSwitchMode: switchMode,
                        vdispPreset: Binding(
                            get: { VirtualDisplayResolutionPreset(rawValue: vdispPresetRaw) ?? .native },
                            set: { vdispPresetRaw = $0.rawValue }
                        ),
                        vdispCustomW: $vdispCustomW,
                        vdispCustomH: $vdispCustomH,
                        onApplyVirtualResolution: {
                            if mode.isVirtualDisplay {
                                let latest = hostStore.hosts.first(where: { $0.id == profile.id }) ?? profile
                                startSession(latest, size: viewport, mode: mode)
                            }
                        },
                        isPresented: $showControlMenu,
                        audioEnabled: $audioEnabled,
                        gamepadEnabled: $gamepadEnabled,
                        gamepadRumble: $gamepadRumble,
                        autoClipboardSync: $autoClipboardSync,
                        virtualMouseActive: $virtualMouseActive,
                        canvasLocked: $canvasLocked,
                        mouseSpeed: $mouseSpeed,
                        scrollSpeed: $scrollSpeed,
                        reverseScroll: $reverseScroll,
                        targetFps: $targetFps,
                        bitrateMbps: $bitrateMbps,
                        sharpness: $sharpness,
                        onResetCanvas: { resetTrigger += 1 },
                        onPersistStreamConfig: { fps, br, tcp, chroma444 in
                            hostStore.updateStreamSettings(
                                id: profile.id,
                                mode: mode,
                                fps: windowOnly ? nil : fps,
                                bitrateMbps: br,
                                preferTcpVideo: tcp,
                                prefer444: chroma444
                            )
                        }
                    )
                }

                // 9. Game Keymap scheme manager overlay
                if showKeymapMenu && session.state == .connected {
                    GameKeymapMenuOverlay(
                        store: keymapStore,
                        isPresented: $showKeymapMenu
                    )
                }
            }
            .overlay(alignment: .top) {
                if let micToast, !showControlMenu, session.state == .connected {
                    Text(micToast)
                        .font(.footnote.weight(.medium))
                        .foregroundColor(palette.primaryText)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 9)
                        .background(.ultraThinMaterial, in: Capsule())
                        .overlay(Capsule().stroke(palette.border, lineWidth: 0.6))
                        .padding(.top, 46)
                        .allowsHitTesting(false)
                }
            }
            .onReceive(session.$micStatusNotice) { micToast = $0 }
            .task(id: micToast) {
                guard micToast != nil else { return }
                do { try await Task.sleep(nanoseconds: 3_000_000_000) } catch { return }
                micToast = nil
            }
            .onAppear {
                session.configureGamepads(enabled: gamepadEnabled, rumble: gamepadRumble)
                viewport = geo.size
                startSession(profile, size: geo.size, mode: mode)
            }
            .onChange(of: geo.size) { viewport = $0 }
        }
        .statusBarHidden(true)
        .background(DownloadSharePresenter(url: session.downloadedFileURL, onDismiss: session.dismissDownload))
        .onChange(of: gamepadEnabled) { enabled in
            session.configureGamepads(enabled: enabled, rumble: gamepadRumble)
        }
        .onChange(of: gamepadRumble) { rumble in
            session.configureGamepads(enabled: gamepadEnabled, rumble: rumble)
        }
        .onChange(of: audioEnabled) { enabled in
            session.setAudioEnabled(enabled)
        }
        .onChange(of: autoClipboardSync) { enabled in
            session.setAutoClipboardSync(enabled && !windowOnly)
        }
        .onDisappear {
            keyboardController.releaseAllKeys()
            keymapStore.resetForSessionBoundary()
            session.disconnect()
        }
    }

    private func switchMode(_ next: RemoteDisplayMode) {
        if session.state == .connected && mode != .window {
            returnMode = mode
        }
        let latest = hostStore.hosts.first(where: { $0.id == profile.id }) ?? profile
        mode = next
        startSession(latest, size: viewport, mode: next)
    }

    private func startSession(_ profile: HostProfile, size: CGSize, mode: RemoteDisplayMode) {
        showControlMenu = false
        showKeymapMenu = false
        showNativeKeyboard = false
        keyboardController.releaseAllKeys()
        resetTrigger += 1
        targetFps = profile.streamFps(for: mode)
        bitrateMbps = profile.bitrateMbps
        keymapStore.resetForSessionBoundary()
        let currentSession = session
        keyboardController.onKeyEvent = { [weak currentSession] hid, down in
            currentSession?.send(.keyEvent(usbHid: hid, down: down))
        }
        session.setAudioEnabled(audioEnabled)
        session.setAutoClipboardSync(autoClipboardSync && mode != .window)
        // The Metal canvas extends under the home indicator. Safe-area geometry
        // alone would request a shorter display and leave bars on the iPad.
        let pixels = resolvedVirtualPixels(size: size, mode: mode)
        session.connect(to: profile, pixels: pixels, mode: mode)
    }

    private func resolvedVirtualPixels(size: CGSize, mode: RemoteDisplayMode) -> CGSize {
        var pixels = CGSize(width: size.width * displayScale, height: size.height * displayScale)
        guard mode.isVirtualDisplay else { return pixels }

        let preset = VirtualDisplayResolutionPreset(rawValue: vdispPresetRaw) ?? .native
        if let fixed = preset.fixedSize {
            return CGSize(width: fixed.0, height: fixed.1)
        }
        if preset == .custom {
            let w = max(640, min(4096, vdispCustomW)) & ~1
            let h = max(480, min(4096, vdispCustomH)) & ~1
            return CGSize(width: w, height: h)
        }
        if let window = ZhichiPointerLockBridge.shared.rootController?.viewIfLoaded?.window,
           let screen = window.windowScene?.screen {
            let bounds = window.bounds.size
            if bounds == screen.bounds.size {
                let native = screen.nativeBounds.size
                let long = max(native.width, native.height)
                let short = min(native.width, native.height)
                pixels = bounds.width > bounds.height
                    ? CGSize(width: long, height: short) : CGSize(width: short, height: long)
            } else {
                pixels = CGSize(width: bounds.width * screen.scale, height: bounds.height * screen.scale)
            }
        }
        return pixels
    }

    private func dismissNativeKeyboard() {
        keyboardController.releaseAllKeys()
        withAnimation(.easeOut(duration: 0.18)) {
            showNativeKeyboard = false
        }
    }

    private var statusOverlay: some View {
        VStack(spacing: 14) {
            switch session.state {
            case .connecting, .authenticating:
                ProgressView()
                    .tint(palette.primaryText)
                Text(session.state == .connecting ? "正在连接" : (windowOnly ? "正在连接窗口" : (mode == .virtualPrimary ? "正在连接虚拟主屏" : (mode == .virtualDisplay ? "正在连接扩展屏" : "正在认证"))))
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundColor(palette.primaryText)
                if !session.statusDetail.isEmpty {
                    Text(session.statusDetail)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundColor(palette.secondaryText)
                        .multilineTextAlignment(.center)
                }
            case .choosingWindow(let titles):
                Text(titles.isEmpty ? "没有可用窗口" : "选择 Windows 窗口")
                    .font(.headline)
                    .foregroundColor(palette.primaryText)
                if !titles.isEmpty {
                    ScrollView {
                        VStack(spacing: 6) {
                            ForEach(titles.indices, id: \.self) { index in
                                Button {
                                    session.selectWindow(at: index)
                                } label: {
                                    Label(titles[index], systemImage: "macwindow")
                                        .lineLimit(2)
                                        .multilineTextAlignment(.leading)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(10)
                                }
                                .buttonStyle(.plain)
                                .foregroundColor(palette.primaryText)
                                .background(palette.controlFill, in: RoundedRectangle(cornerRadius: 9))
                            }
                        }
                    }
                    .frame(width: 300, height: CGFloat(min(titles.count, 6)) * 48)
                }
                statusButtons(primaryTitle: "刷新")
            case .connected:
                ProgressView()
                    .tint(palette.primaryText)
                Text("等待画面")
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundColor(palette.primaryText)
                if !session.useTcpVideo && !isMacHost {
                    Button("切换 TCP") {
                        session.setTcpVideoMode(true)
                        hostStore.updateStreamSettings(id: profile.id, mode: mode, preferTcpVideo: true)
                    }
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(palette.primaryText)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                    .background(palette.controlFill)
                    .overlay(
                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                            .stroke(palette.border, lineWidth: 0.6)
                    )
                    .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                }
            case .disconnected:
                Text("已断开")
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundColor(palette.primaryText)
                statusButtons(primaryTitle: "重连")
            case .failed(let message):
                Image(systemName: "exclamationmark.triangle")
                    .font(.system(size: 22, weight: .medium))
                    .foregroundColor(palette.primaryText)
                Text(message)
                    .font(.system(size: 13.5))
                    .foregroundColor(palette.primaryText.opacity(0.9))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 260)
                statusButtons(primaryTitle: "重试")
            }
        }
        .padding(.horizontal, 28)
        .padding(.vertical, 22)
        .background(.ultraThinMaterial)
        .background(palette.overlayTint)
        .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .stroke(palette.strongBorder, lineWidth: 0.7)
        )
        .shadow(color: palette.shadowColor, radius: 20, y: 8)
    }

    private func statusButtons(primaryTitle: String) -> some View {
        HStack(spacing: 10) {
            Button(mode == .desktop ? "返回" : "返回\(windowOnly ? returnMode.rawValue : RemoteDisplayMode.desktop.rawValue)") {
                if mode == .desktop { onExit() }
                else { switchMode(windowOnly ? returnMode : .desktop) }
            }
                .font(.system(size: 13.5, weight: .medium))
                .foregroundColor(palette.primaryText)
                .padding(.horizontal, 18)
                .padding(.vertical, 9)
                .background(palette.controlFill)
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .stroke(palette.border, lineWidth: 0.6)
                )
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))

            Button(primaryTitle) {
                let latest = hostStore.hosts.first(where: { $0.id == profile.id }) ?? profile
                startSession(latest, size: viewport, mode: mode)
            }
            .font(.system(size: 13.5, weight: .semibold))
            .foregroundColor(palette.accentForeground)
            .padding(.horizontal, 18)
            .padding(.vertical, 9)
            .background(palette.accentFill)
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
    }

    // Floating iPadOS frosted-glass dock pill:
    private var floatingBottomDock: some View {
        HStack(spacing: 4) {
            toolbarIcon("xmark", highlighted: false) {
                keyboardController.releaseAllKeys()
                keymapStore.resetForSessionBoundary()
                session.disconnect()
                onExit()
            }
            toolbarIcon("keyboard", highlighted: showNativeKeyboard) {
                withAnimation(.spring(response: 0.26, dampingFraction: 0.88)) {
                    showNativeKeyboard.toggle()
                }
            }
            if isMacHost {
                toolbarIcon("computermouse", highlighted: virtualMouseActive) {
                    virtualMouseActive.toggle()
                }
            } else {
                toolbarIcon(touchMode ? "hand.tap" : "computermouse", highlighted: false) {
                    touchMode.toggle()
                }
                toolbarIcon("gamecontroller", highlighted: keymapStore.enabled) {
                    showKeymapMenu = true
                }
                toolbarIcon(session.micEnabled ? "mic.fill" : "mic.slash", highlighted: session.micEnabled) {
                    session.setMicEnabled(!session.micEnabled)
                }
                .accessibilityLabel("远程麦克风")
            }
            toolbarIcon("ellipsis", highlighted: showControlMenu || (!isMacHost && virtualMouseActive)) {
                showControlMenu = true
            }

            Rectangle()
                .fill(palette.divider)
                .frame(width: 0.8, height: 20)
                .padding(.horizontal, 4)

            toolbarIcon("chevron.down", highlighted: false) {
                withAnimation(.easeOut(duration: 0.18)) { showToolbar = false }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(.ultraThinMaterial)
        .background(palette.overlayTint)
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .stroke(palette.strongBorder, lineWidth: 0.7)
        )
        .shadow(color: palette.shadowColor, radius: 16, y: 6)
    }

    private func toolbarIcon(_ systemName: String, highlighted: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: systemName)
                .font(.system(size: 16.5, weight: .medium))
                .foregroundColor(highlighted ? palette.accentForeground : palette.primaryText)
                .frame(width: 40, height: 36)
                .background(highlighted ? palette.accentFill : Color.clear)
                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
        }
        .frame(width: 42, height: 38)
    }
}
