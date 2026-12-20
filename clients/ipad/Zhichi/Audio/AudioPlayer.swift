import AVFoundation
import Foundation
import os

/// Lock-protected stereo Float32 ring buffer with jitter pre-buffering and click-free fade-out.
/// Designed for real-time CoreAudio pull callbacks (`AVAudioSourceNode`) with zero allocations
/// on the audio render thread.
private final class StereoPcmRingBuffer: @unchecked Sendable {
    let capacity: Int
    let prebufferFrames: Int
    let maxLatencyFrames: Int
    let trimTargetFrames: Int

    private let leftBuf: UnsafeMutablePointer<Float>
    private let rightBuf: UnsafeMutablePointer<Float>
    private let lockPtr: UnsafeMutablePointer<os_unfair_lock>

    private var readIndex: Int = 0
    private var writeIndex: Int = 0
    private var count: Int = 0
    private var prebuffering: Bool = true
    private var active: Bool = false
    private var fadeInRemaining: Int = 0
    private var lastL: Float = 0
    private var lastR: Float = 0

    init(
        capacity: Int = 24_000,         // 500 ms @ 48 kHz
        prebufferFrames: Int = 2_880,   // 60 ms jitter pre-buffer (absorbs Win 15.6ms tick + Wi-Fi jitter)
        maxLatencyFrames: Int = 8_640,  // 180 ms upper latency bound
        trimTargetFrames: Int = 3_840   // 80 ms target when trimming bursts
    ) {
        self.capacity = capacity
        self.prebufferFrames = prebufferFrames
        self.maxLatencyFrames = maxLatencyFrames
        self.trimTargetFrames = trimTargetFrames

        self.leftBuf = .allocate(capacity: capacity)
        self.rightBuf = .allocate(capacity: capacity)
        self.leftBuf.initialize(repeating: 0, count: capacity)
        self.rightBuf.initialize(repeating: 0, count: capacity)

        self.lockPtr = .allocate(capacity: 1)
        self.lockPtr.initialize(to: os_unfair_lock())
    }

    deinit {
        leftBuf.deallocate()
        rightBuf.deallocate()
        lockPtr.deallocate()
    }

    func setActive(_ value: Bool) {
        os_unfair_lock_lock(lockPtr)
        active = value
        if !value {
            readIndex = 0
            writeIndex = 0
            count = 0
            prebuffering = true
            fadeInRemaining = 0
            lastL = 0
            lastR = 0
        }
        os_unfair_lock_unlock(lockPtr)
    }

    func reset() {
        os_unfair_lock_lock(lockPtr)
        readIndex = 0
        writeIndex = 0
        count = 0
        prebuffering = true
        fadeInRemaining = 0
        lastL = 0
        lastR = 0
        os_unfair_lock_unlock(lockPtr)
    }

    func writePcm16Le(data: Data, channels: Int) -> Bool {
        let ch = max(1, channels)
        let bytesPerFrame = ch * 2
        let frameCount = data.count / bytesPerFrame
        guard frameCount > 0 else { return false }

        let invScale: Float = 1.0 / 32768.0
        var accepted = false

        data.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }

            os_unfair_lock_lock(lockPtr)
            defer { os_unfair_lock_unlock(lockPtr) }
            guard active else { return }
            accepted = true

            // If incoming data would overflow capacity, drop oldest samples first.
            if frameCount >= capacity {
                readIndex = 0
                writeIndex = 0
                count = 0
            } else if count + frameCount > capacity {
                let drop = (count + frameCount) - capacity
                readIndex = (readIndex + drop) % capacity
                count -= drop
            }

            let cap = capacity
            var w = writeIndex
            if ch >= 2 {
                for i in 0..<frameCount {
                    let off = i * bytesPerFrame
                    let l = Int16(bitPattern: UInt16(base[off]) | (UInt16(base[off + 1]) << 8))
                    let r = Int16(bitPattern: UInt16(base[off + 2]) | (UInt16(base[off + 3]) << 8))
                    leftBuf[w] = Float(l) * invScale
                    rightBuf[w] = Float(r) * invScale
                    w += 1
                    if w == cap { w = 0 }
                }
            } else {
                for i in 0..<frameCount {
                    let off = i * 2
                    let m = Int16(bitPattern: UInt16(base[off]) | (UInt16(base[off + 1]) << 8))
                    let f = Float(m) * invScale
                    leftBuf[w] = f
                    rightBuf[w] = f
                    w += 1
                    if w == cap { w = 0 }
                }
            }
            writeIndex = w
            count += frameCount

            // Bound end-to-end latency on bursts without creating choppiness
            if count > maxLatencyFrames {
                let drop = count - trimTargetFrames
                readIndex = (readIndex + drop) % cap
                count -= drop
            }
        }
        return accepted
    }

    /// Real-time render callback: fills `outL` and `outR` with `frameCount` samples.
    func render(outL: UnsafeMutablePointer<Float>, outR: UnsafeMutablePointer<Float>?, frameCount: Int) {
        os_unfair_lock_lock(lockPtr)

        if !active || prebuffering {
            if !active || count < prebufferFrames {
                os_unfair_lock_unlock(lockPtr)
                memset(outL, 0, frameCount * MemoryLayout<Float>.size)
                if let outR {
                    memset(outR, 0, frameCount * MemoryLayout<Float>.size)
                }
                return
            }
            prebuffering = false
            fadeInRemaining = 64
        }

        let toRead = min(frameCount, count)
        let cap = capacity
        var r = readIndex
        var curL = lastL
        var curR = lastR

        if let outR {
            for i in 0..<toRead {
                var l = leftBuf[r]
                var rr = rightBuf[r]
                if fadeInRemaining > 0 {
                    let gain = Float(64 - fadeInRemaining + 1) / 64.0
                    l *= gain
                    rr *= gain
                    fadeInRemaining -= 1
                }
                outL[i] = l
                outR[i] = rr
                curL = l
                curR = rr
                r += 1
                if r == cap { r = 0 }
            }
        } else {
            for i in 0..<toRead {
                var l = leftBuf[r]
                if fadeInRemaining > 0 {
                    let gain = Float(64 - fadeInRemaining + 1) / 64.0
                    l *= gain
                    fadeInRemaining -= 1
                }
                outL[i] = l
                curL = l
                curR = l
                r += 1
                if r == cap { r = 0 }
            }
        }

        readIndex = r
        count -= toRead
        lastL = curL
        lastR = curR

        let underrun = toRead < frameCount
        if underrun {
            // Re-enter prebuffering so we wait for a smooth 60 ms cushion instead of stuttering
            prebuffering = true
            lastL = 0
            lastR = 0
        }

        os_unfair_lock_unlock(lockPtr)

        if underrun {
            // Smooth ~1.3 ms ramp down to zero to eliminate clicks/pops on underrun or pause
            let rem = frameCount - toRead
            let ramp = min(rem, 64)
            if ramp > 0 {
                let invRamp = 1.0 / Float(ramp)
                if let outR {
                    for j in 0..<ramp {
                        let g = 1.0 - Float(j + 1) * invRamp
                        outL[toRead + j] = curL * g
                        outR[toRead + j] = curR * g
                    }
                } else {
                    for j in 0..<ramp {
                        let g = 1.0 - Float(j + 1) * invRamp
                        outL[toRead + j] = curL * g
                    }
                }
            }
            if rem > ramp {
                let zeroStart = toRead + ramp
                let zeroCount = rem - ramp
                memset(outL.advanced(by: zeroStart), 0, zeroCount * MemoryLayout<Float>.size)
                if let outR {
                    memset(outR.advanced(by: zeroStart), 0, zeroCount * MemoryLayout<Float>.size)
                }
            }
        }
    }
}

/// Both engine graphs and every AVAudioSession mutation are serialized on this queue.
final class ZhichiAudioSession: @unchecked Sendable {
    static let shared = ZhichiAudioSession()
    let queue = DispatchQueue(label: "com.zhichi.audio.session", qos: .userInteractive)
    private(set) var micActive = false

    private init() {}

    func setMicActive(_ active: Bool) throws {
        dispatchPrecondition(condition: .onQueue(queue))
        micActive = active
        try activate()
    }

    func activate() throws {
        dispatchPrecondition(condition: .onQueue(queue))
        let session = AVAudioSession.sharedInstance()
        if micActive {
            try session.setCategory(.playAndRecord, mode: .videoChat,
                                    options: [.defaultToSpeaker, .allowBluetooth, .allowBluetoothA2DP, .mixWithOthers])
        } else {
            try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
        }
        try? session.setPreferredSampleRate(48_000)
        try? session.setPreferredIOBufferDuration(0.01)
        try? session.setAllowHapticsAndSystemSoundsDuringRecording(true)
        try session.setActive(true)
    }
}

/// Low-latency stereo 48 kHz PCM audio player backed by `AVAudioEngine` + `AVAudioSourceNode`.
/// Uses a real-time ring buffer with 60 ms jitter pre-buffering for completely glitch-free audio.
final class ZhichiAudioPlayer: @unchecked Sendable {
    private let queue = ZhichiAudioSession.shared.queue
    private let engine = AVAudioEngine()
    private let format: AVAudioFormat
    private let ringBuffer = StereoPcmRingBuffer()

    private var started = false
    private var enabled = true
    private var observers: [NSObjectProtocol] = []

    init() {
        self.format = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 48_000,
            channels: 2,
            interleaved: false
        )!

        attachPlayback(to: engine)
        observeSessionNotifications()
    }

    // During capture the voice-processing engine also renders game audio for echo cancellation.
    func attachPlayback(to engine: AVAudioEngine) {
        let ring = ringBuffer
        let sourceNode = AVAudioSourceNode(format: format) { _, _, frameCount, audioBufferList -> OSStatus in
            let frames = Int(frameCount)
            let abl = UnsafeMutableAudioBufferListPointer(audioBufferList)
            guard !abl.isEmpty else { return noErr }

            if abl.count >= 2,
               let ptrL = abl[0].mData?.assumingMemoryBound(to: Float.self),
               let ptrR = abl[1].mData?.assumingMemoryBound(to: Float.self) {
                ring.render(outL: ptrL, outR: ptrR, frameCount: frames)
            } else if let ptrL = abl[0].mData?.assumingMemoryBound(to: Float.self) {
                ring.render(outL: ptrL, outR: nil, frameCount: frames)
            }
            return noErr
        }

        engine.attach(sourceNode)
        engine.connect(sourceNode, to: engine.mainMixerNode, format: format)
    }

    /// Rebinds the playback engine cleanly after `AVAudioSession` switches between
    /// `.playback` and `.playAndRecord` (or after a hardware route change).
    func rebindAfterSessionChange() {
        dispatchPrecondition(condition: .onQueue(queue))
        engine.stop()
        ringBuffer.reset()
        if started && enabled {
            ensureRunningOnQueue()
        }
    }

    deinit {
        for obs in observers {
            NotificationCenter.default.removeObserver(obs)
        }
        engine.stop()
    }

    func setEnabled(_ value: Bool) {
        queue.async { [weak self] in
            guard let self else { return }
            self.enabled = value
            self.ringBuffer.setActive(self.started && value)
            if !value {
                if self.engine.isRunning {
                    self.engine.pause()
                }
            } else if self.started {
                self.configureAudioSession()
                self.ensureRunningOnQueue()
            }
        }
    }

    func start() {
        queue.async { [weak self] in
            guard let self else { return }
            self.started = true
            self.ringBuffer.setActive(self.enabled)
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
            self.ringBuffer.setActive(false)
            self.engine.stop()
        }
    }

    func enqueuePcm16Le(data: Data, sampleRate: UInt32, channels: UInt8) {
        // Fast path: write straight into the lock-protected ring buffer from caller's net queue
        // without bouncing through another serial GCD queue (avoids extra scheduling jitter).
        guard ringBuffer.writePcm16Le(data: data, channels: Int(channels)) else { return }
        _ = sampleRate

        queue.async { [weak self] in
            guard let self, self.started, self.enabled else { return }
            self.ensureRunningOnQueue()
        }
    }

    private func configureAudioSession() {
        try? ZhichiAudioSession.shared.activate()
    }

    private func ensureRunningOnQueue() {
        guard !engine.isRunning else { return }
        engine.prepare()
        try? engine.start()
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
                        self.ringBuffer.reset()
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
                        self.engine.stop()
                        self.ringBuffer.reset()
                        self.configureAudioSession()
                        self.ensureRunningOnQueue()
                    }
                }
            }
        )
        observers.append(
            nc.addObserver(forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil) { [weak self] _ in
                guard let self else { return }
                self.queue.async {
                    if self.started && self.enabled {
                        self.ringBuffer.reset()
                        self.ensureRunningOnQueue()
                    }
                }
            }
        )
    }
}
