import SwiftUI
import UIKit

/// Minimalist monochrome frosted-glass scheme switcher & actions modal following system Light / Dark mode.
struct GameKeymapMenuOverlay: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var store: GameKeymapStore
    @Binding var isPresented: Bool

    @State private var showingNewPrompt = false
    @State private var newSchemeName = ""
    @State private var showingUrlPrompt = false
    @State private var importUrlText = ""
    @State private var isDownloadingUrl = false
    @State private var feedbackText: String?

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    var body: some View {
        ZStack {
            palette.dimBackdrop
                .ignoresSafeArea()
                .onTapGesture { isPresented = false }

            VStack(spacing: 0) {
                HStack {
                    Text("按键方案")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundColor(palette.primaryText)
                    if let feedbackText {
                        Text(feedbackText)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundColor(palette.accentForeground)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(palette.accentFill)
                            .clipShape(Capsule())
                    }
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

                Rectangle().fill(palette.divider).frame(height: 0.6)

                ScrollView(showsIndicators: false) {
                    VStack(spacing: 12) {
                        Toggle(isOn: $store.enabled) {
                            Text("启用按键映射")
                                .font(.system(size: 14, weight: .medium))
                                .foregroundColor(palette.primaryText)
                        }
                        .tint(palette.toggleTint)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 11)
                        .background(palette.groupSurface)
                        .overlay(
                            RoundedRectangle(cornerRadius: 14, style: .continuous)
                                .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
                        )
                        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))

                        VStack(spacing: 0) {
                            ForEach(Array(store.schemes.enumerated()), id: \.element.id) { idx, scheme in
                                let active = scheme.id == store.activeScheme?.id
                                HStack {
                                    Button {
                                        store.selectScheme(scheme.id)
                                    } label: {
                                        HStack(spacing: 10) {
                                            Image(systemName: active ? "checkmark.circle.fill" : "circle")
                                                .font(.system(size: 15))
                                                .foregroundColor(active ? palette.primaryText : palette.tertiaryText)
                                            Text(scheme.name)
                                                .font(.system(size: 14, weight: active ? .semibold : .regular))
                                                .foregroundColor(palette.primaryText)
                                                .lineLimit(1)
                                            Spacer()
                                            Text("\(scheme.controls.count)")
                                                .font(.system(size: 12, design: .monospaced))
                                                .foregroundColor(palette.secondaryText)
                                        }
                                        .contentShape(Rectangle())
                                    }

                                    if store.schemes.count > 1 {
                                        Button {
                                            store.deleteScheme(scheme.id)
                                        } label: {
                                            Image(systemName: "trash")
                                                .font(.system(size: 13))
                                                .foregroundColor(palette.tertiaryText)
                                                .frame(width: 32, height: 32)
                                        }
                                    }
                                }
                                .padding(.horizontal, 14)
                                .padding(.vertical, 10)

                                if idx < store.schemes.count - 1 {
                                    Rectangle()
                                        .fill(palette.divider)
                                        .frame(height: 0.6)
                                        .padding(.leading, 14)
                                }
                            }
                        }
                        .background(palette.groupSurface)
                        .overlay(
                            RoundedRectangle(cornerRadius: 14, style: .continuous)
                                .stroke(palette.border.opacity(0.6), lineWidth: 0.6)
                        )
                        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))

                        HStack(spacing: 10) {
                            Button {
                                store.enabled = true
                                store.editing = true
                                isPresented = false
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "slider.horizontal.3")
                                        .font(.system(size: 13))
                                    Text("编辑布局")
                                        .font(.system(size: 13.5, weight: .semibold))
                                }
                                .foregroundColor(palette.primaryText)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 11)
                                .background(palette.controlFill)
                                .overlay(
                                    RoundedRectangle(cornerRadius: 11, style: .continuous)
                                        .stroke(palette.strongBorder, lineWidth: 0.7)
                                )
                                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                            }

                            Button {
                                newSchemeName = ""
                                showingNewPrompt = true
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "plus")
                                        .font(.system(size: 13, weight: .semibold))
                                    Text("新建方案")
                                        .font(.system(size: 13.5, weight: .semibold))
                                }
                                .foregroundColor(palette.accentForeground)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 11)
                                .background(palette.accentFill)
                                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                            }
                        }

                        HStack(spacing: 7) {
                            actionPill("复制") {
                                store.duplicateActiveScheme()
                                showFeedback("已复制")
                            }
                            actionPill("导出") {
                                if let json = store.exportActiveSchemeJSON() {
                                    UIPasteboard.general.string = json
                                    showFeedback("已复制 JSON")
                                }
                            }
                            actionPill("导入JSON") {
                                guard let raw = UIPasteboard.general.string?.trimmingCharacters(in: .whitespacesAndNewlines),
                                      !raw.isEmpty else {
                                    showFeedback("剪贴板为空")
                                    return
                                }
                                if raw.lowercased().hasPrefix("http://") || raw.lowercased().hasPrefix("https://") {
                                    startUrlImport(raw)
                                } else if store.importSchemeJSON(raw) {
                                    showFeedback("已导入")
                                } else {
                                    showFeedback("JSON 无效")
                                }
                            }
                            actionPill(isDownloadingUrl ? "导入中" : "URL导入") {
                                if let clip = UIPasteboard.general.string?.trimmingCharacters(in: .whitespacesAndNewlines),
                                   clip.lowercased().hasPrefix("http://") || clip.lowercased().hasPrefix("https://") {
                                    importUrlText = clip
                                } else {
                                    importUrlText = ""
                                }
                                showingUrlPrompt = true
                            }
                        }
                    }
                    .padding(16)
                }
                .frame(maxHeight: 460)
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
        .alert("新建按键方案", isPresented: $showingNewPrompt) {
            TextField("方案名称", text: $newSchemeName)
            Button("取消", role: .cancel) {}
            Button("创建") {
                store.createScheme(name: newSchemeName)
            }
        }
        .alert("从 URL 导入方案", isPresented: $showingUrlPrompt) {
            TextField("https://...", text: $importUrlText)
                .keyboardType(.URL)
                .autocorrectionDisabled()
            Button("取消", role: .cancel) {}
            Button("导入") {
                startUrlImport(importUrlText)
            }
        }
    }

    private func startUrlImport(_ urlStr: String) {
        guard !isDownloadingUrl else { return }
        isDownloadingUrl = true
        feedbackText = "下载中..."
        store.importSchemeFromURL(urlStr) { result in
            isDownloadingUrl = false
            switch result {
            case .success(let count):
                showFeedback(count > 1 ? "已导入 \(count) 个方案" : "已导入")
            case .failure(let err):
                showFeedback(err.localizedDescription)
            }
        }
    }

    private func actionPill(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 12, weight: .medium))
                .lineLimit(1)
                .minimumScaleFactor(0.82)
                .foregroundColor(palette.primaryText)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 9)
                .background(palette.controlFill)
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .stroke(palette.border, lineWidth: 0.6)
                )
                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
    }

    private func showFeedback(_ text: String) {
        feedbackText = text
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.4) {
            if feedbackText == text {
                feedbackText = nil
            }
        }
    }
}

/// Property inspector sheet for an individual game keymap control.
struct KeymapControlInspectorSheet: View {
    @Environment(\.colorScheme) private var colorScheme
    @State var control: KeymapControl
    let onSave: (KeymapControl) -> Void
    let onDelete: () -> Void
    let onCancel: () -> Void

    @State private var selectedGroupFilter: String = "鼠标"
    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    var body: some View {
        NavigationStack {
            Form {
                Section("基本") {
                    TextField("标签", text: $control.label)
                    if control.type == .toggleGroup {
                        TextField("控制分组 ID", text: $control.targetGroupId)
                            .autocorrectionDisabled()
                    } else {
                        TextField("所属分组 ID", text: $control.groupId)
                            .autocorrectionDisabled()
                    }
                }

                if control.type == .keyButton {
                    Section("主按键") {
                        Picker("分类", selection: $selectedGroupFilter) {
                            ForEach(GameKeyCatalog.groups, id: \.self) { g in
                                Text(g).tag(g)
                            }
                        }
                        .pickerStyle(.segmented)

                        let specs = GameKeyCatalog.all.filter { $0.group == selectedGroupFilter }
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 56), spacing: 6)], spacing: 6) {
                            ForEach(specs) { spec in
                                let selected = control.bindingId == spec.id
                                Button {
                                    let oldLabel = GameKeyCatalog.spec(for: control.bindingId)?.label
                                    control.bindingId = spec.id
                                    if control.label.isEmpty || control.label == oldLabel {
                                        control.label = spec.label
                                    }
                                } label: {
                                    Text(spec.label)
                                        .font(.system(size: 12, weight: .semibold, design: .monospaced))
                                        .foregroundColor(selected ? palette.accentForeground : palette.primaryText)
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 8)
                                        .background(selected ? palette.accentFill : palette.controlFill)
                                        .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.vertical, 4)

                        Toggle("按住拖视角", isOn: $control.holdToAim)
                            .tint(palette.toggleTint)
                        Toggle("点击锁定开关", isOn: $control.toggleMode)
                            .tint(palette.toggleTint)
                    }
                }

                if control.type == .joystick {
                    Section("外圈冲刺键") {
                        Picker("冲刺键", selection: Binding(
                            get: { control.sprintBindingId ?? "" },
                            set: { control.sprintBindingId = $0.isEmpty ? nil : $0 }
                        )) {
                            Text("无").tag("")
                            Text("SHIFT").tag("shift")
                            Text("CTRL").tag("ctrl")
                            Text("SPACE").tag("space")
                            Text("ALT").tag("alt")
                        }
                    }
                }

                if control.type == .cameraPad || (control.type == .keyButton && control.holdToAim) {
                    Section("视角灵敏度") {
                        HStack {
                            Text(String(format: "%.1fx", control.sensitivity))
                                .font(.system(size: 13, design: .monospaced))
                            Slider(value: $control.sensitivity, in: 0.4...6.0, step: 0.1)
                                .tint(palette.accentFill)
                        }
                    }
                }

                Section("尺寸与透明度") {
                    if control.type == .cameraPad {
                        HStack {
                            Text("宽 \(Int(control.widthRatio * 100))%")
                            Slider(value: $control.widthRatio, in: 0.15...0.95, step: 0.02)
                                .tint(palette.accentFill)
                        }
                        HStack {
                            Text("高 \(Int(control.heightRatio * 100))%")
                            Slider(value: $control.heightRatio, in: 0.20...0.95, step: 0.02)
                                .tint(palette.accentFill)
                        }
                    } else {
                        HStack {
                            Text("尺寸 \(Int(control.size))")
                            Slider(value: $control.size, in: 38...180, step: 2)
                                .tint(palette.accentFill)
                        }
                    }
                    HStack {
                        Text("透明度 \(Int(control.opacity * 100))%")
                        Slider(value: $control.opacity, in: 0.10...1.0, step: 0.05)
                            .tint(palette.accentFill)
                    }
                }

                Section {
                    Button("删除控件", role: .destructive, action: onDelete)
                }
            }
            .tint(palette.primaryText)
            .navigationTitle(control.type.displayName)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存") { onSave(control) }
                        .fontWeight(.semibold)
                }
            }
        }
        .onAppear {
            if let spec = GameKeyCatalog.spec(for: control.bindingId) {
                selectedGroupFilter = spec.group
            }
        }
    }
}
