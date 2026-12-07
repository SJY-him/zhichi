import SwiftUI
import UIKit

/// Unified minimalist monochrome frosted-glass control center merging
/// controls, virtual mouse, pointer speeds, display/stream parameters, and quick actions.
struct RemoteControlMenuView: View {
    @ObservedObject var session: ZhichiSession
    @Binding var isPresented: Bool
    @Binding var audioEnabled: Bool
    @Binding var virtualMouseActive: Bool
    @Binding var canvasLocked: Bool
    @Binding var mouseSpeed: Double
    @Binding var scrollSpeed: Double
    @Binding var targetFps: Int
    @Binding var bitrateMbps: Int
    let onResetCanvas: () -> Void
    let onPersistStreamConfig: (Int?, Int?, Bool?) -> Void

    @State private var selectedTab: Int = 0
    @State private var clipboardSentHint = false

    private let fpsChoices = [30, 60, 90, 120]
    private let bitrateChoices = [10, 20, 35, 50]

    var body: some View {
        ZStack {
            Color.black.opacity(0.45)
                .ignoresSafeArea()
                .onTapGesture { isPresented = false }

            VStack(spacing: 0) {
                header
                Divider().background(Color.white.opacity(0.12))

                ScrollView(showsIndicators: false) {
                    VStack(spacing: 12) {
                        if selectedTab == 0 {
                            controlTab
                        } else {
                            displayTab
                        }
                    }
                    .padding(16)
                }
                .frame(maxHeight: 460)
            }
            .frame(maxWidth: 420)
            .background(.ultraThinMaterial)
            .background(Color(white: 0.09).opacity(0.82))
            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .stroke(Color.white.opacity(0.20), lineWidth: 0.75)
            )
            .padding(20)
        }
        .preferredColorScheme(.dark)
    }

    private var header: some View {
        HStack(spacing: 10) {
            HStack(spacing: 4) {
                tabButton("控制", index: 0)
                tabButton("显示", index: 1)
            }
            .padding(3)
            .background(Color.white.opacity(0.08))
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))

            Spacer()

            Button { isPresented = false } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundColor(.white.opacity(0.75))
                    .frame(width: 30, height: 30)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }

    private func tabButton(_ title: String, index: Int) -> some View {
        let active = selectedTab == index
        return Button {
            selectedTab = index
        } label: {
            Text(title)
                .font(.system(size: 13, weight: .semibold))
                .foregroundColor(active ? .black : .white.opacity(0.75))
                .padding(.horizontal, 16)
                .padding(.vertical, 6)
                .background(active ? Color.white : Color.clear)
                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
    }

    private var controlTab: some View {
        VStack(spacing: 12) {
            // Toggles card
            cardGroup {
                toggleRow("远程音频", isOn: $audioEnabled)
                divider
                toggleRow("虚拟鼠标", isOn: $virtualMouseActive)
                divider
                toggleRow("锁定画布", isOn: $canvasLocked)
            }

            // Speed sliders card
            VStack(spacing: 10) {
                HStack {
                    Text("鼠标移动")
                        .font(.system(size: 13))
                        .foregroundColor(.white.opacity(0.82))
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
                        .foregroundColor(.white.opacity(0.82))
                    Spacer()
                    Text(String(format: "%.1fx", scrollSpeed))
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundColor(.white)
                }
                Slider(value: $scrollSpeed, in: 0.5...6.0, step: 0.1)
                    .tint(.white)
            }
            .padding(14)
            .background(Color(white: 0.15))
            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))

            // Quick remote actions
            cardGroup {
                actionRow(clipboardSentHint ? "已发送剪贴板" : "发送剪贴板", icon: "doc.on.clipboard") {
                    if let text = UIPasteboard.general.string, !text.isEmpty {
                        session.sendClipboardText(text)
                        clipboardSentHint = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) {
                            clipboardSentHint = false
                        }
                    }
                }
                divider
                actionRow("任务管理器", icon: "cpu") {
                    sendCombo([0xE0, 0xE1, 0x29]) // Ctrl + Shift + Esc
                    isPresented = false
                }
                divider
                actionRow("锁定远程电脑", icon: "lock") {
                    sendCombo([0xE3, 0x0F]) // Win + L
                    isPresented = false
                }
                divider
                actionRow("重置画布缩放", icon: "arrow.up.left.and.arrow.down.right") {
                    onResetCanvas()
                    isPresented = false
                }
            }
        }
    }

    private var displayTab: some View {
        VStack(spacing: 12) {
            // Transport mode
            cardGroup {
                toggleRow(
                    "TCP 视频直传",
                    isOn: Binding(
                        get: { session.useTcpVideo },
                        set: { enabled in
                            session.setTcpVideoMode(enabled)
                            onPersistStreamConfig(nil, nil, enabled)
                        }
                    )
                )
            }

            // FPS selector
            VStack(alignment: .leading, spacing: 8) {
                Text("帧率")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(.white.opacity(0.65))
                HStack(spacing: 6) {
                    ForEach(fpsChoices, id: \.self) { v in
                        let selected = targetFps == v
                        Button {
                            targetFps = v
                            session.updateVideoConfig(fps: v, bitrateMbps: bitrateMbps)
                            onPersistStreamConfig(v, nil, nil)
                        } label: {
                            Text("\(v)")
                                .font(.system(size: 13, weight: .semibold, design: .monospaced))
                                .foregroundColor(selected ? .black : .white.opacity(0.85))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8)
                                .background(selected ? Color.white : Color.white.opacity(0.08))
                                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                }
            }
            .padding(14)
            .background(Color(white: 0.15))
            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))

            // Bitrate selector
            VStack(alignment: .leading, spacing: 8) {
                Text("码率")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(.white.opacity(0.65))
                HStack(spacing: 6) {
                    ForEach(bitrateChoices, id: \.self) { mbps in
                        let selected = bitrateMbps == mbps
                        Button {
                            bitrateMbps = mbps
                            session.updateVideoConfig(fps: targetFps, bitrateMbps: mbps)
                            onPersistStreamConfig(nil, mbps, nil)
                        } label: {
                            Text("\(mbps)M")
                                .font(.system(size: 13, weight: .semibold, design: .monospaced))
                                .foregroundColor(selected ? .black : .white.opacity(0.85))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8)
                                .background(selected ? Color.white : Color.white.opacity(0.08))
                                .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                }
            }
            .padding(14)
            .background(Color(white: 0.15))
            .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))

            // Display actions
            cardGroup {
                actionRow("刷新关键帧", icon: "arrow.clockwise") {
                    session.requestKeyFrame()
                    isPresented = false
                }
            }
        }
    }

    private func sendCombo(_ hids: [UInt16]) {
        for h in hids {
            session.send(.keyEvent(usbHid: h, down: true))
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
            for h in hids.reversed() {
                session.send(.keyEvent(usbHid: h, down: false))
            }
        }
    }

    private func cardGroup<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(spacing: 0) {
            content()
        }
        .background(Color(white: 0.15))
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var divider: some View {
        Divider().background(Color.white.opacity(0.08))
    }

    private func toggleRow(_ title: String, isOn: Binding<Bool>) -> some View {
        Toggle(isOn: isOn) {
            Text(title)
                .font(.system(size: 13.5))
                .foregroundColor(.white)
        }
        .tint(.white)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    private func actionRow(_ title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack {
                Text(title)
                    .font(.system(size: 13.5))
                    .foregroundColor(.white)
                Spacer()
                Image(systemName: icon)
                    .font(.system(size: 13))
                    .foregroundColor(.white.opacity(0.65))
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
        }
    }
}
