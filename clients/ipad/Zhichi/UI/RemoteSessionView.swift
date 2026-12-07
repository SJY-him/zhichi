import SwiftUI

struct RemoteSessionView: View {
    let profile: HostProfile
    let onExit: () -> Void

    @StateObject private var session = ZhichiSession()
    @State private var touchMode = true
    @State private var showToolbar = true
    @State private var showControlMenu = false
    @State private var mouseSpeed: Double = 2.2
    @State private var scrollSpeed: Double = 2.5
    @State private var resetTrigger = 0

    var body: some View {
        ZStack {
            Color(white: 0.05).ignoresSafeArea()

            RemoteCanvasRepresentable(
                session: session,
                touchMode: touchMode,
                mouseSpeed: mouseSpeed,
                scrollSpeed: scrollSpeed,
                pointerLockEnabled: !showControlMenu,
                resetTrigger: resetTrigger
            )
            .ignoresSafeArea()

            // Minimal telemetry pill (top-right)
            if session.state == .connected {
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

            // Connection / waiting-for-first-frame status overlay
            if session.state != .connected || !session.hasReceivedFrame {
                statusOverlay
            }

            // Bottom minimalist frosted-glass toolbar / collapsed FAB
            VStack {
                Spacer()
                if showToolbar {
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

            // Unified monochrome frosted-glass control center
            if showControlMenu {
                controlCenterOverlay
            }
        }
        .preferredColorScheme(.dark)
        .statusBarHidden(true)
        .onAppear {
            session.connect(to: profile)
        }
        .onDisappear {
            session.disconnect()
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
                    Button("重连") { session.connect(to: profile) }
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
                    Button("重试") { session.connect(to: profile) }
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

    private var bottomToolbar: some View {
        HStack(spacing: 4) {
            toolbarIcon("xmark") {
                session.disconnect()
                onExit()
            }
            toolbarIcon(touchMode ? "hand.tap" : "computermouse") {
                touchMode.toggle()
            }
            toolbarIcon("arrow.clockwise") {
                session.requestKeyFrame()
            }
            toolbarIcon("ellipsis") {
                showControlMenu = true
            }
            Spacer()
            toolbarIcon("chevron.down") {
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

    private func toolbarIcon(_ systemName: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: systemName)
                .font(.system(size: 17, weight: .medium))
                .foregroundColor(.white)
                .frame(width: 44, height: 44)
        }
    }

    private var controlCenterOverlay: some View {
        ZStack {
            Color.black.opacity(0.45)
                .ignoresSafeArea()
                .onTapGesture { showControlMenu = false }

            VStack(spacing: 0) {
                HStack {
                    Text("控制")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundColor(.white)
                    Spacer()
                    Button { showControlMenu = false } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 14, weight: .medium))
                            .foregroundColor(.white.opacity(0.7))
                            .frame(width: 30, height: 30)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)

                Divider().background(Color.white.opacity(0.12))

                VStack(spacing: 14) {
                    // Mouse & scroll speeds
                    VStack(spacing: 8) {
                        HStack {
                            Text("鼠标移动")
                                .font(.system(size: 13))
                                .foregroundColor(.white.opacity(0.8))
                            Spacer()
                            Text(String(format: "%.1fx", mouseSpeed))
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundColor(.white)
                        }
                        Slider(value: $mouseSpeed, in: 0.5...5.0, step: 0.1)
                            .tint(.white)

                        HStack {
                            Text("滚轮速度")
                                .font(.system(size: 13))
                                .foregroundColor(.white.opacity(0.8))
                            Spacer()
                            Text(String(format: "%.1fx", scrollSpeed))
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundColor(.white)
                        }
                        Slider(value: $scrollSpeed, in: 0.5...6.0, step: 0.1)
                            .tint(.white)
                    }
                    .padding(12)
                    .background(Color(white: 0.15))
                    .clipShape(RoundedRectangle(cornerRadius: 12))

                    // Video transport & actions
                    VStack(spacing: 0) {
                        Toggle(isOn: Binding(
                            get: { session.useTcpVideo },
                            set: { session.setTcpVideoMode($0) }
                        )) {
                            Text("TCP 视频直传")
                                .font(.system(size: 13.5))
                                .foregroundColor(.white)
                        }
                        .tint(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)

                        Divider().background(Color.white.opacity(0.08))

                        Button {
                            resetTrigger += 1
                            showControlMenu = false
                        } label: {
                            HStack {
                                Text("重置画布缩放")
                                    .font(.system(size: 13.5))
                                    .foregroundColor(.white)
                                Spacer()
                                Image(systemName: "arrow.up.left.and.arrow.down.right")
                                    .font(.system(size: 13))
                                    .foregroundColor(.white.opacity(0.6))
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 12)
                        }

                        Divider().background(Color.white.opacity(0.08))

                        Button {
                            session.requestKeyFrame()
                            showControlMenu = false
                        } label: {
                            HStack {
                                Text("刷新关键帧")
                                    .font(.system(size: 13.5))
                                    .foregroundColor(.white)
                                Spacer()
                                Image(systemName: "arrow.clockwise")
                                    .font(.system(size: 13))
                                    .foregroundColor(.white.opacity(0.6))
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 12)
                        }
                    }
                    .background(Color(white: 0.15))
                    .clipShape(RoundedRectangle(cornerRadius: 12))
                }
                .padding(16)
            }
            .frame(maxWidth: 420)
            .background(.ultraThinMaterial)
            .background(Color(white: 0.09).opacity(0.8))
            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .stroke(Color.white.opacity(0.2), lineWidth: 0.75)
            )
            .padding(20)
        }
    }
}
