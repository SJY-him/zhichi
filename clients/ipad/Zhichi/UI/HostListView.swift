import SwiftUI

struct HostListView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var store: HostStore
    let onConnect: (HostProfile, Bool) -> Void

    @State private var editingHost: HostProfile?

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    private let columns = [
        GridItem(.adaptive(minimum: 290, maximum: 380), spacing: 18)
    ]

    var body: some View {
        ZStack {
            LinearGradient(
                colors: [palette.canvasTop, palette.canvasBottom],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            .ignoresSafeArea()

            VStack(spacing: 0) {
                header
                Rectangle()
                    .fill(palette.divider)
                    .frame(height: 0.6)

                if store.hosts.isEmpty {
                    emptyState
                } else {
                    ScrollView(showsIndicators: false) {
                        LazyVGrid(columns: columns, spacing: 18) {
                            ForEach(store.hosts) { host in
                                hostCard(host)
                            }
                        }
                        .frame(maxWidth: 1120)
                        .padding(.horizontal, 24)
                        .padding(.vertical, 24)
                        .frame(maxWidth: .infinity)
                    }
                }
            }
        }
        .sheet(item: $editingHost) { host in
            HostEditorSheet(
                initial: host,
                onSave: { profile in
                    store.upsert(profile)
                    editingHost = nil
                },
                onCancel: { editingHost = nil }
            )
        }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image("Logo")
                .resizable()
                .aspectRatio(contentMode: .fill)
                .frame(width: 34, height: 34)
                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .stroke(palette.border, lineWidth: 0.7)
                )
                .shadow(color: palette.shadowColor, radius: 6, y: 2)

            Text("咫尺")
                .font(.system(size: 23, weight: .semibold, design: .rounded))
                .foregroundColor(palette.primaryText)

            Spacer()

            Button {
                editingHost = HostProfile(name: "", host: "", secret: "")
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "plus")
                        .font(.system(size: 13, weight: .semibold))
                    Text("添加主机")
                        .font(.system(size: 13.5, weight: .semibold))
                }
                .foregroundColor(palette.accentForeground)
                .padding(.horizontal, 16)
                .padding(.vertical, 9)
                .background(palette.accentFill)
                .clipShape(Capsule())
                .shadow(color: palette.shadowColor, radius: 8, y: 3)
            }
        }
        .frame(maxWidth: 1120)
        .padding(.horizontal, 24)
        .padding(.vertical, 16)
        .frame(maxWidth: .infinity)
        .background(.ultraThinMaterial)
        .background(palette.overlayTint.opacity(0.6))
    }

    private var emptyState: some View {
        VStack(spacing: 18) {
            Spacer()
            ZStack {
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .fill(palette.cardSurface)
                    .frame(width: 72, height: 72)
                    .overlay(
                        RoundedRectangle(cornerRadius: 22, style: .continuous)
                            .stroke(palette.border, lineWidth: 0.7)
                    )
                    .shadow(color: palette.shadowColor, radius: 14, y: 5)
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 28, weight: .light))
                    .foregroundColor(palette.secondaryText)
            }

            Button {
                editingHost = HostProfile(name: "", host: "", secret: "")
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "plus")
                        .font(.system(size: 13, weight: .semibold))
                    Text("添加主机")
                        .font(.system(size: 14, weight: .semibold))
                }
                .foregroundColor(palette.accentForeground)
                .padding(.horizontal, 20)
                .padding(.vertical, 11)
                .background(palette.accentFill)
                .clipShape(Capsule())
            }
            Spacer()
        }
    }

    private func hostCard(_ host: HostProfile) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 12) {
                ZStack {
                    RoundedRectangle(cornerRadius: 11, style: .continuous)
                        .fill(palette.controlFill)
                        .frame(width: 40, height: 40)
                        .overlay(
                            RoundedRectangle(cornerRadius: 11, style: .continuous)
                                .stroke(palette.border, lineWidth: 0.6)
                        )
                    Image(systemName: host.useIPadDisplay ? "ipad.landscape" : "desktopcomputer")
                        .font(.system(size: 17, weight: .medium))
                        .foregroundColor(palette.primaryText)
                }

                VStack(alignment: .leading, spacing: 3) {
                    Text(host.name.isEmpty ? host.host : host.name)
                        .font(.system(size: 16.5, weight: .semibold))
                        .foregroundColor(palette.primaryText)
                        .lineLimit(1)

                    Text(verbatim: "\(host.host):\(host.port)")
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundColor(palette.secondaryText)
                        .lineLimit(1)
                }

                Spacer(minLength: 4)

                Menu {
                    Button {
                        onConnect(host, true)
                    } label: {
                        Label("连接单窗口", systemImage: "macwindow")
                    }
                    Button {
                        editingHost = host
                    } label: {
                        Label("编辑", systemImage: "pencil")
                    }
                    Button(role: .destructive) {
                        store.delete(host.id)
                    } label: {
                        Label("删除", systemImage: "trash")
                    }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 14, weight: .medium))
                        .foregroundColor(palette.secondaryText)
                        .frame(width: 32, height: 32)
                        .background(palette.controlFill.opacity(0.65))
                        .clipShape(Circle())
                }
            }

            // Compact spec badges
            HStack(spacing: 6) {
                specPill(host.effectiveCodec.label)
                specPill("\(host.streamFps) FPS")
                specPill("\(host.bitrateMbps)M")
                specPill(host.preferTcpVideo ? "TCP" : "UDP")
                Spacer()
            }

            Button {
                onConnect(host, false)
            } label: {
                HStack(spacing: 6) {
                    Spacer()
                    Text("连接")
                        .font(.system(size: 14, weight: .semibold))
                    Image(systemName: "arrow.right")
                        .font(.system(size: 12.5, weight: .semibold))
                    Spacer()
                }
                .foregroundColor(palette.accentForeground)
                .frame(height: 40)
                .background(palette.accentFill)
                .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
            }
        }
        .padding(18)
        .background(.ultraThinMaterial)
        .background(palette.cardSurface)
        .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .stroke(palette.border, lineWidth: 0.75)
        )
        .shadow(color: palette.shadowColor, radius: 14, y: 5)
    }

    private func specPill(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 11, weight: .medium, design: .monospaced))
            .foregroundColor(palette.secondaryText)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(palette.controlFill)
            .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
    }
}

private struct HostEditorSheet: View {
    @Environment(\.colorScheme) private var colorScheme
    @State private var profile: HostProfile
    @State private var portText: String
    let onSave: (HostProfile) -> Void
    let onCancel: () -> Void

    private var palette: ZhichiPalette { ZhichiPalette(colorScheme) }

    private var validPort: UInt16? {
        guard let port = UInt16(portText.trimmingCharacters(in: .whitespacesAndNewlines)),
              port > 0 else { return nil }
        return port
    }

    init(initial: HostProfile, onSave: @escaping (HostProfile) -> Void, onCancel: @escaping () -> Void) {
        _profile = State(initialValue: initial)
        _portText = State(initialValue: String(initial.port))
        self.onSave = onSave
        self.onCancel = onCancel
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("名称", text: $profile.name)
                    TextField("地址", text: $profile.host)
                        .keyboardType(.asciiCapable)
                        .autocorrectionDisabled()
                    TextField("端口", text: $portText)
                        .keyboardType(.numberPad)
                    SecureField("口令", text: $profile.secret)
                }

                Section {
                    Toggle("iPad 独立扩展屏", isOn: $profile.useIPadDisplay)
                    Picker("编码", selection: $profile.preferCodec) {
                        ForEach(ZhichiProto.VideoCodec.allCases) { codec in
                            Text(codec.label).tag(codec)
                        }
                    }
                    if profile.useIPadDisplay {
                        Stepper("帧率 \(profile.displayFps) FPS", value: $profile.displayFps,
                                in: 30...HostProfile.displayRefreshRate, step: 30)
                    } else {
                        Stepper("帧率 \(profile.targetFps) FPS", value: $profile.targetFps, in: 30...120, step: 15)
                    }
                    Stepper("码率 \(profile.bitrateMbps) Mbps", value: $profile.bitrateMbps, in: 4...100, step: 2)
                }
            }
            .tint(palette.primaryText)
            .navigationTitle("主机")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存") {
                        guard let port = validPort else { return }
                        var copy = profile
                        copy.host = profile.host.trimmingCharacters(in: .whitespacesAndNewlines)
                        copy.port = port
                        copy.prefer444 = copy.preferCodec.is444
                        onSave(copy)
                    }
                    .fontWeight(.semibold)
                    .disabled(validPort == nil || profile.host.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
        }
    }
}
