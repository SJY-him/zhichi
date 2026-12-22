import AVFoundation
import Combine
import CryptoKit
import CoreVideo
import Foundation
import Network
import UIKit

/// Manages a live Zhichi remote session over EasyTier / LAN direct IP:
/// - TCP (`noDelay = true`) control & input channel with HMAC-SHA256 auth
/// - UDP zero-head-of-line video channel (with automatic TCP fallback)
final class ZhichiSession: ObservableObject {
    enum ConnectionState: Equatable {
        case disconnected
        case connecting
        case authenticating
        case choosingWindow([String])
        case connected
        case failed(String)
    }

    @Published private(set) var state: ConnectionState = .disconnected
    @Published private(set) var statusDetail: String = ""
    @Published private(set) var hasReceivedFrame: Bool = false
    @Published private(set) var remoteSize: CGSize = CGSize(width: 2560, height: 1600)
    @Published private(set) var activeCodec: ZhichiProto.VideoCodec = .h265
    @Published private(set) var is444Active: Bool = false
    @Published private(set) var useTcpVideo: Bool = false
    @Published private(set) var rttMs: Int = 0
    @Published private(set) var fps: Int = 0
    @Published private(set) var cursorVisible: Bool = true
    @Published private(set) var cursorPosition: CGPoint = .zero
    @Published private(set) var hostOs: ZhichiProto.HostOs = .windows
    @Published private(set) var privacyModeEnabled: Bool = false
    @Published private(set) var connectedGamepadCount: Int = 0
    private let gamepadManager = GamepadManager()
    @Published private(set) var micEnabled: Bool = false
    @Published private(set) var micStatusNotice: String? = nil
    @Published private(set) var cameraEnabled: Bool = false
    @Published private(set) var cameraBackFacing: Bool = false
    @Published private(set) var cameraStatusNotice: String? = nil
    @Published private(set) var sharedFiles: [SharedFileEntry] = []
    @Published private(set) var isLoadingSharedFiles = false
    @Published private(set) var activeTransfer: FileTransferProgress?
    @Published private(set) var fileTransferNotice: String?
    @Published var downloadedFileURL: URL?

    private let uploadQueue = DispatchQueue(label: "com.zhichi.upload", qos: .utility)
    private var transfer: FileTransfer?
    private var savedDownload: TemporaryTransferFile?
    private var listRequestedAt: Date?
    private(set) var pickerGeneration = UUID()

    let decoder = VideoDecoder()
    let audioPlayer = ZhichiAudioPlayer()
    private let micCapture: ZhichiMicCapture
    // Only the network queue owns requests, acknowledgements and TCP backpressure.
    private var micGeneration: UInt64 = 0
    private var micRequested = false
    private var micReplies: [UInt64] = []
    private var micInFlight = 0

    private let cameraCapture = CameraCapture()
    private var cameraSupported = false
    private var cameraGeneration: UInt64 = 0
    private var cameraReplies: [(generation: UInt64, facing: UInt8)] = []
    private var cameraRequested = false
    private var cameraAuthorized = false
    private var cameraSent = false
    private var cameraRunning = false
    private var cameraForeground = true
    private var cameraFacing: UInt8 = 0
    private var cameraInFlight = 0
    private var cameraWaitingForIDR = false
    private var cameraNeedsIDR = false
    private var cameraObservers: [NSObjectProtocol] = []

    var onTextCaretRect: ((CGRect?) -> Void)?
    private var desiredAudioEnabled: Bool = true
    private var autoClipboardSync: Bool = true
    private var lastPasteboardChangeCount: Int = UIPasteboard.general.changeCount
    private var lastClipboardHash: SHA256.Digest?
    private var writingPasteboard = false
    private var clipboardGeneration: UInt64 = 0
    private let clipboardQueue = DispatchQueue(label: "com.zhichi.clipboard", qos: .utility)
    private var clipboardObservers: [NSObjectProtocol] = []

    private let queue = DispatchQueue(label: "com.zhichi.session.net", qos: .userInteractive)
    private var connectionGen: UInt64 = 0
    private var tcpConn: NWConnection?
    private var udpConn: NWConnection?
    private var readBuffer = Data()
    private var sessionToken: UInt64 = 0
    private var serverUdpPort: UInt16 = 21981
    private var hostProfile: HostProfile?
    private var displayRequest: ZhichiProto.DisplayRequest?
    private var windowOnly = false
    private var windowChoiceCount: Int?
    private let udpAssembler = UdpVideoAssembler()

    private var pingTimer: DispatchSourceTimer?
    private var fpsTimer: DispatchSourceTimer?
    private var firstFrameWatchdog: DispatchWorkItem?
    private var tcpFallbackWatchdog: DispatchWorkItem?
    private var framesThisSecond: Int = 0
    private var totalFramesReceived: Int = 0
    private var udpFramesReceived: Int = 0
    private var lastFrameReceivedAt: Date = .distantPast
    private var lastDecodedFrameAt: Date = .distantPast
    private var lastPongAt: Date = .distantPast
    private var negotiatedCodec: ZhichiProto.VideoCodec = .h265
    private var renderedOnce: Bool = false
    private let renderFlagLock = NSLock()
    private var lastKeyframeRequestAt: Date = .distantPast

    init() {
        micCapture = ZhichiMicCapture(player: audioPlayer)
        gamepadManager.$connectedCount.removeDuplicates().assign(to: &$connectedGamepadCount)
        decoder.onDecodeError = { [weak self] _ in
            self?.requestKeyFrame()
        }
        decoder.onUnsupported444 = { [weak self] in
            self?.setChroma444(false)
        }
        observeClipboardNotifications()
        let center = NotificationCenter.default
        cameraObservers = [
            center.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
                self?.cameraCapture.stop()
                self?.queue.async { [weak self] in
                    guard let self else { return }
                    self.cameraForeground = false
                    // The system camera permission prompt can itself resign active.
                    if self.cameraSent { self.disableCamera() }
                }
            },
            center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
                self?.queue.async { [weak self] in
                    if self?.cameraRequested == true { self?.disableCamera() }
                }
            },
            center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
                self?.queue.async { [weak self] in
                    self?.cameraForeground = true
                    self?.enableAuthorizedCamera()
                }
            }
        ]
    }

    deinit {
        cameraCapture.stop()
        for observer in cameraObservers { NotificationCenter.default.removeObserver(observer) }
        micCapture.stop()
        for obs in clipboardObservers {
            NotificationCenter.default.removeObserver(obs)
        }
    }

    private func observeClipboardNotifications() {
        let nc = NotificationCenter.default
        clipboardObservers.append(
            nc.addObserver(forName: UIPasteboard.changedNotification, object: nil, queue: .main) { [weak self] _ in
                self?.syncLocalClipboardIfChanged()
            }
        )
        clipboardObservers.append(
            nc.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
                self?.syncLocalClipboardIfChanged()
                self?.handleAppDidBecomeActive()
            }
        )
    }

    private var effectiveTcpVideo: Bool {
        (hostProfile?.preferTcpVideo ?? false) || serverUdpPort == 0
    }

    private func handleAppDidBecomeActive() {
        queue.async { [weak self] in
            guard let self, self.tcpConn != nil, self.sessionToken != 0 else { return }
            if !self.effectiveTcpVideo {
                let bindPkt = ZhichiProto.makeUdpBindPacket(sessionToken: self.sessionToken)
                self.udpConn?.send(content: bindPkt, completion: .contentProcessed { _ in })
            }
            self.requestKeyFrame(force: true)
        }
    }

    private static func clipboardBytes(_ image: UIImage) -> Data? {
        let png = image.pngData()
        if let png, !png.isEmpty, png.count <= 6 * 1024 * 1024 { return png }
        guard let data = image.jpegData(compressionQuality: 0.86) ?? png,
              !data.isEmpty, data.count <= 12 * 1024 * 1024 else { return nil }
        return data
    }

    private func sendClipboard(_ message: ControlMessage, bytes: Data, manual: Bool) -> Bool {
        let hash = SHA256.hash(data: bytes)
        guard manual || hash != lastClipboardHash else { return false }
        lastClipboardHash = hash
        send(message)
        return true
    }

    @discardableResult
    func sendCurrentClipboard() -> Bool {
        guard state == .connected else { return false }
        let pb = UIPasteboard.general
        lastPasteboardChangeCount = pb.changeCount
        clipboardGeneration &+= 1
        if pb.hasImages, let image = pb.image, let data = Self.clipboardBytes(image) {
            return sendClipboard(.clipboardImage(data), bytes: data, manual: true)
        }
        guard let text = pb.string, !text.isEmpty, text.utf8.count <= 256 * 1024 else { return false }
        return sendClipboard(.clipboardText(text), bytes: Data(text.utf8), manual: true)
    }

    private func syncLocalClipboardIfChanged() {
        guard state == .connected, autoClipboardSync, !writingPasteboard else { return }
        let pb = UIPasteboard.general
        let count = pb.changeCount
        guard count != lastPasteboardChangeCount else { return }
        lastPasteboardChangeCount = count
        clipboardGeneration &+= 1
        let generation = clipboardGeneration
        if pb.hasImages, let image = pb.image {
            clipboardQueue.async {
                let data = Self.clipboardBytes(image)
                DispatchQueue.main.async {
                    guard self.clipboardGeneration == generation, self.autoClipboardSync,
                          self.state == .connected, UIPasteboard.general.changeCount == count else { return }
                    if let data {
                        _ = self.sendClipboard(.clipboardImage(data), bytes: data, manual: false)
                    } else {
                        self.syncClipboardString()
                    }
                }
            }
        } else {
            syncClipboardString()
        }
    }

    private func syncClipboardString() {
        guard let text = UIPasteboard.general.string, !text.isEmpty, text.utf8.count <= 256 * 1024 else {
            lastClipboardHash = nil
            return
        }
        _ = sendClipboard(.clipboardText(text), bytes: Data(text.utf8), manual: false)
    }

    private func receiveClipboard(_ bytes: Data, text: String? = nil) {
        guard sessionToken != 0 else { return }
        let hash = SHA256.hash(data: bytes)
        DispatchQueue.main.async {
            guard self.state == .connected, self.autoClipboardSync, self.lastClipboardHash != hash else { return }
            let pb = UIPasteboard.general
            self.writingPasteboard = true
            defer { self.writingPasteboard = false }
            if let text {
                pb.string = text
            } else if let image = UIImage(data: bytes) {
                pb.image = image
            } else {
                return
            }
            self.clipboardGeneration &+= 1
            self.lastClipboardHash = hash
            self.lastPasteboardChangeCount = pb.changeCount
        }
    }

    func setAutoClipboardSync(_ enabled: Bool) {
        DispatchQueue.main.async {
            self.autoClipboardSync = enabled
            self.clipboardGeneration &+= 1
            self.lastClipboardHash = nil
            self.lastPasteboardChangeCount = UIPasteboard.general.changeCount
        }
    }

    func markFrameRendered() {
        let now = Date()
        renderFlagLock.lock()
        let first = !renderedOnce
        if first { renderedOnce = true }
        lastDecodedFrameAt = now
        renderFlagLock.unlock()
        if first {
            DispatchQueue.main.async {
                self.hasReceivedFrame = true
            }
        }
    }

    private func failConnection(_ message: String) {
        queue.async {
            self.connectionGen &+= 1
            self.cleanupConnections()
            DispatchQueue.main.async { self.state = .failed(message) }
        }
    }

    func connect(to profile: HostProfile, pixels: CGSize, mode: RemoteDisplayMode) {
        let windowOnly = mode == .window
        let display = mode.isVirtualDisplay
            ? ZhichiProto.DisplayRequest(pixels: pixels, primary: mode == .virtualPrimary)
            : nil
        guard !mode.isVirtualDisplay || display != nil else {
            failConnection("分辨率无效，请重新设置")
            return
        }
        let trimmedHost = profile.host.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedHost.isEmpty else {
            failConnection("主机地址为空")
            return
        }
        guard let port = NWEndpoint.Port(rawValue: profile.port) else {
            failConnection("端口无效")
            return
        }

        var cleanProfile = profile
        cleanProfile.host = trimmedHost
        cleanProfile.targetFps = profile.streamFps(for: mode)

        DispatchQueue.main.async {
            self.lastPasteboardChangeCount = UIPasteboard.general.changeCount
            self.lastClipboardHash = nil
        }

        queue.async { [weak self] in
            guard let self else { return }
            self.connectionGen &+= 1
            let gen = self.connectionGen
            self.cleanupConnections()

            self.hostProfile = cleanProfile
            self.displayRequest = display
            self.windowOnly = windowOnly
            self.negotiatedCodec = cleanProfile.effectiveCodec
            self.totalFramesReceived = 0
            self.udpFramesReceived = 0
            self.framesThisSecond = 0
            self.lastFrameReceivedAt = .distantPast
            self.lastPongAt = Date()
            self.lastKeyframeRequestAt = .distantPast
            self.renderFlagLock.lock()
            self.renderedOnce = false
            self.lastDecodedFrameAt = .distantPast
            self.renderFlagLock.unlock()

            DispatchQueue.main.async {
                self.privacyModeEnabled = false
                self.state = .connecting
                self.statusDetail = "\(trimmedHost):\(profile.port)"
                self.hasReceivedFrame = false
                self.useTcpVideo = cleanProfile.preferTcpVideo
                self.fps = 0
                self.rttMs = 0
                self.activeCodec = cleanProfile.effectiveCodec
                self.is444Active = cleanProfile.effectiveCodec.is444
            }

            let tcpOptions = NWProtocolTCP.Options()
            tcpOptions.noDelay = true
            tcpOptions.enableKeepalive = true
            tcpOptions.connectionTimeout = 8
            let params = NWParameters(tls: nil, tcp: tcpOptions)

            let conn = NWConnection(host: NWEndpoint.Host(trimmedHost), port: port, using: params)
            self.tcpConn = conn
            self.readBuffer.removeAll(keepingCapacity: true)

            conn.stateUpdateHandler = { [weak self] newState in
                guard let self, self.connectionGen == gen else { return }
                switch newState {
                case .ready:
                    DispatchQueue.main.async {
                        self.state = .authenticating
                        self.statusDetail = ""
                    }
                    self.startTcpReceiveLoop(gen: gen)
                case .waiting(let err):
                    DispatchQueue.main.async {
                        self.statusDetail = "等待网络 (\(err.localizedDescription))"
                    }
                case .failed(let err):
                    DispatchQueue.main.async {
                        self.state = .failed(err.localizedDescription)
                        self.statusDetail = ""
                    }
                    self.cleanupConnections()
                case .cancelled:
                    DispatchQueue.main.async {
                        if case .failed = self.state { return }
                        self.state = .disconnected
                    }
                default:
                    break
                }
            }
            conn.start(queue: self.queue)
        }
    }

    func configureGamepads(enabled: Bool, rumble: Bool) {
        gamepadManager.rumbleEnabled = rumble
        gamepadManager.enabled = enabled
    }

    func disconnect() {
        gamepadManager.detach()
        queue.async { [weak self] in
            guard let self else { return }
            self.connectionGen &+= 1
            self.cleanupConnections()
            DispatchQueue.main.async {
                self.state = .disconnected
                self.statusDetail = ""
                self.hasReceivedFrame = false
                self.fps = 0
                self.rttMs = 0
                self.privacyModeEnabled = false
            }
        }
    }

    private func cleanupConnections() {
        transfer = nil
        savedDownload = nil
        listRequestedAt = nil
        DispatchQueue.main.async {
            self.gamepadManager.detach()
            self.clipboardGeneration &+= 1
            self.lastClipboardHash = nil
            self.pickerGeneration = UUID()
            self.activeTransfer = nil
            self.fileTransferNotice = nil
            self.downloadedFileURL = nil
            self.isLoadingSharedFiles = false
            self.sharedFiles = []
        }
        resetMic()
        micReplies.removeAll()
        resetCamera()
        cameraReplies.removeAll()
        cameraSupported = false
        firstFrameWatchdog?.cancel()
        firstFrameWatchdog = nil
        tcpFallbackWatchdog?.cancel()
        tcpFallbackWatchdog = nil
        pingTimer?.cancel()
        pingTimer = nil
        fpsTimer?.cancel()
        fpsTimer = nil
        tcpConn?.stateUpdateHandler = nil
        tcpConn?.cancel()
        tcpConn = nil
        udpConn?.stateUpdateHandler = nil
        udpConn?.cancel()
        udpConn = nil
        sessionToken = 0
        windowChoiceCount = nil
        readBuffer.removeAll(keepingCapacity: false)
        udpAssembler.reset()
        decoder.invalidate()
        audioPlayer.stop()
    }

    func send(_ message: ControlMessage, generation: UInt64? = nil) {
        let data = message.encodeFramed()
        queue.async { [weak self] in
            guard let self else { return }
            if let generation, generation != self.connectionGen { return }
            if self.sessionToken == 0 {
                guard case .authResponse = message else { return }
            }
            self.tcpConn?.send(content: data, completion: .contentProcessed { _ in })
        }
    }

    func selectWindow(at index: Int) {
        queue.async { [weak self] in
            guard let self, let count = self.windowChoiceCount, (0..<count).contains(index) else { return }
            self.windowChoiceCount = nil
            DispatchQueue.main.async { self.state = .authenticating }
            let data = ControlMessage.windowSelect(UInt16(index)).encodeFramed()
            self.tcpConn?.send(content: data, completion: .contentProcessed { _ in })
        }
    }

    func requestKeyFrame(force: Bool = false) {
        queue.async { [weak self] in
            guard let self, self.tcpConn != nil else { return }
            let now = Date()
            if !force && now.timeIntervalSince(self.lastKeyframeRequestAt) < 0.5 {
                return
            }
            self.lastKeyframeRequestAt = now
            let fpsVal = UInt8(self.hostProfile?.targetFps ?? 60)
            let brVal = UInt32(self.hostProfile?.bitrateMbps ?? 20) * 1000
            let data = ControlMessage.videoControl(
                action: .requestKeyFrame,
                codec: self.negotiatedCodec,
                fps: fpsVal,
                bitrateKbps: brVal
            ).encodeFramed()
            self.tcpConn?.send(content: data, completion: .contentProcessed { _ in })
        }
    }

    func updateVideoConfig(fps: Int, bitrateMbps: Int) {
        let clampedBr = UInt32(max(2, min(100, bitrateMbps))) * 1000
        queue.async { [weak self] in
            guard let self else { return }
            let cap = self.displayRequest == nil ? 120 : HostProfile.displayRefreshRate
            let clampedFps = UInt8(max(15, min(cap, fps)))
            self.hostProfile?.targetFps = Int(clampedFps)
            self.hostProfile?.bitrateMbps = Int(clampedBr / 1000)
            let codec = self.negotiatedCodec
            let data = ControlMessage.videoControl(
                action: .updateConfig,
                codec: codec,
                fps: clampedFps,
                bitrateKbps: clampedBr
            ).encodeFramed()
            self.tcpConn?.send(content: data, completion: .contentProcessed { _ in })
        }
    }

    func setChroma444(_ enabled: Bool) {
        queue.async { [weak self] in
            guard let self else { return }
            let targetCodec: ZhichiProto.VideoCodec = enabled ? .h265_444 : .h265
            self.hostProfile?.prefer444 = enabled
            self.hostProfile?.preferCodec = targetCodec
            self.negotiatedCodec = targetCodec
            let fpsVal = UInt8(max(15, min(120, self.hostProfile?.targetFps ?? 60)))
            let brVal = UInt32(max(2, min(100, self.hostProfile?.bitrateMbps ?? 20))) * 1000
            DispatchQueue.main.async {
                self.activeCodec = targetCodec
                self.is444Active = enabled
            }
            let data = ControlMessage.videoControl(
                action: .updateConfig,
                codec: targetCodec,
                fps: fpsVal,
                bitrateKbps: brVal
            ).encodeFramed()
            self.tcpConn?.send(content: data, completion: .contentProcessed { _ in })
        }
    }

    func setTcpVideoMode(_ enabled: Bool) {
        let shouldStartUdp = !enabled
        queue.async { [weak self] in
            guard let self else { return }
            if !enabled && self.serverUdpPort == 0 {
                DispatchQueue.main.async { self.useTcpVideo = true }
                return
            }
            self.hostProfile?.preferTcpVideo = enabled
            let gen = self.connectionGen
            let token = self.sessionToken
            if shouldStartUdp && self.udpConn == nil && token != 0 {
                self.startUdpMediaChannel(serverUdpPort: self.serverUdpPort, token: token, gen: gen)
            }
        }
        DispatchQueue.main.async { self.useTcpVideo = enabled }
        let action: ZhichiProto.VideoControlAction = enabled ? .setTransportTcp : .setTransportUdp
        send(.videoControl(action: action, codec: activeCodec, fps: 0, bitrateKbps: 0))
    }

    func queryTextCaret() {
        guard hostOs == .windows else { return }
        send(.queryTextCaret)
    }

    func sendClipboardText(_ text: String) {
        guard !text.isEmpty, text.utf8.count <= 256 * 1024 else { return }
        DispatchQueue.main.async {
            self.clipboardGeneration &+= 1
            self.lastPasteboardChangeCount = UIPasteboard.general.changeCount
            _ = self.sendClipboard(.clipboardText(text), bytes: Data(text.utf8), manual: true)
        }
    }

    // File requests and completions are serialized with the TCP connection.
    private func sendTransferMessage(_ message: ControlMessage) {
        guard sessionToken != 0 else { return }
        tcpConn?.send(content: message.encodeFramed(), completion: .contentProcessed { _ in })
    }

    func refreshSharedFiles() {
        queue.async {
            guard self.sessionToken != 0, self.listRequestedAt == nil else { return }
            self.listRequestedAt = Date()
            DispatchQueue.main.async { self.isLoadingSharedFiles = true }
            self.sendTransferMessage(.fileListRequest)
        }
    }

    private func updateProgress(_ transfer: FileTransfer, force: Bool = false) {
        let now = Date()
        transfer.lastActivity = now
        guard force || now.timeIntervalSince(transfer.lastProgress) >= 0.1 else { return }
        transfer.lastProgress = now
        let progress = transfer.progress
        DispatchQueue.main.async {
            self.activeTransfer = progress
            self.fileTransferNotice = nil
        }
    }

    private func finishTransfer(_ notice: String) {
        transfer = nil
        DispatchQueue.main.async {
            self.activeTransfer = nil
            self.fileTransferNotice = notice
        }
    }

    private func abortTransfer(_ notice: String) {
        guard let current = transfer else { return }
        sendTransferMessage(.fileCancel(transferId: current.id))
        finishTransfer(notice)
    }

    func cancelActiveTransfer() {
        queue.async { self.abortTransfer("已取消") }
    }

    func sendFile(at url: URL) {
        beginUpload(name: url.lastPathComponent) { try UploadSource(url: url, temporary: nil) }
    }

    func sendImageData(_ data: Data, suggestedName: String) {
        beginUpload(name: suggestedName) {
            let temp = try TemporaryTransferFile(name: suggestedName)
            try data.write(to: temp.url)
            return try UploadSource(url: temp.url, temporary: temp)
        }
    }

    func sendPickedMedia(_ media: TemporaryTransferFile) {
        beginUpload(name: media.url.lastPathComponent) {
            try UploadSource(url: media.url, temporary: media)
        }
    }

    func mediaPickerFailed() {
        fileTransferNotice = "无法读取照片或视频"
    }

    private func beginUpload(name: String, open: @escaping () throws -> UploadSource) {
        queue.async {
            guard self.sessionToken != 0, self.transfer == nil else { return }
            guard FileTransfer.validName(name) else {
                DispatchQueue.main.async { self.fileTransferNotice = "文件名无效或过长" }
                return
            }
            let current = FileTransfer(name: name, upload: true, size: 0)
            self.transfer = current
            self.updateProgress(current, force: true)
            self.uploadQueue.async { [weak current] in
                guard let current else { return }
                let result = Result { try open() }
                self.queue.async {
                    guard self.transfer === current else { return }
                    guard case let .success(source) = result else {
                        self.finishTransfer("无法读取文件")
                        return
                    }
                    guard source.size <= FileTransfer.maxSize else {
                        self.finishTransfer("文件超过 2 GiB")
                        return
                    }
                    current.source = source
                    current.progress.totalBytes = source.size
                    self.updateProgress(current, force: true)
                    self.sendTransferMessage(.fileOffer(transferId: current.id, name: name, size: source.size))
                    self.sendNextChunk(current)
                }
            }
        }
    }

    private func sendNextChunk(_ current: FileTransfer) {
        guard let source = current.source else { return }
        let offset = current.progress.bytesTransferred
        if offset == source.size {
            current.source = nil
            current.awaitingAck = true
            updateProgress(current, force: true)
            sendTransferMessage(.fileComplete(transferId: current.id))
            return
        }
        let count = min(FileTransfer.chunkSize, Int(source.size - offset))
        uploadQueue.async { [weak current] in
            guard let current else { return }
            let bytes = try? source.handle.read(upToCount: count)
            self.queue.async {
                guard self.transfer === current, let connection = self.tcpConn else { return }
                guard let bytes, !bytes.isEmpty else {
                    self.abortTransfer("文件读取失败")
                    return
                }
                let chunk = ControlMessage.fileChunk(transferId: current.id, offset: offset, data: bytes)
                let length = UInt64(bytes.count)
                connection.send(content: chunk.encodeFramed(), completion: .contentProcessed { [weak self, weak current] error in
                    guard let self, let current, self.transfer === current else { return }
                    guard error == nil else {
                        self.abortTransfer("发送失败")
                        return
                    }
                    current.progress.bytesTransferred += length
                    self.updateProgress(current)
                    self.sendNextChunk(current)
                })
            }
        }
    }

    func downloadSharedFile(_ entry: SharedFileEntry) {
        queue.async {
            guard self.sessionToken != 0, self.transfer == nil, self.savedDownload == nil else { return }
            guard entry.size <= FileTransfer.maxSize, FileTransfer.validName(entry.name) else {
                DispatchQueue.main.async { self.fileTransferNotice = "文件名无效或超过 2 GiB" }
                return
            }
            let current = FileTransfer(name: entry.name, upload: false, size: entry.size)
            self.transfer = current
            self.updateProgress(current, force: true)
            self.sendTransferMessage(.fileDownloadRequest(transferId: current.id, name: entry.name))
        }
    }

    func dismissDownload() {
        downloadedFileURL = nil
        queue.async { self.savedDownload = nil }
    }

    private func receiveFileMessage(_ msg: ControlMessage) {
        guard sessionToken != 0 else { return }
        switch msg {
        case let .fileListResponse(entries):
            guard listRequestedAt != nil else { return }
            listRequestedAt = nil
            DispatchQueue.main.async {
                self.sharedFiles = entries
                self.isLoadingSharedFiles = false
            }
            return
        case let .fileAck(0, false, message):
            listRequestedAt = nil
            DispatchQueue.main.async {
                self.isLoadingSharedFiles = false
                self.fileTransferNotice = message
            }
            return
        default: break
        }
        guard let current = transfer else { return }
        let id = current.id
        let progress = current.progress
        do {
            switch msg {
            case let .fileAck(received, ok, message) where received == id:
                if !ok {
                    finishTransfer(message.isEmpty ? "传输失败" : message)
                } else if progress.isUpload && current.awaitingAck {
                    finishTransfer("已发送 " + (message.isEmpty ? progress.fileName : message))
                    refreshSharedFiles()
                }
            case let .fileCancel(received) where received == id:
                finishTransfer("已取消")
            case let .fileOffer(received, name, size) where received == id && !progress.isUpload:
                guard current.output == nil, name == progress.fileName, size == progress.totalBytes,
                      size <= FileTransfer.maxSize else { throw CocoaError(.fileReadCorruptFile) }
                let temp = try TemporaryTransferFile(name: name)
                try Data().write(to: temp.url, options: .withoutOverwriting)
                current.destination = temp
                current.output = try FileHandle(forWritingTo: temp.url)
                current.lastActivity = Date()
            case let .fileChunk(received, offset, data) where received == id && !progress.isUpload:
                guard let output = current.output, offset == progress.bytesTransferred,
                      !data.isEmpty, UInt64(data.count) <= progress.totalBytes - offset else {
                    throw CocoaError(.fileReadCorruptFile)
                }
                try output.write(contentsOf: data)
                current.progress.bytesTransferred += UInt64(data.count)
                updateProgress(current)
            case let .fileComplete(received) where received == id && !progress.isUpload:
                guard let output = current.output, let temp = current.destination,
                      progress.bytesTransferred == progress.totalBytes,
                      try output.offset() == progress.totalBytes else { throw CocoaError(.fileReadCorruptFile) }
                try output.close()
                current.output = nil
                savedDownload = temp
                sendTransferMessage(.fileAck(transferId: id, ok: true, message: ""))
                finishTransfer("已接收 " + progress.fileName)
                DispatchQueue.main.async { self.downloadedFileURL = temp.url }
            default: break
            }
        } catch {
            sendTransferMessage(.fileAck(transferId: id, ok: false, message: "接收失败"))
            finishTransfer("接收失败")
        }
    }

    private func checkFileTimeouts(_ now: Date) {
        if let started = listRequestedAt, now.timeIntervalSince(started) > 12 {
            listRequestedAt = nil
            DispatchQueue.main.async {
                self.isLoadingSharedFiles = false
                self.fileTransferNotice = "文件列表请求超时"
            }
        }
        if let current = transfer, now.timeIntervalSince(current.lastActivity) > 60 {
            abortTransfer("传输超时")
        }
    }

    func setPrivacyMode(_ enabled: Bool) {
        send(.setPrivacyMode(enabled: enabled))
    }

    func setAudioEnabled(_ enabled: Bool) {
        desiredAudioEnabled = enabled
        audioPlayer.setEnabled(enabled)
        send(.audioControl(enabled: enabled))
    }

    @MainActor
    func setCameraEnabled(_ enabled: Bool) {
        cameraStatusNotice = nil
        if !enabled { cameraCapture.stop() }
        queue.async { [weak self] in
            guard let self, self.sessionToken != 0 else { return }
            guard enabled else { self.disableCamera(); return }
            guard self.cameraSupported else {
                self.resetCamera(notice: "当前主机不支持远程摄像头")
                return
            }
            guard !self.cameraRequested else { return }
            self.cameraRequested = true
            self.cameraGeneration &+= 1
            let generation = self.cameraGeneration
            let permission: (Bool) -> Void = { [weak self] granted in
                self?.queue.async { [weak self] in
                    guard let self, self.cameraGeneration == generation, self.cameraRequested else { return }
                    guard granted else {
                        self.resetCamera(notice: "请在系统设置中允许摄像头权限")
                        return
                    }
                    self.cameraAuthorized = true
                    self.enableAuthorizedCamera()
                }
            }
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized: permission(true)
            case .notDetermined: AVCaptureDevice.requestAccess(for: .video, completionHandler: permission)
            default: permission(false)
            }
        }
    }

    private func enableAuthorizedCamera() {
        guard cameraRequested, cameraAuthorized, cameraForeground, !cameraSent else { return }
        sendCameraControl(true)
    }

    func toggleCameraFacing() {
        queue.async { [weak self] in
            guard let self, self.cameraRunning, self.cameraReplies.isEmpty else { return }
            self.cameraFacing ^= 1
            self.sendCameraControl(true)
        }
    }

    private func sendCameraControl(_ enabled: Bool) {
        guard cameraSupported, sessionToken != 0, let tcpConn else { return }
        cameraSent = enabled
        cameraReplies.append((cameraGeneration, cameraFacing))
        let msg = ControlMessage.cameraControl(enabled: enabled, facing: cameraFacing)
        tcpConn.send(content: msg.encodeFramed(), completion: .contentProcessed { _ in })
    }

    private func handleCameraState(enabled: Bool, code: UInt8) {
        guard cameraSupported else {
            if !enabled && code == 0 {
                cameraSupported = true
                DispatchQueue.main.async { self.cameraStatusNotice = nil }
            }
            return
        }
        if let reply = cameraReplies.first {
            cameraReplies.removeFirst()
            guard reply.generation == cameraGeneration, reply.facing == cameraFacing else { return }
        } else if enabled || !cameraRunning {
            return
        }
        guard cameraRequested, cameraForeground else { return }
        guard enabled, code == 0 else {
            resetCamera(notice: code == 1 ? "未检测到虚拟摄像头模块" : "远程摄像头启动失败")
            return
        }
        let generation = cameraGeneration
        let facing = cameraFacing
        if cameraRunning {
            cameraCapture.switchFacing(facing)
        } else {
            cameraRunning = true
            cameraCapture.start(facing: facing, onFrame: { [weak self] seq, idr, width, height, pts, data in
                self?.queue.async { [weak self] in
                    guard let self, self.cameraGeneration == generation, self.cameraRunning else { return }
                    self.sendCameraFrame(seq: seq, idr: idr, width: width, height: height, pts: pts, data: data)
                }
            }, onFailure: { [weak self] in
                self?.queue.async { [weak self] in
                    guard let self, self.cameraGeneration == generation else { return }
                    self.disableCamera(notice: "远程摄像头启动失败")
                }
            })
        }
        DispatchQueue.main.async {
            self.cameraEnabled = true
            self.cameraBackFacing = facing == 1
            self.cameraStatusNotice = nil
        }
    }

    private func sendCameraFrame(seq: UInt32, idr: Bool, width: UInt16, height: UInt16, pts: UInt64, data: Data) {
        guard let tcpConn, cameraForeground else { return }
        // Reserve the sixth slot for a recovery IDR. Once a reference is lost,
        // never send dependent pictures until a new IDR has been accepted.
        guard cameraInFlight < 6, idr || cameraInFlight < 5 else {
            cameraWaitingForIDR = true
            cameraNeedsIDR = true
            return
        }
        if cameraWaitingForIDR && !idr { return }
        cameraWaitingForIDR = false
        cameraNeedsIDR = false
        let generation = cameraGeneration
        let msg = ControlMessage.cameraFrame(seq: seq, flags: idr ? ZhichiProto.cameraFlagKeyframe : 0,
                                             width: width, height: height, ptsUs: pts, data: data)
        cameraInFlight += 1
        tcpConn.send(content: msg.encodeFramed(), completion: .contentProcessed { [weak self] error in
            guard let self, self.cameraGeneration == generation else { return }
            self.cameraInFlight -= 1
            if error != nil {
                self.disableCamera(notice: "远程摄像头启动失败")
            } else if self.cameraNeedsIDR && self.cameraInFlight < 5 {
                self.cameraNeedsIDR = false
                self.cameraCapture.requestKeyFrame()
            }
        })
    }

    private func disableCamera(notice: String? = nil) {
        if cameraSent { sendCameraControl(false) }
        resetCamera(notice: notice)
    }

    private func resetCamera(notice: String? = nil) {
        cameraGeneration &+= 1
        cameraCapture.stop()
        cameraRequested = false
        cameraAuthorized = false
        cameraSent = false
        cameraRunning = false
        cameraFacing = 0
        cameraInFlight = 0
        cameraWaitingForIDR = false
        cameraNeedsIDR = false
        DispatchQueue.main.async {
            self.cameraEnabled = false
            self.cameraBackFacing = false
            self.cameraStatusNotice = notice
        }
    }

    func setMicEnabled(_ enabled: Bool) {
        micStatusNotice = nil
        if !enabled { micEnabled = false }
        queue.async { [weak self] in
            guard let self, self.sessionToken != 0 else { return }
            if !enabled {
                self.resetMic()
                self.sendMicControl(false)
                return
            }
            guard !self.micRequested else { return }
            self.micRequested = true
            self.micGeneration &+= 1
            let request = self.micGeneration
            DispatchQueue.main.async { [weak self] in
                let audio = AVAudioSession.sharedInstance()
                switch audio.recordPermission {
                case .granted:
                    self?.micPermission(granted: true, request: request)
                case .undetermined:
                    audio.requestRecordPermission { [weak self] granted in
                        self?.micPermission(granted: granted, request: request)
                    }
                default:
                    self?.micPermission(granted: false, request: request)
                }
            }
        }
    }

    private func micPermission(granted: Bool, request: UInt64) {
        queue.async { [weak self] in
            guard let self, self.micGeneration == request, self.micRequested else { return }
            if granted {
                self.sendMicControl(true)
            } else {
                self.resetMic(notice: "请在系统设置中允许麦克风权限")
            }
        }
    }

    // MicControl and its replies are ordered on TCP. Ignore stale acknowledgements after a toggle.
    private func sendMicControl(_ enabled: Bool) {
        guard sessionToken != 0, let tcpConn else { return }
        micReplies.append(micGeneration)
        let data = ControlMessage.micControl(enabled: enabled).encodeFramed()
        tcpConn.send(content: data, completion: .contentProcessed { _ in })
    }

    private func handleMicState(enabled: Bool, code: UInt8) {
        if micReplies.isEmpty {
            // A host may report a later device failure, but it cannot initiate recording.
            guard !enabled, micRequested else { return }
        } else {
            guard micReplies.removeFirst() == micGeneration else { return }
        }
        guard enabled && code == 0 else {
            let notice: String?
            switch code {
            case 0: notice = nil
            case 1: notice = "未检测到虚拟麦克风驱动 (VB-Cable)"
            default: notice = "远程麦克风启动失败"
            }
            resetMic(notice: notice)
            return
        }
        guard micRequested else { return }
        let request = micGeneration
        do {
            try micCapture.start(onFrame: { [weak self] seq, ptsUs, data in
                self?.queue.async { [weak self] in
                    self?.sendMicFrame(seq: seq, ptsUs: ptsUs, data: data, request: request)
                }
            }, onFailure: { [weak self] in
                self?.queue.async { [weak self] in
                    guard let self, self.micGeneration == request else { return }
                    self.micCaptureFailed()
                }
            })
            DispatchQueue.main.async {
                self.micEnabled = true
                self.micStatusNotice = nil
            }
        } catch {
            micCaptureFailed()
        }
    }

    private func sendMicFrame(seq: UInt32, ptsUs: UInt64, data: Data, request: UInt64) {
        guard micGeneration == request, micRequested, let tcpConn, micInFlight < 16 else { return }
        let message = ControlMessage.micAudioFrame(seq: seq, codec: .pcm16Le, sampleRate: 48_000,
                                                   channels: 1, ptsUs: ptsUs, data: data)
        micInFlight += 1
        tcpConn.send(content: message.encodeFramed(), completion: .contentProcessed { [weak self] _ in
            guard let self, self.micGeneration == request else { return }
            self.micInFlight -= 1
        })
    }

    private func micCaptureFailed() {
        sendMicControl(false)
        resetMic(notice: "远程麦克风启动失败")
    }

    private func resetMic(notice: String? = nil) {
        micGeneration &+= 1
        micRequested = false
        micInFlight = 0
        micCapture.stop()
        DispatchQueue.main.async {
            self.micEnabled = false
            self.micStatusNotice = notice
        }
    }

    private func startTcpReceiveLoop(gen: UInt64) {
        tcpConn?.receive(minimumIncompleteLength: 1, maximumLength: 256 * 1024) { [weak self] data, _, isComplete, error in
            guard let self, self.connectionGen == gen else { return }
            if let data, !data.isEmpty {
                self.readBuffer.append(data)
                self.drainTcpFrames(gen: gen)
            }
            if isComplete || error != nil {
                DispatchQueue.main.async {
                    switch self.state {
                    case .choosingWindow:
                        self.state = .failed("窗口列表已过期，请重新连接")
                    case .connected, .authenticating, .connecting:
                        self.state = .failed(error?.localizedDescription ?? "连接已断开")
                    default:
                        break
                    }
                }
                self.cleanupConnections()
                return
            }
            self.startTcpReceiveLoop(gen: gen)
        }
    }

    private func drainTcpFrames(gen: UInt64) {
        while readBuffer.count >= 4 {
            let b0 = UInt32(readBuffer[readBuffer.startIndex])
            let b1 = UInt32(readBuffer[readBuffer.startIndex + 1])
            let b2 = UInt32(readBuffer[readBuffer.startIndex + 2])
            let b3 = UInt32(readBuffer[readBuffer.startIndex + 3])
            let len = Int((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
            guard len > 0 && len <= ZhichiProto.maxFrameLen else {
                cleanupConnections()
                return
            }
            guard readBuffer.count >= 4 + len else { break }
            let payload = readBuffer.subdata(in: (readBuffer.startIndex + 4)..<(readBuffer.startIndex + 4 + len))
            readBuffer.removeFirst(4 + len)
            if let msg = ControlMessage.decode(payload: payload) {
                handleControlMessage(msg, gen: gen)
            }
        }
    }

    private func handleControlMessage(_ msg: ControlMessage, gen: UInt64) {
        switch msg {
        case let .authChallenge(version, nonce, os, w, h):
            guard let profile = hostProfile else { return }
            if windowOnly && (version < ZhichiProto.windowVersion || os != .windows) {
                DispatchQueue.main.async { self.state = .failed("单窗口模式需要新版 Windows 被控端") }
                cleanupConnections()
                return
            }
            if let d = displayRequest {
                let minVer = d.primary ? ZhichiProto.primaryDisplayVersion : ZhichiProto.displayVersion
                if version < minVer || os != .windows {
                    let label = d.primary ? "虚拟主屏" : "扩展屏"
                    DispatchQueue.main.async { self.state = .failed("\(label)需要新版 Windows 被控端") }
                    cleanupConnections()
                    return
                }
            }
            // The handshake selects the monitor refresh rate. Lower video rates
            // are applied separately without changing Windows display topology.
            let fpsVal = UInt8(displayRequest == nil ? max(15, min(120, profile.targetFps)) : HostProfile.displayRefreshRate)
            let hmac = ZhichiProto.computeAuthHMAC(secret: profile.secret, nonce: nonce,
                                                   display: displayRequest, fps: fpsVal, windowOnly: windowOnly)
            let brVal = UInt32(max(2, min(100, profile.bitrateMbps))) * 1000
            DispatchQueue.main.async {
                self.hostOs = os
                self.remoteSize = CGSize(width: Int(w), height: Int(h))
            }
            send(.authResponse(
                hmac: hmac,
                clientUdpPort: 0,
                preferCodec: profile.effectiveCodec,
                targetFps: fpsVal,
                bitrateKbps: brVal,
                display: displayRequest, windowOnly: windowOnly
            ))

        case let .windowList(titles):
            guard windowOnly, sessionToken == 0 else { return }
            windowChoiceCount = titles.count
            DispatchQueue.main.async { self.state = .choosingWindow(titles) }

        case .windowCaptureFailed:
            guard windowOnly else { return }
            DispatchQueue.main.async {
                self.state = .failed("Windows 无法采集或编码该窗口，请确认电脑已登录并解锁后重试")
            }
            cleanupConnections()

        case .windowUnavailable:
            guard windowOnly else { return }
            DispatchQueue.main.async {
                self.state = .failed("所选窗口无法继续串流，可能已关闭、最小化或改变尺寸")
            }
            cleanupConnections()

        case .displayUnavailable:
            DispatchQueue.main.async {
                let label = self.displayRequest?.primary == true ? "虚拟主屏" : "扩展屏"
                self.state = .failed("\(label)不可用，请检查主机端虚拟显示驱动配置")
            }
            cleanupConnections()

        case let .authResult(ok, serverUdpPort, codec, w, h, token):
            guard ok else {
                DispatchQueue.main.async { self.state = .failed("口令认证失败") }
                cleanupConnections()
                return
            }
            if let requested = displayRequest, requested.width != w || requested.height != h {
                DispatchQueue.main.async { self.state = .failed("扩展屏尺寸不匹配") }
                cleanupConnections()
                return
            }
            sessionToken = token
            self.serverUdpPort = serverUdpPort
            self.negotiatedCodec = codec
            self.lastPongAt = Date()
            let wantTcp = effectiveTcpVideo
            DispatchQueue.main.async {
                self.activeCodec = codec
                self.is444Active = codec.is444
                self.remoteSize = CGSize(width: Int(w), height: Int(h))
                self.useTcpVideo = wantTcp
                self.state = .connected
                self.statusDetail = ""
                if self.hostOs == .windows {
                    self.gamepadManager.attach { [weak self] message in
                        self?.send(message, generation: gen)
                    }
                }
            }
            if wantTcp {
                send(.videoControl(action: .setTransportTcp, codec: codec, fps: 0, bitrateKbps: 0))
            } else {
                startUdpMediaChannel(serverUdpPort: serverUdpPort, token: token, gen: gen)
            }
            if displayRequest != nil, let profile = hostProfile, profile.displayFps < HostProfile.displayRefreshRate {
                send(.videoControl(action: .updateConfig, codec: codec, fps: UInt8(profile.displayFps),
                                   bitrateKbps: UInt32(max(2, min(100, profile.bitrateMbps))) * 1000))
            }
            audioPlayer.setEnabled(desiredAudioEnabled)
            audioPlayer.start()
            send(.audioControl(enabled: desiredAudioEnabled))
            startTimers(gen: gen)
            scheduleFirstFrameWatchdogs(gen: gen)

        case let .pong(clientTsUs, _):
            lastPongAt = Date()
            let nowUs = UInt64(Date().timeIntervalSince1970 * 1_000_000)
            if nowUs >= clientTsUs {
                let rtt = Int((nowUs - clientTsUs) / 1000)
                DispatchQueue.main.async { self.rttMs = rtt }
            }

        case let .videoFrameTcp(_, codec, _, _, data):
            framesThisSecond += 1
            totalFramesReceived += 1
            lastFrameReceivedAt = Date()
            if self.negotiatedCodec != codec {
                self.negotiatedCodec = codec
                DispatchQueue.main.async {
                    self.activeCodec = codec
                    self.is444Active = codec.is444
                }
            }
            decoder.decode(annexB: data, codec: codec)

        case let .gamepadRumble(slot, large, small):
            guard sessionToken != 0 else { return }
            DispatchQueue.main.async {
                self.gamepadManager.applyRumble(slot: slot, largeMotor: large, smallMotor: small)
            }

        case let .cameraState(enabled, code):
            guard sessionToken != 0 else { return }
            handleCameraState(enabled: enabled, code: code)

        case let .micState(enabled, code):
            handleMicState(enabled: enabled, code: code)

        case let .audioFrame(_, codec, sampleRate, channels, _, data):
            if codec == .pcm16Le {
                audioPlayer.enqueuePcm16Le(data: data, sampleRate: sampleRate, channels: channels)
            }

        case let .cursorState(visible, x, y):
            DispatchQueue.main.async {
                self.cursorVisible = visible
                self.cursorPosition = CGPoint(x: Int(x), y: Int(y))
            }

        case let .textCaretRect(valid, l, t, r, b):
            let rect: CGRect? = valid
                ? CGRect(x: Int(l), y: Int(t), width: max(2, Int(r - l)), height: max(12, Int(b - t)))
                : nil
            DispatchQueue.main.async {
                self.onTextCaretRect?(rect)
            }

        case let .privacyModeState(enabled, _):
            DispatchQueue.main.async {
                self.privacyModeEnabled = enabled
            }

        case let .clipboardText(text):
            if !text.isEmpty { receiveClipboard(Data(text.utf8), text: text) }
        case let .clipboardImage(data):
            receiveClipboard(data)
        case .fileListResponse, .fileOffer, .fileChunk, .fileComplete, .fileAck, .fileCancel:
            receiveFileMessage(msg)

        default:
            break
        }
    }

    private func scheduleFirstFrameWatchdogs(gen: UInt64) {
        let kfWork = DispatchWorkItem { [weak self] in
            guard let self, self.connectionGen == gen, self.totalFramesReceived == 0 else { return }
            self.requestKeyFrame(force: true)
        }
        firstFrameWatchdog = kfWork
        queue.asyncAfter(deadline: .now() + 1.0, execute: kfWork)

        let tcpWork = DispatchWorkItem { [weak self] in
            guard let self, self.connectionGen == gen else { return }
            // Only fall back to full TCP if TCP keyframes succeeded while UDP P-frames are blocked.
            if !self.effectiveTcpVideo && self.totalFramesReceived > 0 && self.udpFramesReceived == 0 {
                self.setTcpVideoMode(true)
            }
        }
        tcpFallbackWatchdog = tcpWork
        queue.asyncAfter(deadline: .now() + 4.0, execute: tcpWork)
    }

    private func startUdpMediaChannel(serverUdpPort: UInt16, token: UInt64, gen: UInt64) {
        guard let profile = hostProfile,
              let port = NWEndpoint.Port(rawValue: serverUdpPort) else { return }

        let conn = NWConnection(host: NWEndpoint.Host(profile.host), port: port, using: .udp)
        udpConn = conn
        conn.stateUpdateHandler = { [weak self] st in
            guard let self, self.connectionGen == gen else { return }
            if case .ready = st {
                let bindPkt = ZhichiProto.makeUdpBindPacket(sessionToken: token)
                // Send 3 quick bind probes so host immediately learns our EasyTier/NAT UDP endpoint
                for delayMs in [0, 80, 220] {
                    self.queue.asyncAfter(deadline: .now() + .milliseconds(delayMs)) { [weak self] in
                        guard let self, self.connectionGen == gen else { return }
                        self.udpConn?.send(content: bindPkt, completion: .contentProcessed { _ in })
                    }
                }
                self.startUdpReceiveLoop(gen: gen)
            }
        }
        conn.start(queue: queue)
    }

    private func startUdpReceiveLoop(gen: UInt64) {
        udpConn?.receiveMessage { [weak self] data, _, _, error in
            guard let self, self.connectionGen == gen else { return }
            if let data, !data.isEmpty {
                if let frame = self.udpAssembler.push(
                    datagram: data,
                    expectedToken: self.sessionToken,
                    onDrop: { [weak self] in self?.requestKeyFrame() }
                ) {
                    self.framesThisSecond += 1
                    self.totalFramesReceived += 1
                    self.udpFramesReceived += 1
                    self.lastFrameReceivedAt = Date()
                    if self.negotiatedCodec != frame.codec {
                        self.negotiatedCodec = frame.codec
                        DispatchQueue.main.async {
                            self.activeCodec = frame.codec
                            self.is444Active = frame.codec.is444
                        }
                    }
                    self.decoder.decode(annexB: frame.data, codec: frame.codec)
                }
            }
            if self.udpConn != nil {
                if error != nil {
                    self.queue.asyncAfter(deadline: .now() + 0.05) { [weak self] in
                        guard let self, self.connectionGen == gen else { return }
                        self.startUdpReceiveLoop(gen: gen)
                    }
                } else {
                    self.startUdpReceiveLoop(gen: gen)
                }
            }
        }
    }

    private func startTimers(gen: UInt64) {
        let pt = DispatchSource.makeTimerSource(queue: queue)
        pt.schedule(deadline: .now() + 1, repeating: 2.0)
        pt.setEventHandler { [weak self] in
            guard let self, self.connectionGen == gen else { return }
            let now = Date()
            if now.timeIntervalSince(self.lastPongAt) > 12.0 {
                DispatchQueue.main.async {
                    if self.state == .connected {
                        self.state = .failed("连接超时")
                    }
                }
                self.cleanupConnections()
                return
            }
            self.checkFileTimeouts(now)
            let nowUs = UInt64(now.timeIntervalSince1970 * 1_000_000)
            self.send(.ping(clientTsUs: nowUs))
            if self.sessionToken != 0 && !self.effectiveTcpVideo {
                let bindPkt = ZhichiProto.makeUdpBindPacket(sessionToken: self.sessionToken)
                self.udpConn?.send(content: bindPkt, completion: .contentProcessed { _ in })
            }
            self.renderFlagLock.lock()
            let lastDecoded = self.lastDecodedFrameAt
            self.renderFlagLock.unlock()
            // Auto-heal stalled first frame or frozen video stream (even when packets arrive
            // without producing decoded pixel buffers).
            if self.totalFramesReceived == 0 {
                self.requestKeyFrame(force: true)
            } else if now.timeIntervalSince(self.lastFrameReceivedAt) > 2.0
                || now.timeIntervalSince(lastDecoded) > 2.0
            {
                self.requestKeyFrame(force: true)
            }
        }
        pt.resume()
        pingTimer = pt

        let ft = DispatchSource.makeTimerSource(queue: queue)
        ft.schedule(deadline: .now() + 1, repeating: 1.0)
        ft.setEventHandler { [weak self] in
            guard let self, self.connectionGen == gen else { return }
            let count = self.framesThisSecond
            self.framesThisSecond = 0
            DispatchQueue.main.async { self.fps = count }
        }
        ft.resume()
        fpsTimer = ft
    }
}
