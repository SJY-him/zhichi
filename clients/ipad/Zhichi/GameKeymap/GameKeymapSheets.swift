import SwiftUI
import UIKit

/// Minimalist monochrome frosted-glass scheme switcher & actions modal.
/// All buttons use explicit high-contrast dark styling (zero light-on-light bugs).
struct GameKeymapMenuOverlay: View {
    @ObservedObject var store: GameKeymapStore
    @Binding var isPresented: Bool

    @State private var showingNewPrompt = false
    @State private var newSchemeName = ""
    @State private var feedbackText: String?

    var body: some View {
        ZStack {
            Color.black.opacity(0.45)
                .ignoresSafeArea()
                .onTapGesture { isPresented = false }

            VStack(spacing: 0) {
                // Header
                HStack {
                    Text("按键方案")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundColor(.white)
                    if let feedbackText {
                        Text(feedbackText)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundColor(.black)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Color.white)
                            .clipShape(Capsule())
                    }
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

                Divider().background(Color.white.opacity(0.12))

                ScrollView(showsIndicators: false) {
                    VStack(spacing: 12) {
                        // Master toggle
                        Toggle(isOn: $store.enabled) {
                            Text("启用按键映射")
                                .font(.system(size: 14, weight: .medium))
                                .foregroundColor(.white)
                        }
                        .tint(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 11)
                        .background(Color(white: 0.15))
                        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))

                        // Scheme list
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
                                                .foregroundColor(active ? .white : .white.opacity(0.4))
                                            Text(scheme.name)
                                                .font(.system(size: 14, weight: active ? .semibold : .regular))
                                                .foregroundColor(.white)
                                                .lineLimit(1)
                                            Spacer()
                                            Text("\(scheme.controls.count)")
                                                .font(.system(size: 12, design: .monospaced))
                                                .foregroundColor(.white.opacity(0.45))
                                        }
                                        .contentShape(Rectangle())
                                    }

                                    if store.schemes.count > 1 {
                                        Button {
                                            store.deleteScheme(scheme.id)
                                        } label: {
                                            Image(systemName: "trash")
                                                .font(.system(size: 13))
                                                .foregroundColor(.white.opacity(0.45))
                                                .frame(width: 32, height: 32)
                                        }
                                    }
                                }
                                .padding(.horizontal, 14)
                                .padding(.vertical, 10)

                                if idx < store.schemes.count - 1 {
                                    Divider().background(Color.white.opacity(0.08))
                                }
                            }
                        }
                        .background(Color(white: 0.15))
                        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))

                        // Primary actions (explicit dark high-contrast buttons)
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
                                .foregroundColor(.white)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 11)
                                .background(Color(red: 0.17, green: 0.17, blue: 0.19))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                                        .stroke(Color.white.opacity(0.22), lineWidth: 0.8)
                                )
                                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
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
                                .foregroundColor(.black)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 11)
                                .background(Color.white)
                                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                            }
                        }

                        // Secondary utility row: Duplicate, Export JSON, Import JSON
                        HStack(spacing: 8) {
                            darkActionPill("复制") {
                                store.duplicateActiveScheme()
                                showFeedback("已复制")
                            }
                            darkActionPill("导出 JSON") {
                                if let json = store.exportActiveSchemeJSON() {
                                    UIPasteboard.general.string = json
                                    showFeedback("已复制 JSON")
                                }
                            }
                            darkActionPill("导入 JSON") {
                                if let raw = UIPasteboard.general.string, store.importSchemeJSON(raw) {
                                    showFeedback("已导入")
                                } else {
                                    showFeedback("剪贴板无效")
                                }
                            }
                        }
                    }
                    .padding(16)
                }
                .frame(maxHeight: 460)
            }
            .frame(maxWidth: 420)
            .background(.ultraThinMaterial)
            .background(Color(white: 0.09).opacity(0.84))
            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .stroke(Color.white.opacity(0.20), lineWidth: 0.75)
            )
            .padding(20)
        }
        .preferredColorScheme(.dark)
        .alert("新建按键方案", isPresented: $showingNewPrompt) {
            TextField("方案名称", text: $newSchemeName)
            Button("取消", role: .cancel) {}
            Button("创建") {
                store.createScheme(name: newSchemeName)
            }
        }
    }

    private func darkActionPill(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundColor(.white.opacity(0.9))
                .frame(maxWidth: .infinity)
                .padding(.vertical, 9)
                .background(Color(white: 0.16))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .stroke(Color.white.opacity(0.14), lineWidth: 0.6)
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
    @State var control: KeymapControl
    let onSave: (KeymapControl) -> Void
    let onDelete: () -> Void
    let onCancel: () -> Void

    @State private var selectedGroupFilter: String = "鼠标"

    var body: some View {
        NavigationStack {
            Form {
                Section("基本") {
                    TextField("标签", text: $control.label)
                    if control.type == .toggleGroup {
                        TextField("控制分组 ID（留空=全部）", text: $control.targetGroupId)
                            .autocorrectionDisabled()
                    } else {
                        TextField("所属分组 ID（可选）", text: $control.groupId)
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
                                        .foregroundColor(selected ? .black : .white)
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 8)
                                        .background(selected ? Color.white : Color(white: 0.2))
                                        .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.vertical, 4)

                        Toggle("按住拖视角 (Hold-to-Aim)", isOn: $control.holdToAim)
                        Toggle("点击锁定开关 (Toggle)", isOn: $control.toggleMode)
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
                        }
                    }
                }

                Section("尺寸与透明度") {
                    if control.type == .cameraPad {
                        HStack {
                            Text("宽 \(Int(control.widthRatio * 100))%")
                            Slider(value: $control.widthRatio, in: 0.15...0.95, step: 0.02)
                        }
                        HStack {
                            Text("高 \(Int(control.heightRatio * 100))%")
                            Slider(value: $control.heightRatio, in: 0.20...0.95, step: 0.02)
                        }
                    } else {
                        HStack {
                            Text("尺寸 \(Int(control.size))")
                            Slider(value: $control.size, in: 38...180, step: 2)
                        }
                    }
                    HStack {
                        Text("透明度 \(Int(control.opacity * 100))%")
                        Slider(value: $control.opacity, in: 0.10...1.0, step: 0.05)
                    }
                }

                Section {
                    Button("删除控件", role: .destructive, action: onDelete)
                }
            }
            .navigationTitle(control.type.displayName)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存") { onSave(control) }
                }
            }
        }
        .preferredColorScheme(.dark)
        .onAppear {
            if let spec = GameKeyCatalog.spec(for: control.bindingId) {
                selectedGroupFilter = spec.group
            }
        }
    }
}
