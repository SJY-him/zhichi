import SwiftUI

struct HostListView: View {
    @ObservedObject var store: HostStore
    let onConnect: (HostProfile) -> Void

    @State private var editingHost: HostProfile?
    @State private var showingEditor = false

    private let columns = [
        GridItem(.adaptive(minimum: 260, maximum: 360), spacing: 14)
    ]

    var body: some View {
        ZStack {
            Color(white: 0.06).ignoresSafeArea()

            VStack(spacing: 0) {
                header
                Divider().background(Color.white.opacity(0.12))

                ScrollView {
                    LazyVGrid(columns: columns, spacing: 14) {
                        ForEach(store.hosts) { host in
                            hostCard(host)
                        }
                    }
                    .padding(20)
                }
            }
        }
        .preferredColorScheme(.dark)
        .sheet(isPresented: $showingEditor) {
            HostEditorSheet(
                initial: editingHost ?? HostProfile(name: "", host: "", port: 21980, secret: ""),
                onSave: { profile in
                    store.upsert(profile)
                    showingEditor = false
                },
                onCancel: { showingEditor = false }
            )
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Image("Logo")
                .resizable()
                .aspectRatio(contentMode: .fill)
                .frame(width: 28, height: 28)
                .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .stroke(Color.white.opacity(0.18), lineWidth: 0.5)
                )

            Text("咫尺")
                .font(.system(size: 22, weight: .semibold))
                .foregroundColor(.white)

            Spacer()

            Button {
                editingHost = nil
                showingEditor = true
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "plus")
                        .font(.system(size: 13, weight: .semibold))
                    Text("添加主机")
                        .font(.system(size: 13, weight: .medium))
                }
                .foregroundColor(.black)
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(Color.white)
                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 14)
    }

    private func hostCard(_ host: HostProfile) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 18, weight: .medium))
                    .foregroundColor(.white)
                Text(host.name.isEmpty ? host.host : host.name)
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundColor(.white)
                    .lineLimit(1)
                Spacer()
                Menu {
                    Button {
                        editingHost = host
                        showingEditor = true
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
                        .foregroundColor(.white.opacity(0.65))
                        .frame(width: 28, height: 28)
                }
            }

            HStack(spacing: 8) {
                Text("\(host.host):\(host.port)")
                    .font(.system(size: 13, design: .monospaced))
                    .foregroundColor(.white.opacity(0.65))
                Spacer()
                Text("\(host.preferCodec.label) · \(host.targetFps)fps")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundColor(.white.opacity(0.5))
            }

            Button {
                onConnect(host)
            } label: {
                HStack {
                    Spacer()
                    Text("连接")
                        .font(.system(size: 13.5, weight: .semibold))
                    Spacer()
                }
                .foregroundColor(.black)
                .padding(.vertical, 9)
                .background(Color.white)
                .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            }
        }
        .padding(16)
        .background(Color(white: 0.12))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(Color.white.opacity(0.14), lineWidth: 0.7)
        )
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
    }
}

private struct HostEditorSheet: View {
    @State var profile: HostProfile
    @State private var portText: String
    let onSave: (HostProfile) -> Void
    let onCancel: () -> Void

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
                    TextField("EasyTier / 局域网 IP", text: $profile.host)
                        .keyboardType(.asciiCapable)
                        .autocorrectionDisabled()
                    TextField("端口", text: $portText)
                        .keyboardType(.numberPad)
                    SecureField("口令", text: $profile.secret)
                }

                Section {
                    Picker("编码", selection: $profile.preferCodec) {
                        ForEach(ZhichiProto.VideoCodec.allCases) { codec in
                            Text(codec.label).tag(codec)
                        }
                    }
                    Stepper("帧率 \(profile.targetFps) fps", value: $profile.targetFps, in: 30...120, step: 15)
                    Stepper("码率 \(profile.bitrateMbps) Mbps", value: $profile.bitrateMbps, in: 4...60, step: 2)
                }
            }
            .navigationTitle("主机")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消", action: onCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存") {
                        var copy = profile
                        copy.host = profile.host.trimmingCharacters(in: .whitespacesAndNewlines)
                        copy.port = UInt16(portText.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 21980
                        onSave(copy)
                    }
                    .disabled(profile.host.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
        }
        .preferredColorScheme(.dark)
    }
}
