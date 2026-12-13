import AVFoundation
import Combine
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
    @Published private(set) var micEnabled: Bool = false
    @Published private(set) var micStatusNotice: String? = nil

    let decoder = VideoDecoder()
    let audioPlayer = ZhichiAudioPlayer()
    private let micCapture: ZhichiMicCapture
    // Only the network queue owns requests, acknowledgements and TCP backpressure.
    private var micGeneration: UInt64 = 0
    private var micRequested = false
    private var micReplies: [UInt64] = []
    private var micInFlight = 0
    var onTextCaretRect: ((CGRect?) -> Void)?
    private var desiredAudioEnabled: Bool = true
    private var autoClipboardSync: Bool = true
    private var lastPasteboardChangeCount: Int = UIPasteboard.general.changeCount
    private var lastSyncedClipboardText: String = ""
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
        decoder.onDecodeError = { [weak self] _ in
            self?.requestKeyFrame()
        }
        decoder.onUnsupported444 = { [weak self] in
            self?.setChroma444(false)
        }
        observeClipboardNotifications()
    }

    deinit {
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

    private func handleAppDidBecomeActive() {
        queue.async { [weak self] in
            guard let self, self.tcpConn != nil, self.sessionToken != 0 else { return }
            let wantTcp = self.hostProfile?.preferTcpVideo ?? false
            if !wantTcp {
                let bindPkt = ZhichiProto.makeUdpBindPacket(sessionToken: self.sessionToken)
                self.udpConn?.send(content: bindPkt, completion: .contentProcessed { _ in })
            }
            self.requestKeyFrame(force: true)
        }
    }

    private func syncLocalClipboardIfChanged() {
        guard state == .connected, autoClipboardSync else { return }
        let pb = UIPasteboard.general
        let currentCount = pb.changeCount
        guard currentCount != lastPasteboardChangeCount else { return }
        lastPasteboardChangeCount = currentCount
        guard pb.hasStrings else { return }
        guard let text = pb.string, !text.isEmpty, text.utf8.count <= 256 * 1024 else { return }
        guard text != lastSyncedClipboardText else { return }
        lastSyncedClipboardText = text
        send(.clipboardText(text))
    }

    func setAutoClipboardSync(_ enabled: Bool) {
        DispatchQueue.main.async {
            self.autoClipboardSync = enabled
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
            self.lastSyncedClipboardText = ""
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

    func disconnect() {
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
        resetMic()
        micReplies.removeAll()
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

    func send(_ message: ControlMessage) {
        let data = message.encodeFramed()
        queue.async { [weak self] in
            guard let self else { return }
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
        send(.queryTextCaret)
    }

    func sendClipboardText(_ text: String) {
        guard !text.isEmpty else { return }
        DispatchQueue.main.async {
            self.lastSyncedClipboardText = text
            self.lastPasteboardChangeCount = UIPasteboard.general.changeCount
        }
        send(.clipboardText(text))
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
            let wantTcp = hostProfile?.preferTcpVideo ?? false
            DispatchQueue.main.async {
                self.activeCodec = codec
                self.is444Active = codec.is444
                self.remoteSize = CGSize(width: Int(w), height: Int(h))
                self.useTcpVideo = wantTcp
                self.state = .connected
                self.statusDetail = ""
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
            DispatchQueue.main.async {
                guard self.autoClipboardSync, !text.isEmpty, text != self.lastSyncedClipboardText else { return }
                self.lastSyncedClipboardText = text
                UIPasteboard.general.string = text
                self.lastPasteboardChangeCount = UIPasteboard.general.changeCount
            }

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
            let wantTcp = self.hostProfile?.preferTcpVideo ?? false
            // Only fall back to full TCP if TCP keyframes succeeded while UDP P-frames are blocked.
            if !wantTcp && self.totalFramesReceived > 0 && self.udpFramesReceived == 0 {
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
            let nowUs = UInt64(now.timeIntervalSince1970 * 1_000_000)
            self.send(.ping(clientTsUs: nowUs))
            let wantTcp = self.hostProfile?.preferTcpVideo ?? false
            if self.sessionToken != 0 && !wantTcp {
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
