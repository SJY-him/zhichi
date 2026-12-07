import AVFAudio
import Foundation

/// Low-latency stereo 48 kHz PCM audio player backed by `AVAudioEngine` + `AVAudioPlayerNode`.
/// Keeps playback smooth with bounded jitter buffering and auto-recovers across route changes.
final class ZhichiAudioPlayer {
    private let queue = DispatchQueue(label: "com.zhichi.audio.player", qos: .userInteractive)
    private let engine = AVAudioEngine()
    private let playerNode = AVAudioPlayerNode()
    private let format: AVAudioFormat

    private var started = false
    private var enabled = true
    private var activeSampleRate: Double = 48_000
    private var pendingBuffers = 0
    private let maxPendingBuffers = 8 // cap at ~160 ms to prevent latency drift
    private var observers: [NSObjectProtocol] = []

    init() {
        self.format = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 48_000,
            channels: 2,
            interleaved: false
        )!
        engine.attach(playerNode)
        engine.connect(playerNode, to: engine.mainMixerNode, format: format)
        observeSessionNotifications()
    }

    deinit {
        for obs in observers {
            NotificationCenter.default.removeObserver(obs)
        }
        stop()
    }

    func setEnabled(_ value: Bool) {
        queue.async { [weak self] in
            guard let self else { return }
            self.enabled = value
            if !value {
                self.playerNode.stop()
                self.pendingBuffers = 0
            } else if self.started {
                self.ensureRunningOnQueue()
            }
        }
    }

    func start() {
        queue.async { [weak self] in
            guard let self else { return }
            self.started = true
            self.configureAudioSession()
            if self.enabled {
                self.ensureRunningOnQueue()
            }
        }
    }

    func stop() {
        queue.async { [weak self] in
            guard let self else { return }
            self.started = false
            self.playerNode.stop()
            self.engine.stop()
            self.pendingBuffers = 0
        }
    }

    func enqueuePcm16Le(data: Data, sampleRate: UInt32, channels: UInt8) {
        queue.async { [weak self] in
            guard let self, self.started, self.enabled else { return }
            let ch = max(1, Int(channels))
            let bytesPerFrame = ch * 2
            let frameCount = data.count / bytesPerFrame
            guard frameCount > 0 else { return }

            if self.pendingBuffers >= self.maxPendingBuffers {
                // Drop oldest/excess burst instead of accumulating audio lag
                return
            }

            if !self.engine.isRunning {
                self.ensureRunningOnQueue()
            }
            if !self.playerNode.isPlaying {
                self.playerNode.play()
            }

            guard let buffer = AVAudioPCMBuffer(
                pcmFormat: self.format,
                frameCapacity: AVAudioFrameCount(frameCount)
            ) else { return }
            buffer.frameLength = AVAudioFrameCount(frameCount)

            guard let leftPtr = buffer.floatChannelData?[0],
                  let rightPtr = buffer.floatChannelData?[1] else { return }

            let invScale: Float = 1.0 / 32768.0
            data.withUnsafeBytes { rawBuf in
                guard let base = rawBuf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
                if ch >= 2 {
                    for i in 0..<frameCount {
                        let off = i * bytesPerFrame
                        let l = Int16(bitPattern: UInt16(base[off]) | (UInt16(base[off + 1]) << 8))
                        let r = Int16(bitPattern: UInt16(base[off + 2]) | (UInt16(base[off + 3]) << 8))
                        leftPtr[i] = Float(l) * invScale
                        rightPtr[i] = Float(r) * invScale
                    }
                } else {
                    for i in 0..<frameCount {
                        let off = i * 2
                        let m = Int16(bitPattern: UInt16(base[off]) | (UInt16(base[off + 1]) << 8))
                        let f = Float(m) * invScale
                        leftPtr[i] = f
                        rightPtr[i] = f
                    }
                }
            }

            self.pendingBuffers += 1
            self.playerNode.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
                self?.queue.async {
                    guard let self else { return }
                    self.pendingBuffers = max(0, self.pendingBuffers - 1)
                }
            }
            _ = sampleRate
        }
    }

    private func configureAudioSession() {
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
        try? session.setPreferredSampleRate(activeSampleRate)
        try? session.setPreferredIOBufferDuration(0.01)
        try? session.setActive(true)
    }

    private func ensureRunningOnQueue() {
        if !engine.isRunning {
            engine.prepare()
            try? engine.start()
        }
        if engine.isRunning && !playerNode.isPlaying {
            playerNode.play()
        }
    }

    private func observeSessionNotifications() {
        let nc = NotificationCenter.default
        observers.append(
            nc.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { [weak self] n in
                guard let self,
                      let info = n.userInfo,
                      let typeRaw = info[AVAudioSessionInterruptionTypeKey] as? UInt,
                      let type = AVAudioSession.InterruptionType(rawValue: typeRaw) else { return }
                self.queue.async {
                    if type == .ended && self.started && self.enabled {
                        self.configureAudioSession()
                        self.ensureRunningOnQueue()
                    }
                }
            }
        )
        observers.append(
            nc.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { [weak self] _ in
                guard let self else { return }
                self.queue.async {
                    if self.started && self.enabled {
                        self.ensureRunningOnQueue()
                    }
                }
            }
        )
    }
}
