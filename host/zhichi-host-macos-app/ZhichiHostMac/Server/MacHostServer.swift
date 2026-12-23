import AppKit
import ApplicationServices
import CoreGraphics
import Darwin
import Foundation
import Network
import Security

struct HostInterfaceAddress: Identifiable, Hashable {
    let name: String
    let ip: String
    var id: String { "\(name)-\(ip)" }
}

final class MacHostServer: ObservableObject {
    @Published var listening = false
    @Published var connectedPeer: String?
    @Published var currentFps: Int = 0
    @Published var displaySizeText: String = ""
    @Published var lastError: String?
    @Published var interfaces: [HostInterfaceAddress] = []
    @Published var screenPermissionGranted = false
    @Published var accessibilityGranted = false

    @Published var port: UInt16 {
        didSet { UserDefaults.standard.set(Int(port), forKey: "zhichi.mac.port") }
    }
    @Published var secret: String {
        didSet { UserDefaults.standard.set(secret, forKey: "zhichi.mac.secret") }
    }
    @Published var defaultFps: Int {
        didSet { UserDefaults.standard.set(defaultFps, forKey: "zhichi.mac.fps") }
    }
    @Published var defaultBitrateMbps: Int {
        didSet { UserDefaults.standard.set(defaultBitrateMbps, forKey: "zhichi.mac.bitrateMbps") }
    }
    @Published var virtualDisplayPreset: VirtualDisplayPreset {
        didSet { UserDefaults.standard.set(virtualDisplayPreset.rawValue, forKey: "zhichi.mac.vdisp.preset") }
    }
    @Published var virtualDisplayHiDPI: Bool {
        didSet { UserDefaults.standard.set(virtualDisplayHiDPI, forKey: "zhichi.mac.vdisp.hidpi") }
    }
    @Published var virtualDisplayCustomW: Int {
        didSet { UserDefaults.standard.set(virtualDisplayCustomW, forKey: "zhichi.mac.vdisp.customW") }
    }
    @Published var virtualDisplayCustomH: Int {
        didSet { UserDefaults.standard.set(virtualDisplayCustomH, forKey: "zhichi.mac.vdisp.customH") }
    }
    @Published var keepAliveEnabled: Bool {
        didSet {
            UserDefaults.standard.set(keepAliveEnabled, forKey: "zhichi.mac.keepAlive")
            keepAlive.setEnabled(keepAliveEnabled)
        }
    }
    @Published var launchAtLogin: Bool {
        didSet {
            if !MacLaunchAgent.setEnabled(launchAtLogin) {
                DispatchQueue.main.async { self.launchAtLogin = MacLaunchAgent.isEnabled() }
            }
        }
    }
    @Published var shareDirPath: String {
        didSet { UserDefaults.standard.set(shareDirPath, forKey: "zhichi.mac.shareDir") }
    }

    private let netQueue = DispatchQueue(label: "com.zhichi.mac.server", qos: .userInteractive)
    private let virtualDisplay = MacVirtualDisplayManager()
    private let keepAlive = MacKeepAlive()
    private var listener: NWListener?
    private var activeSession: MacClientSession?
    private var statusTimer: Timer?

    init() {
        let savedPort = UserDefaults.standard.integer(forKey: "zhichi.mac.port")
        self.port = (savedPort > 0 && savedPort <= 65535) ? UInt16(savedPort) : 21980
        self.secret = UserDefaults.standard.string(forKey: "zhichi.mac.secret") ?? "zhichi-change-me"
        let savedFps = UserDefaults.standard.integer(forKey: "zhichi.mac.fps")
        self.defaultFps = savedFps > 0 ? savedFps : 120
        let savedBr = UserDefaults.standard.integer(forKey: "zhichi.mac.bitrateMbps")
        self.defaultBitrateMbps = savedBr > 0 ? savedBr : 60
        let savedPreset = UserDefaults.standard.string(forKey: "zhichi.mac.vdisp.preset")
            .flatMap(VirtualDisplayPreset.init(rawValue:)) ?? .p2560x1600
        self.virtualDisplayPreset = savedPreset
        if UserDefaults.standard.object(forKey: "zhichi.mac.vdisp.hidpi") != nil {
            self.virtualDisplayHiDPI = UserDefaults.standard.bool(forKey: "zhichi.mac.vdisp.hidpi")
        } else {
            self.virtualDisplayHiDPI = true
        }
        let savedCW = UserDefaults.standard.integer(forKey: "zhichi.mac.vdisp.customW")
        let savedCH = UserDefaults.standard.integer(forKey: "zhichi.mac.vdisp.customH")
        self.virtualDisplayCustomW = savedCW >= 1280 ? savedCW : 2560
        self.virtualDisplayCustomH = savedCH >= 720 ? savedCH : 1600
        if UserDefaults.standard.object(forKey: "zhichi.mac.keepAlive") != nil {
            self.keepAliveEnabled = UserDefaults.standard.bool(forKey: "zhichi.mac.keepAlive")
        } else {
            self.keepAliveEnabled = true
        }
        self.launchAtLogin = MacLaunchAgent.isEnabled()
        self.shareDirPath = UserDefaults.standard.string(forKey: "zhichi.mac.shareDir") ?? ""

        keepAlive.setEnabled(keepAliveEnabled)
        keepAlive.onSystemWake = { [weak self] in
            guard let self else { return }
            self.applyVirtualDisplay(reconfigureActiveSession: false)
            if !self.listening {
                self.restart()
            }
            self.refreshEnvironment()
        }
        applyVirtualDisplay(reconfigureActiveSession: false)
        refreshEnvironment()
        start()

        statusTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
            self?.refreshEnvironment()
        }
    }

    deinit {
        statusTimer?.invalidate()
        stop()
        keepAlive.disable()
        virtualDisplay.disable()
    }

    func applyVirtualDisplay(reconfigureActiveSession: Bool = true) {
        do {
            // Always advertise 120Hz capability on the virtual display so both 60fps and 120fps
            // clients run natively at ProMotion smoothness without tearing down the display.
            let targetHz = Double(max(120, defaultFps))
            _ = try virtualDisplay.apply(
                preset: virtualDisplayPreset,
                customWidth: virtualDisplayCustomW,
                customHeight: virtualDisplayCustomH,
                hiDPI: virtualDisplayHiDPI,
                refreshRate: targetHz
            )
            DispatchQueue.main.async {
                self.lastError = nil
            }
        } catch {
            publishError(error.localizedDescription)
        }

        let targetId = virtualDisplay.activeDisplayID
        let targetPixels = virtualDisplay.activePixelSize
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [weak self] in
            self?.refreshEnvironment()
            if reconfigureActiveSession {
                self?.netQueue.async {
                    self?.activeSession?.reconfigureDisplay(targetDisplayID: targetId, preferredPixelSize: targetPixels)
                }
            }
        }
    }

    var effectiveShareURL: URL {
        let trimmed = shareDirPath.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty {
            return URL(fileURLWithPath: trimmed, isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Downloads/ZhichiShare", isDirectory: true)
    }

    func chooseShareFolder() {
        DispatchQueue.main.async {
            NSApp.activate(ignoringOtherApps: true)
            let panel = NSOpenPanel()
            panel.canChooseFiles = false
            panel.canChooseDirectories = true
            panel.canCreateDirectories = true
            panel.allowsMultipleSelection = false
            panel.directoryURL = self.effectiveShareURL
            if panel.runModal() == .OK, let url = panel.url {
                self.shareDirPath = url.path
            }
        }
    }

    func openShareFolder() {
        let url = effectiveShareURL
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        NSWorkspace.shared.open(url)
    }

    func applyStreamQuality() {
        let fps = defaultFps
        let brKbps = defaultBitrateMbps * 1000
        netQueue.async { [weak self] in
            self?.activeSession?.updateQuality(fps: fps, bitrateKbps: brKbps)
        }
    }

    func refreshEnvironment() {
        let targetId = virtualDisplay.activeDisplayID ?? CGMainDisplayID()
        let (w, h) = MacScreenCapture.captureSize(
            for: virtualDisplay.activeDisplayID,
            preferred: virtualDisplay.activePixelSize
        )
        let mode = CGDisplayCopyDisplayMode(targetId)
        let lw = mode?.width ?? Int(w)
        let lh = mode?.height ?? Int(h)
        let pw = mode?.pixelWidth ?? Int(w)
        let hz = Int((mode?.refreshRate ?? 0).rounded())
        let isHiDPI = pw >= lw * 2 && lw > 0
        let hzText = hz > 0 ? " \(hz)Hz" : ""
        let sizeText = isHiDPI ? "\(lw)x\(lh) HiDPI\(hzText)" : "\(w)x\(h)\(hzText)"
        let ifaces = Self.enumerateIPv4Addresses()
        let screenOk = CGPreflightScreenCaptureAccess()
        let axOk = AXIsProcessTrusted()
        DispatchQueue.main.async {
            self.displaySizeText = sizeText
            self.interfaces = ifaces
            self.screenPermissionGranted = screenOk
            self.accessibilityGranted = axOk
        }
    }

    func requestScreenPermission() {
        _ = CGRequestScreenCaptureAccess()
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
            NSWorkspace.shared.open(url)
        }
        refreshEnvironment()
    }

    func requestAccessibilityPermission() {
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        _ = AXIsProcessTrustedWithOptions(options)
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
            NSWorkspace.shared.open(url)
        }
        refreshEnvironment()
    }

    func start() {
        netQueue.async { [weak self] in
            guard let self else { return }
            self.stopLocked()

            let tcpOptions = NWProtocolTCP.Options()
            tcpOptions.noDelay = true
            let params = NWParameters(tls: nil, tcp: tcpOptions)
            params.allowLocalEndpointReuse = true

            guard let nwPort = NWEndpoint.Port(rawValue: self.port) else {
                self.publishError("端口无效")
                return
            }

            do {
                let listener = try NWListener(using: params, on: nwPort)
                listener.stateUpdateHandler = { [weak self] state in
                    guard let self else { return }
                    switch state {
                    case .ready:
                        DispatchQueue.main.async {
                            self.listening = true
                            self.lastError = nil
                        }
                    case let .failed(err):
                        self.publishError("监听失败: \(err.localizedDescription)")
                        DispatchQueue.main.async { self.listening = false }
                    case .cancelled:
                        DispatchQueue.main.async { self.listening = false }
                    default:
                        break
                    }
                }
                listener.newConnectionHandler = { [weak self] conn in
                    self?.acceptConnection(conn)
                }
                listener.start(queue: self.netQueue)
                self.listener = listener
            } catch {
                self.publishError("无法启动服务: \(error.localizedDescription)")
            }
        }
    }

    func stop() {
        netQueue.async { [weak self] in
            self?.stopLocked()
        }
    }

    func restart() {
        start()
    }

    private func stopLocked() {
        activeSession?.close()
        activeSession = nil
        listener?.cancel()
        listener = nil
        DispatchQueue.main.async {
            self.listening = false
            self.connectedPeer = nil
            self.currentFps = 0
        }
    }

    private func acceptConnection(_ connection: NWConnection) {
        // Wake display / WindowServer immediately if dimmed or idle.
        keepAlive.wakeDisplayForSession()
        // Exclusive single-session preemption: close any prior session cleanly.
        activeSession?.close()
        activeSession = nil

        let session = MacClientSession(
            connection: connection,
            queue: netQueue,
            secretProvider: { [weak self] in self?.secret ?? "zhichi-change-me" },
            displayProvider: { [weak self] in
                (self?.virtualDisplay.activeDisplayID, self?.virtualDisplay.activePixelSize)
            },
            shareDirProvider: { [weak self] in
                self?.effectiveShareURL ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Downloads/ZhichiShare", isDirectory: true)
            },
            defaultFps: defaultFps,
            defaultBitrateKbps: defaultBitrateMbps * 1000,
            onStateChange: { [weak self] peer, fps, errorText in
                DispatchQueue.main.async {
                    self?.connectedPeer = peer
                    self?.currentFps = fps
                    if let errorText {
                        self?.lastError = errorText
                    }
                }
            },
            onClosed: { [weak self] closedSession in
                guard let self else { return }
                if self.activeSession === closedSession {
                    self.activeSession = nil
                    DispatchQueue.main.async {
                        self.connectedPeer = nil
                        self.currentFps = 0
                    }
                }
            }
        )
        activeSession = session
        session.start()
    }

    private func publishError(_ message: String) {
        DispatchQueue.main.async {
            self.lastError = message
        }
    }

    private static func enumerateIPv4Addresses() -> [HostInterfaceAddress] {
        var result: [HostInterfaceAddress] = []
        var ifaddrPtr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddrPtr) == 0, let first = ifaddrPtr else { return result }
        defer { freeifaddrs(ifaddrPtr) }

        var cursor: UnsafeMutablePointer<ifaddrs>? = first
        while let current = cursor {
            let iface = current.pointee
            let flags = Int32(iface.ifa_flags)
            let isUp = (flags & IFF_UP) != 0
            let isLoopback = (flags & IFF_LOOPBACK) != 0
            if isUp && !isLoopback, let addr = iface.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET) {
                var hostname = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                if getnameinfo(addr, socklen_t(addr.pointee.sa_len), &hostname, socklen_t(hostname.count), nil, 0, NI_NUMERICHOST) == 0 {
                    let ip = String(cString: hostname)
                    let name = String(cString: iface.ifa_name)
                    if !ip.hasPrefix("169.254.") {
                        result.append(HostInterfaceAddress(name: name, ip: ip))
                    }
                }
            }
            cursor = iface.ifa_next
        }
        result.sort { lhs, rhs in
            let lPri = lhs.name.hasPrefix("en") ? 0 : (lhs.name.hasPrefix("utun") ? 1 : 2)
            let rPri = rhs.name.hasPrefix("en") ? 0 : (rhs.name.hasPrefix("utun") ? 1 : 2)
            if lPri != rPri { return lPri < rPri }
            return lhs.ip < rhs.ip
        }
        return result
    }
}

private final class MacClientSession {
    private let connection: NWConnection
    private let queue: DispatchQueue
    private let secretProvider: () -> String
    private let displayProvider: () -> (CGDirectDisplayID?, (UInt16, UInt16)?)
    private let shareDirProvider: () -> URL
    private let defaultFps: Int
    private let defaultBitrateKbps: Int
    private let onStateChange: (String?, Int, String?) -> Void
    private let onClosed: (MacClientSession) -> Void

    private let capture = MacScreenCapture()
    private let encoder = MacVideoEncoder()
    private let injector = MacInputInjector()
    private var fileShare: MacFileShareSession?

    private var recvBuffer = Data()
    private var nonce = Data(count: 32)
    private var authenticated = false
    private var closed = false
    private var activeFps: Int = 120
    private let inFlightLock = NSLock()
    private var inFlightVideoFrames = 0
    private let maxInFlightVideoFrames = 5
    private var frameCountWindow = 0
    private var lastFpsTick = DispatchTime.now()
    private var clipboardTimer: DispatchSourceTimer?

    private var peerLabel: String {
        switch connection.endpoint {
        case let .hostPort(host, _):
            return "\(host)"
        default:
            return "远程主机"
        }
    }

    init(
        connection: NWConnection,
        queue: DispatchQueue,
        secretProvider: @escaping () -> String,
        displayProvider: @escaping () -> (CGDirectDisplayID?, (UInt16, UInt16)?),
        shareDirProvider: @escaping () -> URL,
        defaultFps: Int,
        defaultBitrateKbps: Int,
        onStateChange: @escaping (String?, Int, String?) -> Void,
        onClosed: @escaping (MacClientSession) -> Void
    ) {
        self.connection = connection
        self.queue = queue
        self.secretProvider = secretProvider
        self.displayProvider = displayProvider
        self.shareDirProvider = shareDirProvider
        self.defaultFps = defaultFps
        self.defaultBitrateKbps = defaultBitrateKbps
        self.activeFps = defaultFps
        self.onStateChange = onStateChange
        self.onClosed = onClosed
        self.fileShare = MacFileShareSession(
            shareDirProvider: shareDirProvider,
            sendControl: { [weak self] msg in
                self?.queue.async { [weak self] in self?.send(msg) }
            },
            sendBulk: { [weak self] msg, done in
                guard let self else { done(); return }
                self.queue.async { [weak self] in
                    guard let self, !self.closed else { done(); return }
                    let data = msg.encodeFramed()
                    guard !data.isEmpty else { done(); return }
                    self.connection.send(content: data, completion: .contentProcessed { [weak self] err in
                        if err != nil { self?.close() }
                        done()
                    })
                }
            }
        )
    }

    func start() {
        var bytes = [UInt8](repeating: 0, count: 32)
        _ = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        nonce = Data(bytes)

        connection.stateUpdateHandler = { [weak self] state in
            guard let self else { return }
            switch state {
            case .ready:
                let (dispId, prefSize) = self.displayProvider()
                let (w, h) = MacScreenCapture.captureSize(for: dispId, preferred: prefSize)
                self.send(.authChallenge(
                    version: MacProto.protocolVersion,
                    nonce: self.nonce,
                    hostOs: .macOS,
                    width: w,
                    height: h
                ))
                self.receiveNext()
            case .failed, .cancelled:
                self.close()
            default:
                break
            }
        }
        connection.start(queue: queue)
    }

    func updateQuality(fps: Int, bitrateKbps: Int) {
        guard authenticated, !closed else { return }
        activeFps = fps
        encoder.configure(fps: fps, bitrateKbps: bitrateKbps)
        capture.updateFps(fps)
        encoder.requestKeyframe()
    }

    func reconfigureDisplay(targetDisplayID: CGDirectDisplayID?, preferredPixelSize: (UInt16, UInt16)?) {
        guard authenticated, !closed else { return }
        capture.stop()
        encoder.requestKeyframe()
        let fps = activeFps
        Task { [weak self] in
            guard let self else { return }
            do {
                let (w, h, actualId) = try await self.capture.start(
                    fps: fps,
                    targetDisplayID: targetDisplayID,
                    preferredPixelSize: preferredPixelSize
                )
                self.injector.updateVideoSize(width: w, height: h, displayID: actualId)
                self.encoder.requestKeyframe()
            } catch {
                self.onStateChange(nil, 0, "切换虚拟屏失败: \(error.localizedDescription)")
            }
        }
    }

    func close() {
        guard !closed else { return }
        closed = true
        clipboardTimer?.cancel()
        clipboardTimer = nil
        fileShare?.close()
        fileShare = nil
        capture.stop()
        encoder.stop()
        injector.releaseAll()
        connection.stateUpdateHandler = nil
        connection.cancel()
        onClosed(self)
    }

    private func receiveNext() {
        guard !closed else { return }
        connection.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] content, _, isComplete, error in
            guard let self, !self.closed else { return }
            if let data = content, !data.isEmpty {
                self.recvBuffer.append(data)
                self.drainFrames()
            }
            if isComplete || error != nil {
                self.close()
                return
            }
            self.receiveNext()
        }
    }

    private func drainFrames() {
        while recvBuffer.count >= 4 {
            let b0 = UInt32(recvBuffer[recvBuffer.startIndex])
            let b1 = UInt32(recvBuffer[recvBuffer.startIndex + 1])
            let b2 = UInt32(recvBuffer[recvBuffer.startIndex + 2])
            let b3 = UInt32(recvBuffer[recvBuffer.startIndex + 3])
            let frameLen = Int((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
            if frameLen <= 0 || frameLen > MacProto.maxFrameLen {
                close()
                return
            }
            guard recvBuffer.count >= 4 + frameLen else { return }
            let payloadStart = recvBuffer.index(recvBuffer.startIndex, offsetBy: 4)
            let payloadEnd = recvBuffer.index(payloadStart, offsetBy: frameLen)
            let payload = Data(recvBuffer[payloadStart..<payloadEnd])
            recvBuffer.removeFirst(4 + frameLen)

            if let msg = MacIncomingMessage.decode(payload: payload) {
                handleMessage(msg)
            }
        }
    }

    private func handleMessage(_ message: MacIncomingMessage) {
        if !authenticated {
            guard case let .authResponse(hmac, _, _, targetFps, bitrateKbps, display, displayPrimary, windowMode) = message else {
                close()
                return
            }
            let secret = secretProvider()
            let ok = MacProto.verifyAuthHMAC(
                secret: secret,
                nonce: nonce,
                provided: hmac,
                display: display,
                displayPrimary: displayPrimary,
                fps: targetFps,
                windowMode: windowMode
            )
            if !ok {
                let (w, h) = MacScreenCapture.mainDisplayCaptureSize()
                send(.authResult(ok: false, serverUdpPort: 0, codec: .h264, width: w, height: h, sessionToken: 0))
                queue.asyncAfter(deadline: .now() + 0.1) { [weak self] in self?.close() }
                return
            }
            if windowMode {
                send(.windowUnavailable)
                queue.asyncAfter(deadline: .now() + 0.1) { [weak self] in self?.close() }
                return
            }
            if display != nil {
                send(.displayUnavailable)
                queue.asyncAfter(deadline: .now() + 0.1) { [weak self] in self?.close() }
                return
            }

            authenticated = true
            let fps = targetFps > 0 ? Int(targetFps) : defaultFps
            let bitrate = bitrateKbps > 0 ? Int(bitrateKbps) : defaultBitrateKbps
            startStreaming(fps: fps, bitrateKbps: bitrate)
            return
        }

        switch message {
        case let .ping(clientTsUs):
            let serverUs = UInt64(Date().timeIntervalSince1970 * 1_000_000.0)
            send(.pong(clientTsUs: clientTsUs, serverTsUs: serverUs))
        case let .videoControl(action, _, fps, bitrateKbps):
            switch action {
            case .requestKeyFrame:
                encoder.requestKeyframe()
            case .updateConfig:
                let effFps = fps > 0 ? Int(fps) : defaultFps
                let effBr = bitrateKbps > 0 ? Int(bitrateKbps) : defaultBitrateKbps
                encoder.configure(fps: effFps, bitrateKbps: effBr)
                capture.updateFps(effFps)
                encoder.requestKeyframe()
            case .setTransportTcp, .setTransportUdp:
                encoder.requestKeyframe()
            }
        case let .audioControl(enabled):
            capture.setAudioEnabled(enabled)
        case let .mouseMoveRelative(dx, dy):
            injector.mouseMoveRelative(dx: dx, dy: dy)
        case let .mouseMoveAbsolute(x, y):
            injector.mouseMoveAbsolute(x: x, y: y)
        case let .mouseButton(button, down):
            injector.mouseButton(button, down: down)
        case let .mouseWheel(dx, dy):
            injector.mouseWheel(dx: dx, dy: dy)
        case let .keyEvent(usbHid, down):
            injector.keyEvent(usbHid: usbHid, down: down)
        case let .clipboardText(text):
            injector.setClipboardText(text)
        case let .clipboardImage(data):
            injector.setClipboardImage(data)
        case .fileListRequest, .fileDownloadRequest, .fileOffer, .fileChunk, .fileComplete, .fileAck, .fileCancel:
            fileShare?.handle(message)
        case .authResponse, .unsupported:
            break
        }
    }

    private func currentInFlightVideo() -> Int {
        inFlightLock.lock()
        let v = inFlightVideoFrames
        inFlightLock.unlock()
        return v
    }

    private func adjustInFlightVideo(_ delta: Int) {
        inFlightLock.lock()
        inFlightVideoFrames = max(0, inFlightVideoFrames + delta)
        inFlightLock.unlock()
    }

    private func startStreaming(fps: Int, bitrateKbps: Int) {
        activeFps = fps
        encoder.configure(fps: fps, bitrateKbps: bitrateKbps)
        encoder.canStartEncode = { [weak self] in
            guard let self, !self.closed else { return false }
            return self.currentInFlightVideo() < self.maxInFlightVideoFrames
        }
        encoder.onEncodedFrame = { [weak self] encoded in
            guard let self else { return }
            self.queue.async { [weak self] in
                guard let self, !self.closed else { return }
                self.adjustInFlightVideo(1)
                let flags: UInt8 = encoded.isKeyframe ? MacProto.videoFlagKeyframe : 0
                let packet = MacOutgoingMessage.videoFrameTcp(
                    frameId: encoded.frameId,
                    codec: encoded.codec,
                    flags: flags,
                    ptsUs: encoded.ptsUs,
                    data: encoded.data
                ).encodeFramed()
                self.connection.send(content: packet, completion: .contentProcessed { [weak self] err in
                    guard let self else { return }
                    self.adjustInFlightVideo(-1)
                    if err != nil {
                        self.close()
                    } else {
                        self.encoder.drainIfReady()
                    }
                })
                self.trackFps()
            }
        }

        capture.onVideoFrame = { [weak self] pixelBuffer, ptsUs in
            guard let self, !self.closed else { return }
            self.encoder.submit(pixelBuffer: pixelBuffer, ptsUs: ptsUs)
        }
        capture.onAudioChunk = { [weak self] chunk in
            guard let self else { return }
            self.queue.async { [weak self] in
                guard let self, !self.closed else { return }
                self.send(.audioFrame(
                    seq: chunk.seq,
                    codec: .pcm16Le,
                    sampleRate: chunk.sampleRate,
                    channels: chunk.channels,
                    ptsUs: chunk.ptsUs,
                    data: chunk.data
                ))
            }
        }
        capture.onStreamError = { [weak self] err in
            guard let self else { return }
            self.onStateChange(nil, 0, "录屏中断: \(err.localizedDescription)")
            self.queue.async { [weak self] in self?.close() }
        }

        let (targetDisplayID, preferredPixels) = displayProvider()
        Task { [weak self] in
            guard let self else { return }
            do {
                let (w, h, actualDisplayID) = try await self.capture.start(
                    fps: fps,
                    targetDisplayID: targetDisplayID,
                    preferredPixelSize: preferredPixels
                )
                self.injector.updateVideoSize(width: w, height: h, displayID: actualDisplayID)
                self.injector.resetClipboardTracking()
                var token: UInt64 = 0
                _ = SecRandomCopyBytes(kSecRandomDefault, MemoryLayout<UInt64>.size, &token)
                if token == 0 { token = 1 }
                self.queue.async { [weak self] in
                    guard let self, !self.closed else { return }
                    self.send(.authResult(
                        ok: true,
                        serverUdpPort: 0,
                        codec: .h264,
                        width: w,
                        height: h,
                        sessionToken: token
                    ))
                    self.onStateChange(self.peerLabel, 0, nil)
                    self.startClipboardPolling()
                }
            } catch {
                self.onStateChange(nil, 0, "请授予屏幕录制权限: \(error.localizedDescription)")
                self.queue.async { [weak self] in self?.close() }
            }
        }
    }

    private func startClipboardPolling() {
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 0.4, repeating: 0.35)
        timer.setEventHandler { [weak self] in
            guard let self, !self.closed else { return }
            self.injector.pollClipboard { [weak self] update in
                guard let self else { return }
                self.queue.async { [weak self] in
                    guard let self, !self.closed else { return }
                    switch update {
                    case let .text(text):
                        self.send(.clipboardText(text))
                    case let .image(png):
                        self.send(.clipboardImage(png))
                    }
                }
            }
        }
        timer.resume()
        clipboardTimer = timer
    }

    private func trackFps() {
        frameCountWindow += 1
        let now = DispatchTime.now()
        let elapsedNs = now.uptimeNanoseconds - lastFpsTick.uptimeNanoseconds
        if elapsedNs >= 1_000_000_000 {
            let fps = Int((Double(frameCountWindow) * 1_000_000_000.0 / Double(elapsedNs)).rounded())
            frameCountWindow = 0
            lastFpsTick = now
            onStateChange(peerLabel, fps, nil)
        }
    }

    private func send(_ msg: MacOutgoingMessage) {
        guard !closed else { return }
        let data = msg.encodeFramed()
        connection.send(content: data, completion: .contentProcessed { [weak self] err in
            if err != nil {
                self?.close()
            }
        })
    }
}
