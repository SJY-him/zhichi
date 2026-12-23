import AppKit
import SwiftUI

@main
struct ZhichiHostMacApp: App {
    @StateObject private var server = MacHostServer()

    var body: some Scene {
        MenuBarExtra {
            MacHostMenuView(server: server)
        } label: {
            Image(systemName: server.connectedPeer != nil ? "display.and.arrow.down" : "display")
        }
        .menuBarExtraStyle(.window)
    }
}

private struct MacHostMenuView: View {
    @ObservedObject var server: MacHostServer
    @State private var selectedNic = 0
    @State private var revealSecret = false
    @State private var editingSecret = false
    @State private var secretDraft = ""
    @State private var customWidthText = ""
    @State private var customHeightText = ""
    @State private var toast: String?

    private let fpsOptions = [30, 60, 90, 120]
    private let bitrateOptions = [35, 60, 80, 120]

    private var currentInterface: HostInterfaceAddress {
        if server.interfaces.isEmpty {
            return HostInterfaceAddress(name: "lo", ip: "127.0.0.1")
        }
        return server.interfaces[selectedNic % server.interfaces.count]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            headerRow
            statusCard
            addressCard
            secretCard
            virtualDisplayCard
            qualityCard
            permissionCard
            footerRow
        }
        .padding(14)
        .frame(width: 326)
        .onAppear {
            customWidthText = "\(server.virtualDisplayCustomW)"
            customHeightText = "\(server.virtualDisplayCustomH)"
            server.refreshEnvironment()
        }
    }

    private var headerRow: some View {
        HStack {
            Text("咫尺")
                .font(.system(size: 15, weight: .semibold))
            if let toast {
                Text(toast)
                    .font(.system(size: 11, weight: .medium))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Color.primary)
                    .foregroundColor(Color(NSColor.windowBackgroundColor))
                    .clipShape(Capsule())
            }
            Spacer()
            Button {
                server.refreshEnvironment()
            } label: {
                Image(systemName: "arrow.clockwise")
                    .font(.system(size: 12, weight: .medium))
            }
            .buttonStyle(.plain)
        }
    }

    private var statusCard: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(server.connectedPeer != nil ? Color.primary : Color.secondary.opacity(0.45))
                .frame(width: 7, height: 7)
            if let peer = server.connectedPeer {
                Text("\(peer) · \(server.currentFps)fps")
                    .font(.system(size: 12, weight: .medium))
                    .lineLimit(1)
            } else if server.listening {
                Text("等待连接")
                    .font(.system(size: 12, weight: .medium))
            } else {
                Text("服务已停止")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundColor(.secondary)
            }
            Spacer()
            Text(server.displaySizeText)
                .font(.system(size: 11, design: .monospaced))
                .foregroundColor(.secondary)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 9)
        .background(Color.primary.opacity(0.05))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private var addressCard: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("连接地址")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Spacer()
                if server.interfaces.count > 1 {
                    Button {
                        selectedNic = (selectedNic + 1) % server.interfaces.count
                    } label: {
                        Text(currentInterface.name)
                            .font(.system(size: 11, design: .monospaced))
                    }
                    .buttonStyle(.plain)
                }
            }
            HStack {
                Text("\(currentInterface.ip):\(server.port)")
                    .font(.system(size: 13, weight: .medium, design: .monospaced))
                    .lineLimit(1)
                Spacer()
                Button("复制") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString("\(currentInterface.ip):\(server.port)", forType: .string)
                    showToast("已复制")
                }
                .font(.system(size: 11))
            }
        }
        .padding(10)
        .background(Color.primary.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private var secretCard: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("连接口令")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Spacer()
                Button {
                    revealSecret.toggle()
                } label: {
                    Image(systemName: revealSecret ? "eye.slash" : "eye")
                        .font(.system(size: 11))
                }
                .buttonStyle(.plain)
            }
            HStack(spacing: 6) {
                if editingSecret {
                    TextField("", text: $secretDraft)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 12, design: .monospaced))
                    Button("保存") {
                        let trimmed = secretDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                        if !trimmed.isEmpty {
                            server.secret = trimmed
                            showToast("已保存")
                        }
                        editingSecret = false
                    }
                    .font(.system(size: 11))
                } else {
                    Text(revealSecret ? server.secret : String(repeating: "•", count: min(12, max(6, server.secret.count))))
                        .font(.system(size: 12, design: .monospaced))
                        .lineLimit(1)
                    Spacer()
                    Button("复制") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(server.secret, forType: .string)
                        showToast("已复制")
                    }
                    .font(.system(size: 11))
                    Button("修改") {
                        secretDraft = server.secret
                        editingSecret = true
                    }
                    .font(.system(size: 11))
                }
            }
        }
        .padding(10)
        .background(Color.primary.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private var virtualDisplayCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("虚拟屏")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Spacer()
                if server.virtualDisplayPreset != .off {
                    Toggle("HiDPI", isOn: Binding(
                        get: { server.virtualDisplayHiDPI },
                        set: { newVal in
                            server.virtualDisplayHiDPI = newVal
                            server.applyVirtualDisplay()
                            showToast(newVal ? "HiDPI 已开" : "1x 原生")
                        }
                    ))
                    .toggleStyle(.switch)
                    .controlSize(.mini)
                    .font(.system(size: 11))
                }
            }

            let row1: [VirtualDisplayPreset] = [.off, .p2560x1600, .p2560x1440]
            let row2: [VirtualDisplayPreset] = [.p3072x1920, .p3840x2160, .ipadAir, .custom]
            HStack(spacing: 4) {
                ForEach(row1) { preset in
                    pillButton(preset.label, selected: server.virtualDisplayPreset == preset) {
                        server.virtualDisplayPreset = preset
                        server.applyVirtualDisplay()
                        showToast(preset.label)
                    }
                }
            }
            HStack(spacing: 4) {
                ForEach(row2) { preset in
                    pillButton(preset.label, selected: server.virtualDisplayPreset == preset) {
                        server.virtualDisplayPreset = preset
                        if preset != .custom {
                            server.applyVirtualDisplay()
                            showToast(preset.label)
                        }
                    }
                }
            }

            if server.virtualDisplayPreset == .custom {
                HStack(spacing: 6) {
                    TextField("宽", text: $customWidthText)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 11, design: .monospaced))
                        .frame(width: 72)
                    Text("×")
                        .font(.system(size: 11))
                        .foregroundColor(.secondary)
                    TextField("高", text: $customHeightText)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 11, design: .monospaced))
                        .frame(width: 72)
                    Spacer()
                    Button("应用") {
                        if let w = Int(customWidthText.trimmingCharacters(in: .whitespaces)),
                           let h = Int(customHeightText.trimmingCharacters(in: .whitespaces)),
                           w >= 1280, w <= 3840, h >= 720, h <= 2400 {
                            server.virtualDisplayCustomW = w
                            server.virtualDisplayCustomH = h
                            server.applyVirtualDisplay()
                            showToast("\(w)×\(h)")
                        } else {
                            showToast("范围 1280-3840 × 720-2400")
                        }
                    }
                    .font(.system(size: 11))
                }
            }
        }
        .padding(10)
        .background(Color.primary.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private var qualityCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("帧率")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Spacer()
                HStack(spacing: 4) {
                    ForEach(fpsOptions, id: \.self) { fps in
                        pillButton("\(fps)", selected: server.defaultFps == fps) {
                            server.defaultFps = fps
                            server.applyStreamQuality()
                            showToast("\(fps) FPS")
                        }
                    }
                }
            }
            HStack {
                Text("码率")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Spacer()
                HStack(spacing: 4) {
                    ForEach(bitrateOptions, id: \.self) { mbps in
                        pillButton("\(mbps)M", selected: server.defaultBitrateMbps == mbps) {
                            server.defaultBitrateMbps = mbps
                            server.applyStreamQuality()
                            showToast("\(mbps) Mbps")
                        }
                    }
                }
            }
        }
        .padding(10)
        .background(Color.primary.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private var permissionCard: some View {
        VStack(spacing: 6) {
            HStack {
                Text("开机自启")
                    .font(.system(size: 12))
                Spacer()
                Toggle("", isOn: $server.launchAtLogin)
                    .labelsHidden()
                    .toggleStyle(.switch)
                    .controlSize(.mini)
            }
            Divider()
            HStack {
                Text("防休眠保活")
                    .font(.system(size: 12))
                Spacer()
                Toggle("", isOn: $server.keepAliveEnabled)
                    .labelsHidden()
                    .toggleStyle(.switch)
                    .controlSize(.mini)
            }
            Divider()
            HStack(spacing: 6) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("共享文件夹")
                        .font(.system(size: 12))
                    Text(server.effectiveShareURL.lastPathComponent)
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundColor(.secondary)
                        .lineLimit(1)
                }
                Spacer()
                Button("路径") {
                    server.chooseShareFolder()
                }
                .font(.system(size: 11))
                Button("打开") {
                    server.openShareFolder()
                }
                .font(.system(size: 11))
            }
            Divider()
            permissionRow(
                title: "屏幕录制",
                granted: server.screenPermissionGranted,
                action: { server.requestScreenPermission() }
            )
            Divider()
            permissionRow(
                title: "辅助功能",
                granted: server.accessibilityGranted,
                action: { server.requestAccessibilityPermission() }
            )
            if let err = server.lastError {
                Divider()
                Text(err)
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .lineLimit(2)
            }
        }
        .padding(10)
        .background(Color.primary.opacity(0.04))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private func permissionRow(title: String, granted: Bool, action: @escaping () -> Void) -> some View {
        HStack {
            Text(title)
                .font(.system(size: 12))
            Spacer()
            if granted {
                Text("已授权")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
            } else {
                Button("授权", action: action)
                    .font(.system(size: 11))
            }
        }
    }

    private var footerRow: some View {
        HStack {
            Button(server.listening ? "重启服务" : "启动服务") {
                server.restart()
                showToast("已刷新")
            }
            .font(.system(size: 11))
            Spacer()
            Button("退出") {
                server.stop()
                NSApplication.shared.terminate(nil)
            }
            .font(.system(size: 11))
        }
    }

    private func pillButton(_ title: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(selected ? Color.primary : Color.primary.opacity(0.06))
                .foregroundColor(selected ? Color(NSColor.windowBackgroundColor) : .primary)
                .clipShape(RoundedRectangle(cornerRadius: 5))
        }
        .buttonStyle(.plain)
    }

    private func showToast(_ text: String) {
        toast = text
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
            if toast == text {
                toast = nil
            }
        }
    }
}
