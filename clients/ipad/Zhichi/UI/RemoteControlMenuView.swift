import SwiftUI
import UIKit

/// Unified minimalist monochrome frosted-glass control center following system Light / Dark mode.
struct RemoteControlMenuView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var session: ZhichiSession
    let mode: RemoteDisplayMode
    let onSwitchMode: (RemoteDisplayMode) -> Void
    @Binding var vdispPreset: VirtualDisplayResolutionPreset
    @Binding var vdispCustomW: Int
    @Binding var vdispCustomH: Int
    let onApplyVirtualResolution: () -> Void
    @Binding var isPresented: Bool
    @Binding var audioEnabled: Bool
    @Binding var gamepadEnabled: Bool
    @Binding var gamepadRumble: Bool
    @Binding var autoClipboardSync: Bool
    @Binding var virtualMouseActive: Bool
    @Binding var canvasLocked: Bool
    @Binding var mouseSpeed: Double
    @Binding var scrollSpeed: Double
    @Binding var reverseScroll: Bool
    @Binding var targetFps: Int
    @Binding var bitrateMbps: Int
    @Binding var sharpness: Double
    let onResetCanvas: () -> Void
    let onPersistStreamConfig: (Int?, Int?, Bool?, Bool?) -> Void

    @State private var selectedTab: Int = 0
    @State private var clipboardSentHint = false
    @State private var pickingFile = false
    @State private var pickingPhoto = false
    @State private var customWText: String = ""
    @State private var customHText: String = ""

    private struct SharpnessOption: Identifiable {
        let id: String
        let value: Double
    }

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }
    private var isMacHost: Bool { session.hostOs == .macOS }
    private var fpsChoices: [Int] {
        if isMacHost { return [30, 60] }
        return mode.isVirtualDisplay ? [30, HostProfile.displayRefreshRate] : [30, 60, 90, 120]
    }
    private let vdispRow1: [VirtualDisplayResolutionPreset] = [.native, .fhd, .wuxga, .qhd]
    private let vdispRow2: [VirtualDisplayResolutionPreset] = [.wqxga, .uhd, .custom]
    private let bitrateChoices = [10, 20, 35, 50, 80]
    private let sharpnessChoices: [SharpnessOption] = [
        SharpnessOption(id: "关", value: 0.0),
        SharpnessOption(id: "低", value: 0.30),
        SharpnessOption(id: "中", value: 0.55),
        SharpnessOption(id: "高", value: 0.85),
    ]

    var body: some View {
        ZStack {
            palette.dimBackdrop
                .ignoresSafeArea()
                .onTapGesture { isPresented = false }

            VStack(spacing: 0) {
                header
                Rectangle()
                    .fill(palette.divider)
                    .frame(height: 0.6)

                ScrollView(showsIndicators: false) {
                    VStack(spacing: 12) {
                        switch selectedTab {
                        case 0: controlTab
                        case 1: displayTab
                        default: fileTab
                        }
                    }
                    .padding(16)
                }
                .frame(maxHeight: 470)
            }
            .frame(maxWidth: 420)
            .background(.ultraThinMaterial)
            .background(palette.overlayTint)
            .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .stroke(palette.strongBorder, lineWidth: 0.75)
            )
            .shadow(color: palette.shadowColor, radius: 26, y: 10)
            .padding(20)
        }
        .onChange(of: selectedTab) { tab in
            if tab == 2 { session.refreshSharedFiles() }
        }
        .sheet(isPresented: $pickingFile) {
            TransferDocumentPicker(session: session, presented: $pickingFile)
        }
        .sheet(isPresented: $pickingPhoto) {
            TransferPhotoPicker(session: session, presented: $pickingPhoto)
        }
        .onAppear {
            customWText = "\(vdispCustomW)"
            customHText = "\(vdispCustomH)"
        }
    }

    private var virtualResolutionCard: some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack {
                Text("虚拟屏分辨率")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(palette.secondaryText)
                Spacer()
                if session.remoteSize.width > 0 && session.remoteSize.height > 0 {
                    Text("\(Int(session.remoteSize.width)) × \(Int(session.remoteSize.height))")
                        .font(.system(size: 12, weight: .medium, design: .monospaced))
                        .foregroundColor(palette.secondaryText)
                }
            }

            HStack(spacing: 6) {
                ForEach(vdispRow1) { preset in
                    vdispPresetButton(preset)
                }
            }
            HStack(spacing: 6) {
                ForEach(vdispRow2) { preset in
                    vdispPresetButton(preset)
                }
            }

            if vdispPreset == .custom {
                HStack(spacing: 8) {
                    TextField("宽", text: $customWText)
                        .keyboardType(.numberPad)
                        .font(.system(size: 13, weight: .medium, design: .monospaced))
                        .foregroundColor(palette.primaryText)
                        .multilineTextAlignment(.center)
                        .padding(.vertical, 7)
                        .background(palette.controlFill)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))

                    Text("×")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundColor(palette.secondaryText)

                    TextField("高", text: $customHText)
                        .keyboardType(.numberPad)
                        .font(.system(size: 13, weight: .medium, design: .monospaced))
                        .foregroundColor(palette.primaryText)
                        .multilineTextAlignment(.center)
                        .padding(.vertical, 7)
                        .background(palette.controlFill)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))

                    Button {
                        applyCustomResolution()
                    } label: {
                        Text("应用")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundColor(palette.accentForeground)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 7)
                            .background(palette.accentFill)
                            .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                }
            }
        }
        .padding(14)
        .background(palette.groupSurface)
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
        )
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private func vdispPresetButton(_ preset: VirtualDisplayResolutionPreset) -> some View {
        let selected = vdispPreset == preset
        return Button {
            vdispPreset = preset
            if preset != .custom {
                onApplyVirtualResolution()
            } else {
                customWText = "\(vdispCustomW)"
                customHText = "\(vdispCustomH)"
            }
        } label: {
            Text(preset.rawValue)
                .font(.system(size: 12.5, weight: .semibold))
                .foregroundColor(selected ? palette.accentForeground : palette.primaryText)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 8)
                .background(selected ? palette.accentFill : palette.controlFill)
                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
    }

    private func applyCustomResolution() {
        let rawW = Int(customWText.trimmingCharacters(in: .whitespaces)) ?? vdispCustomW
        let rawH = Int(customHText.trimmingCharacters(in: .whitespaces)) ?? vdispCustomH
        var w = max(640, min(4096, rawW))
        var h = max(480, min(4096, rawH))
        let pixels = Double(w) * Double(h)
        if pixels > 8_388_608 {
            let scale = (8_388_608 / pixels).squareRoot()
            w = Int((Double(w) * scale).rounded(.down))
            h = Int((Double(h) * scale).rounded(.down))
        }
        w &= ~1
        h &= ~1
        vdispCustomW = max(640, w)
        vdispCustomH = max(480, h)
        customWText = "\(vdispCustomW)"
        customHText = "\(vdispCustomH)"
        vdispPreset = .custom
        onApplyVirtualResolution()
    }

    private var header: some View {
        HStack(spacing: 10) {
            HStack(spacing: 3) {
                tabButton("控制", index: 0)
                tabButton("显示", index: 1)
                tabButton("文件", index: 2)
            }
            .padding(3)
            .background(palette.controlFill)
            .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))

            Spacer()

            Button { isPresented = false } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundColor(palette.secondaryText)
                    .frame(width: 30, height: 30)
                    .background(palette.controlFill)
                    .clipShape(Circle())
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }

    private func tabButton(_ title: String, index: Int) -> some View {
        let active = selectedTab == index
        return Button {
            withAnimation(.easeOut(duration: 0.16)) {
                selectedTab = index
            }
        } label: {
            Text(title)
                .font(.system(size: 13, weight: .semibold))
                .foregroundColor(active ? palette.accentForeground : palette.secondaryText)
                .padding(.horizontal, 13)
                .padding(.vertical, 6)
                .background(active ? palette.accentFill : Color.clear)
                .clipShape(RoundedRectangle(cornerRadius: 8.5, style: .continuous))
        }
    }

    private var controlTab: some View {
        VStack(spacing: 12) {
            cardGroup {
                if !isMacHost && mode != .window {
                    toggleRow(
                        "隐私屏",
                        isOn: Binding(
                            get: { session.privacyModeEnabled },
                            set: { session.setPrivacyMode($0) }
                        )
                    )
                    rowDivider
                }
                toggleRow("远程音频", isOn: $audioEnabled)
                if !isMacHost {
                    rowDivider
                    toggleRow("远程麦克风", isOn: Binding(
                        get: { session.micEnabled },
                        set: { session.setMicEnabled($0) }
                    ))
                    if let notice = session.micStatusNotice {
                        Text(notice)
                            .font(.footnote)
                            .foregroundColor(palette.secondaryText)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 14)
                            .padding(.bottom, 10)
                    }
                    rowDivider
                    Group {
                        toggleRow("远程摄像头", isOn: Binding(
                            get: { session.cameraEnabled },
                            set: { session.setCameraEnabled($0) }
                        ))
                        if session.cameraEnabled {
                            actionRow(session.cameraBackFacing ? "切换前置摄像头" : "切换后置摄像头",
                                      icon: "arrow.triangle.2.circlepath.camera") {
                                session.toggleCameraFacing()
                            }
                        }
                        if let notice = session.cameraStatusNotice {
                            Text(notice)
                                .font(.footnote)
                                .foregroundColor(palette.secondaryText)
                                .lineLimit(1)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 14)
                                .padding(.bottom, 10)
                        }
                    }
                }
                if isMacHost || mode != .window {
                    rowDivider
                    toggleRow("自动剪贴板", isOn: $autoClipboardSync)
                }
                Group {
                    rowDivider
                    toggleRow("虚拟鼠标", isOn: $virtualMouseActive)
                    if !isMacHost {
                        rowDivider
                        toggleRow("远程手柄", isOn: $gamepadEnabled)
                        rowDivider
                        toggleRow("手柄震动", isOn: $gamepadRumble)
                    }
                    rowDivider
                    toggleRow("锁定画布", isOn: $canvasLocked)
                }
            }

            VStack(spacing: 10) {
                HStack {
                    Text("鼠标移动")
                        .font(.system(size: 13.5))
                        .foregroundColor(palette.primaryText)
                    Spacer()
                    Text(String(format: "%.1fx", mouseSpeed))
                        .font(.system(size: 12, weight: .medium, design: .monospaced))
                        .foregroundColor(palette.secondaryText)
                }
                Slider(value: $mouseSpeed, in: 0.5...5.0, step: 0.1)
                    .tint(palette.accentFill)

                HStack {
                    Text("滚轮速度")
                        .font(.system(size: 13.5))
                        .foregroundColor(palette.primaryText)
                    Spacer()
                    Text(String(format: "%.1fx", scrollSpeed))
                        .font(.system(size: 12, weight: .medium, design: .monospaced))
                        .foregroundColor(palette.secondaryText)
                }
                Slider(value: $scrollSpeed, in: 0.5...6.0, step: 0.1)
                    .tint(palette.accentFill)

                Rectangle()
                    .fill(palette.divider)
                    .frame(height: 0.6)
                    .padding(.vertical, 2)

                Toggle(isOn: $reverseScroll) {
                    Text("滚轮反向")
                        .font(.system(size: 13.5))
                        .foregroundColor(palette.primaryText)
                }
                .tint(palette.toggleTint)
            }
            .padding(14)
            .background(palette.groupSurface)
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
            )
            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))

            cardGroup {
                actionRow(clipboardSentHint ? "已发送剪贴板" : "发送剪贴板", icon: "doc.on.clipboard") {
                    if session.sendCurrentClipboard() {
                        clipboardSentHint = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) {
                            clipboardSentHint = false
                        }
                    }
                }
                rowDivider
                if isMacHost || mode != .window {
                    if !isMacHost {
                        actionRow("任务管理器", icon: "cpu") {
                            sendCombo([0xE0, 0xE1, 0x29]) // Ctrl + Shift + Esc
                            isPresented = false
                        }
                        rowDivider
                    }
                    actionRow("锁定远程电脑", icon: "lock") {
                        sendCombo(isMacHost ? [0xE0, 0xE3, 0x14] : [0xE3, 0x0F]) // Ctrl+Cmd+Q or Win+L
                        isPresented = false
                    }
                    rowDivider
                }
                actionRow("重置画布缩放", icon: "arrow.up.left.and.arrow.down.right") {
                    onResetCanvas()
                    isPresented = false
                }
            }
        }
    }

    private var fileTab: some View {
        VStack(spacing: 12) {
            cardGroup {
                HStack(spacing: 0) {
                    Button { pickingFile = true } label: {
                        Label("发文件", systemImage: "doc.badge.plus").frame(maxWidth: .infinity, minHeight: 48)
                    }
                    Divider().frame(height: 20)
                    Button { pickingPhoto = true } label: {
                        Label("发照片", systemImage: "photo").frame(maxWidth: .infinity, minHeight: 48)
                    }
                }
                .disabled(session.activeTransfer != nil)
                .opacity(session.activeTransfer == nil ? 1 : 0.45)
            }
            if let progress = session.activeTransfer {
                transferCard(progress)
            }
            if let notice = session.fileTransferNotice {
                Text(notice)
                    .font(.footnote)
                    .foregroundColor(palette.secondaryText)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 6)
            }
            cardGroup {
                HStack {
                    Text("共享文件夹").fontWeight(.medium)
                    Spacer()
                    if session.isLoadingSharedFiles {
                        ProgressView().controlSize(.small).frame(width: 44, height: 44)
                    } else {
                        Button { session.refreshSharedFiles() } label: {
                            Image(systemName: "arrow.clockwise").frame(width: 44, height: 44)
                        }
                        .accessibilityLabel("刷新")
                    }
                }
                .padding(.leading, 14)
                .padding(.trailing, 4)
                ForEach(session.sharedFiles) { entry in
                    rowDivider
                    Button { session.downloadSharedFile(entry) } label: {
                        HStack(spacing: 10) {
                            Text(entry.name).lineLimit(1).truncationMode(.middle)
                            Spacer(minLength: 0)
                            Text(ByteCountFormatter.string(fromByteCount: Int64(clamping: entry.size), countStyle: .file))
                                .font(.caption)
                                .foregroundColor(palette.secondaryText)
                                .fixedSize()
                            Image(systemName: "arrow.down.circle").font(.body)
                        }
                        .padding(.horizontal, 14)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                    }
                    .disabled(session.activeTransfer != nil)
                }
            }
        }
        .font(.system(size: 14))
        .foregroundColor(palette.primaryText)
        .tint(palette.primaryText)
        .buttonStyle(.plain)
        .symbolRenderingMode(.monochrome)
    }

    private func transferCard(_ progress: FileTransferProgress) -> some View {
        let fraction = Double(progress.bytesTransferred) / Double(max(progress.totalBytes, 1))
        return cardGroup {
            VStack(spacing: 4) {
                HStack {
                    Image(systemName: progress.isUpload ? "arrow.up" : "arrow.down")
                    Text(progress.fileName).lineLimit(1).truncationMode(.middle)
                    Spacer()
                    Text("\(Int(fraction * 100))%").monospacedDigit().foregroundColor(palette.secondaryText)
                    Button { session.cancelActiveTransfer() } label: {
                        Image(systemName: "xmark").frame(width: 40, height: 40)
                    }
                    .accessibilityLabel("取消传输")
                }
                ProgressView(value: fraction)
            }
            .padding(.horizontal, 14)
            .padding(.bottom, 14)
        }
    }

    private var displayTab: some View {
        VStack(spacing: 12) {
            if !isMacHost {
                cardGroup {
                    Picker("显示模式", selection: Binding(
                        get: { mode },
                        set: { if $0 != mode { onSwitchMode($0) } }
                    )) {
                        ForEach(RemoteDisplayMode.allCases, id: \.self) { option in
                            Text(option.rawValue).tag(option)
                        }
                    }
                    .pickerStyle(.segmented)
                    .padding(10)
                    if mode == .window {
                        rowDivider
                        actionRow("选择其他窗口", icon: "macwindow") { onSwitchMode(.window) }
                    } else if mode == .virtualDisplay {
                        rowDivider
                        actionRow("将当前窗口移到下一屏", icon: "rectangle.on.rectangle") {
                            sendCombo([0xE3, 0xE1, 0x4F])
                            isPresented = false
                        }
                    }
                }
                if mode.isVirtualDisplay {
                    virtualResolutionCard
                }
                cardGroup {
                    toggleRow(
                        "4:4:4 色彩",
                        isOn: Binding(
                            get: { session.is444Active },
                            set: { enabled in
                                session.setChroma444(enabled)
                                onPersistStreamConfig(nil, nil, nil, enabled)
                            }
                        )
                    )
                    rowDivider
                    toggleRow(
                        "TCP 视频直传",
                        isOn: Binding(
                            get: { session.useTcpVideo },
                            set: { enabled in
                                session.setTcpVideoMode(enabled)
                                onPersistStreamConfig(nil, nil, enabled, nil)
                            }
                        )
                    )
                }
            }

            VStack(alignment: .leading, spacing: 9) {
                Text("帧率")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(palette.secondaryText)
                HStack(spacing: 6) {
                    ForEach(fpsChoices, id: \.self) { v in
                        let selected = targetFps == v
                        Button {
                            targetFps = v
                            session.updateVideoConfig(fps: v, bitrateMbps: bitrateMbps)
                            onPersistStreamConfig(v, nil, nil, nil)
                        } label: {
                            Text("\(v)")
                                .font(.system(size: 13, weight: .semibold, design: .monospaced))
                                .foregroundColor(selected ? palette.accentForeground : palette.primaryText)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8.5)
                                .background(selected ? palette.accentFill : palette.controlFill)
                                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                        }
                    }
                }
            }
            .padding(14)
            .background(palette.groupSurface)
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
            )
            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))

            VStack(alignment: .leading, spacing: 9) {
                Text("码率")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(palette.secondaryText)
                HStack(spacing: 6) {
                    ForEach(bitrateChoices, id: \.self) { mbps in
                        let selected = bitrateMbps == mbps
                        Button {
                            bitrateMbps = mbps
                            session.updateVideoConfig(fps: targetFps, bitrateMbps: mbps)
                            onPersistStreamConfig(nil, mbps, nil, nil)
                        } label: {
                            Text("\(mbps)M")
                                .font(.system(size: 13, weight: .semibold, design: .monospaced))
                                .foregroundColor(selected ? palette.accentForeground : palette.primaryText)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8.5)
                                .background(selected ? palette.accentFill : palette.controlFill)
                                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                        }
                    }
                }
            }
            .padding(14)
            .background(palette.groupSurface)
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
            )
            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))

            VStack(alignment: .leading, spacing: 9) {
                Text("锐化")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundColor(palette.secondaryText)
                HStack(spacing: 6) {
                    ForEach(sharpnessChoices) { opt in
                        let selected = abs(sharpness - opt.value) < 0.05
                        Button {
                            sharpness = opt.value
                        } label: {
                            Text(opt.id)
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundColor(selected ? palette.accentForeground : palette.primaryText)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8.5)
                                .background(selected ? palette.accentFill : palette.controlFill)
                                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                        }
                    }
                }
            }
            .padding(14)
            .background(palette.groupSurface)
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
            )
            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))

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
        .background(palette.groupSurface)
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
        )
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private var rowDivider: some View {
        Rectangle()
            .fill(palette.divider)
            .frame(height: 0.6)
            .padding(.leading, 14)
    }

    private func toggleRow(_ title: String, isOn: Binding<Bool>) -> some View {
        Toggle(isOn: isOn) {
            Text(title)
                .font(.system(size: 14))
                .foregroundColor(palette.primaryText)
        }
        .tint(palette.toggleTint)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    private func actionRow(_ title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack {
                Text(title)
                    .font(.system(size: 14))
                    .foregroundColor(palette.primaryText)
                Spacer()
                Image(systemName: icon)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundColor(palette.secondaryText)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12.5)
            .contentShape(Rectangle())
        }
    }
}
