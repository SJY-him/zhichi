import SwiftUI

struct RemoteSessionView: View {
    let profile: HostProfile
    @ObservedObject var hostStore: HostStore
    let onExit: () -> Void

    @StateObject private var session = ZhichiSession()
    @StateObject private var keyboardController = NativeKeyboardController()
    @StateObject private var keymapStore = GameKeymapStore()

    // Persistent user preferences remembered across reconnects and app launches
    @AppStorage("zhichi.pref.touchMode") private var touchMode = true
    @AppStorage("zhichi.pref.audioEnabled") private var audioEnabled = true
    @AppStorage("zhichi.pref.virtualMouse") private var virtualMouseActive = false
    @AppStorage("zhichi.pref.canvasLocked") private var canvasLocked = false
    @AppStorage("zhichi.pref.mouseSpeed") private var mouseSpeed: Double = 2.2
    @AppStorage("zhichi.pref.scrollSpeed") private var scrollSpeed: Double = 2.5

    @State private var showToolbar = true
    @State private var showNativeKeyboard = false
    @State private var showControlMenu = false
    @State private var showKeymapMenu = false

    @State private var targetFps: Int = 60
    @State private var bitrateMbps: Int = 20
    @State private var resetTrigger = 0

    private var pointerLockAllowed: Bool {
        !showControlMenu && !showKeymapMenu && !keymapStore.editing && !showNativeKeyboard
    }

    var body: some View {
        GeometryReader { geo in
            let kbHeight = NativeVirtualKeyboardView.preferredHeight(for: geo.size.height)

            ZStack {
                Color(white: 0.05).ignoresSafeArea()

                // 1. Metal video + native input + IME avoidance (real Windows cursor is in video)
                RemoteCanvasRepresentable(
                    session: session,
                    touchMode: touchMode,
                    canvasLocked: canvasLocked,
                    mouseSpeed: mouseSpeed,
                    scrollSpeed: scrollSpeed,
                    pointerLockEnabled: pointerLockAllowed,
                    keyboardVisible: showNativeKeyboard,
                    keyboardHeight: kbHeight,
                    resetTrigger: resetTrigger
                )
                .ignoresSafeArea()

                // 2. Game Keymap runtime multi-touch overlay (pass-through on empty areas)
                if keymapStore.enabled && !keymapStore.editing {
                    GameKeymapRuntimeRepresentable(store: keymapStore, session: session)
                        .ignoresSafeArea()
                }

                // 3. Floating virtual mouse trackpad
                if virtualMouseActive && !keymapStore.editing {
                    VirtualMouseOverlay(
                        session: session,
                        mouseSpeed: mouseSpeed,
                        scrollSpeed: scrollSpeed,
                        onClose: { virtualMouseActive = false }
                    )
                }

                // 4. Minimal telemetry pill (top-right)
                if session.state == .connected && !keymapStore.editing {
                    VStack {
                        HStack {
                            Spacer()
                            HStack(spacing: 8) {
                                Text("\(session.fps) FPS")
                                Text("\(session.rttMs) ms")
                                Text(session.useTcpVideo ? "TCP" : "UDP")
                            }
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundColor(.white.opacity(0.8))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(.ultraThinMaterial)
                            .background(Color.black.opacity(0.35))
                            .clipShape(Capsule())
                            .overlay(Capsule().stroke(Color.white.opacity(0.16), lineWidth: 0.6))
                        }
                        .padding(.top, 10)
                        .padding(.trailing, 14)
                        Spacer()
                    }
                    .allowsHitTesting(false)
                }

                // 5. Connection / waiting-for-first-frame status overlay
                if session.state != .connected || !session.hasReceivedFrame {
                    statusOverlay
                }

                // 6. Native full-function virtual keyboard OR streamlined 5-icon bottom toolbar
                if !keymapStore.editing {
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
                            bottomToolbar
                        } else {
                            HStack {
                                Spacer()
                                Button {
                                    withAnimation(.easeOut(duration: 0.16)) { showToolbar = true }
                                } label: {
                                    Image(systemName: "chevron.up")
                                        .font(.system(size: 15, weight: .semibold))
                                        .foregroundColor(.white)
                                        .frame(width: 40, height: 40)
                                        .background(.ultraThinMaterial)
                                        .background(Color(white: 0.1).opacity(0.45))
                                        .clipShape(Circle())
                                        .overlay(Circle().stroke(Color.white.opacity(0.22), lineWidth: 0.6))
                                }
                                .padding(.trailing, 16)
                                .padding(.bottom, 16)
                            }
                        }
                    }
                }

                // 7. Visual Game Keymap layout editor
                if keymapStore.editing {
                    GameKeymapEditorOverlay(store: keymapStore)
                }

                // 8. Unified monochrome frosted-glass control center
                if showControlMenu {
                    RemoteControlMenuView(
                        session: session,
                        isPresented: $showControlMenu,
                        audioEnabled: $audioEnabled,
                        virtualMouseActive: $virtualMouseActive,
                        canvasLocked: $canvasLocked,
                        mouseSpeed: $mouseSpeed,
                        scrollSpeed: $scrollSpeed,
                        targetFps: $targetFps,
                        bitrateMbps: $bitrateMbps,
                        onResetCanvas: { resetTrigger += 1 },
                        onPersistStreamConfig: { fps, br, tcp in
                            hostStore.updateStreamSettings(
                                id: profile.id,
                                fps: fps,
                                bitrateMbps: br,
                                preferTcpVideo: tcp
                            )
                        }
                    )
                }

                // 9. Game Keymap scheme manager overlay
                if showKeymapMenu {
                    GameKeymapMenuOverlay(
                        store: keymapStore,
                        isPresented: $showKeymapMenu
                    )
                }
            }
        }
        .preferredColorScheme(.dark)
        .statusBarHidden(true)
        .onAppear {
            targetFps = profile.targetFps
            bitrateMbps = profile.bitrateMbps
            keymapStore.resetForSessionBoundary()
            let currentSession = session
            keyboardController.onKeyEvent = { [weak currentSession] hid, down in
                currentSession?.send(.keyEvent(usbHid: hid, down: down))
            }
            session.setAudioEnabled(audioEnabled)
            session.connect(to: profile)
        }
        .onChange(of: audioEnabled) { enabled in
            session.setAudioEnabled(enabled)
        }
        .onDisappear {
            keyboardController.releaseAllKeys()
            keymapStore.resetForSessionBoundary()
            session.disconnect()
        }
    }

    private func dismissNativeKeyboard() {
        keyboardController.releaseAllKeys()
        withAnimation(.easeOut(duration: 0.16)) {
            showNativeKeyboard = false
        }
    }

    private var statusOverlay: some View {
        VStack(spacing: 14) {
            switch session.state {
            case .connecting, .authenticating:
                ProgressView()
                    .tint(.white)
                Text(session.state == .connecting ? "正在连接" : "正在认证")
                    .font(.system(size: 14))
                    .foregroundColor(.white.opacity(0.85))
                if !session.statusDetail.isEmpty {
                    Text(session.statusDetail)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundColor(.white.opacity(0.55))
                        .multilineTextAlignment(.center)
                }
            case .connected:
                ProgressView()
                    .tint(.white)
                Text("等待画面")
                    .font(.system(size: 14))
                    .foregroundColor(.white.opacity(0.85))
                Button("切换 TCP 传输") {
                    session.setTcpVideoMode(true)
                    hostStore.updateStreamSettings(id: profile.id, preferTcpVideo: true)
                }
                .font(.system(size: 12.5, weight: .medium))
                .foregroundColor(.white.opacity(0.85))
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .background(Color(white: 0.22))
                .clipShape(RoundedRectangle(cornerRadius: 8))
            case .disconnected:
                Text("已断开")
                    .font(.system(size: 14))
                    .foregroundColor(.white.opacity(0.8))
                HStack(spacing: 12) {
                    Button("返回") { onExit() }
                        .foregroundColor(.white.opacity(0.8))
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color(white: 0.2))
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                    Button("重连") {
                        let latest = hostStore.hosts.first(where: { $0.id == profile.id }) ?? profile
                        session.connect(to: latest)
                    }
                        .foregroundColor(.black)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color.white)
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                }
            case .failed(let message):
                Image(systemName: "exclamationmark.triangle")
                    .font(.system(size: 24))
                    .foregroundColor(.white)
                Text(message)
                    .font(.system(size: 13.5))
                    .foregroundColor(.white.opacity(0.85))
                    .multilineTextAlignment(.center)
                HStack(spacing: 12) {
                    Button("返回") { onExit() }
                        .foregroundColor(.white.opacity(0.8))
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color(white: 0.2))
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                    Button("重试") {
                        let latest = hostStore.hosts.first(where: { $0.id == profile.id }) ?? profile
                        session.connect(to: latest)
                    }
                        .foregroundColor(.black)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color.white)
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                }
            }
        }
        .padding(24)
        .background(.ultraThinMaterial)
        .background(Color(white: 0.1).opacity(0.65))
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .stroke(Color.white.opacity(0.18), lineWidth: 0.7)
        )
    }

    // Streamlined 5-icon monochrome frosted toolbar:
    // Close | Native Keyboard | One-Tap Touch/Mouse | Game Keymap | Unified Control Center
    private var bottomToolbar: some View {
        HStack(spacing: 4) {
            toolbarIcon("xmark", highlighted: false) {
                keyboardController.releaseAllKeys()
                keymapStore.resetForSessionBoundary()
                session.disconnect()
                onExit()
            }
            toolbarIcon("keyboard", highlighted: showNativeKeyboard) {
                withAnimation(.easeOut(duration: 0.16)) {
                    showNativeKeyboard.toggle()
                }
            }
            toolbarIcon(touchMode ? "hand.tap" : "computermouse", highlighted: false) {
                touchMode.toggle()
            }
            toolbarIcon("gamecontroller", highlighted: keymapStore.enabled) {
                showKeymapMenu = true
            }
            toolbarIcon("ellipsis", highlighted: showControlMenu || virtualMouseActive) {
                showControlMenu = true
            }
            Spacer()
            toolbarIcon("chevron.down", highlighted: false) {
                withAnimation(.easeOut(duration: 0.16)) { showToolbar = false }
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 48)
        .background(.ultraThinMaterial)
        .background(Color(white: 0.1).opacity(0.45))
        .overlay(
            Rectangle()
                .frame(height: 0.5)
                .foregroundColor(Color.white.opacity(0.22)),
            alignment: .top
        )
    }

    private func toolbarIcon(_ systemName: String, highlighted: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: systemName)
                .font(.system(size: 17, weight: .medium))
                .foregroundColor(highlighted ? .black : .white)
                .frame(width: 40, height: 36)
                .background(highlighted ? Color.white : Color.clear)
                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
        .frame(width: 44, height: 44)
    }
}
