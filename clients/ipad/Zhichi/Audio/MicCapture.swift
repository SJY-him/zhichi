import AVFoundation
import Foundation

/// Deterministic, zero-blackbox resampler from any hardware `AVAudioPCMBuffer`
/// (Float32 or Int16, planar or interleaved, any sample rate/channel count)
/// to 48 kHz mono Int16LE PCM.
private final class MicResampler: @unchecked Sendable {
    private let targetRate: Double = 48_000
    private var lastSample: Float = 0
    private var hasLast = false
    private var phase: Double = 0
    private var lastSourceRate: Double = 0

    func reset() {
        lastSample = 0
        hasLast = false
        phase = 0
        lastSourceRate = 0
    }

    func convert(_ buffer: AVAudioPCMBuffer) -> Data? {
        let frameCount = Int(buffer.frameLength)
        let format = buffer.format
        let srcRate = format.sampleRate
        let channels = Int(format.channelCount)
        guard frameCount > 0, srcRate > 0, channels > 0 else { return nil }

        // Extract channel 0 as normalized Float32 samples (avoids multi-mic phase cancellation).
        var src = [Float](repeating: 0, count: frameCount)
        if let floatChannels = buffer.floatChannelData {
            if format.isInterleaved {
                let ptr = floatChannels[0]
                for i in 0..<frameCount {
                    src[i] = ptr[i * channels]
                }
            } else {
                let ptr = floatChannels[0]
                for i in 0..<frameCount {
                    src[i] = ptr[i]
                }
            }
        } else if let int16Channels = buffer.int16ChannelData {
            let scale: Float = 1.0 / 32768.0
            let ptr = int16Channels[0]
            if format.isInterleaved {
                for i in 0..<frameCount {
                    src[i] = Float(ptr[i * channels]) * scale
                }
            } else {
                for i in 0..<frameCount {
                    src[i] = Float(ptr[i]) * scale
                }
            }
        } else {
            return nil
        }

        // Fast path: already 48 kHz
        if abs(srcRate - targetRate) < 1.0 {
            var out = Data(count: frameCount * 2)
            out.withUnsafeMutableBytes { raw in
                guard let dst = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
                for i in 0..<frameCount {
                    let s = Self.floatToInt16(src[i])
                    let bits = UInt16(bitPattern: s)
                    dst[i * 2] = UInt8(truncatingIfNeeded: bits)
                    dst[i * 2 + 1] = UInt8(truncatingIfNeeded: bits >> 8)
                }
            }
            lastSample = src[frameCount - 1]
            hasLast = true
            lastSourceRate = srcRate
            phase = 0
            return out
        }

        // General path: continuous-phase linear interpolation resampling to 48 kHz
        if abs(srcRate - lastSourceRate) >= 1.0 {
            phase = 0
            hasLast = false
            lastSourceRate = srcRate
        }

        let step = srcRate / targetRate
        let prev = hasLast ? lastSample : src[0]
        var samples: [Int16] = []
        samples.reserveCapacity(Int(ceil(Double(frameCount) * targetRate / srcRate)) + 4)

        var pos = phase
        let limit = Double(frameCount)
        while pos < limit {
            let idx = Int(floor(pos))
            let frac = Float(pos - Double(idx))
            let a: Float
            let b: Float
            if idx <= 0 {
                a = prev
                b = src[0]
            } else if idx < frameCount {
                a = src[idx - 1]
                b = src[idx]
            } else {
                a = src[frameCount - 1]
                b = src[frameCount - 1]
            }
            samples.append(Self.floatToInt16(a + (b - a) * frac))
            pos += step
        }

        phase = pos - limit
        lastSample = src[frameCount - 1]
        hasLast = true

        var out = Data(count: samples.count * 2)
        out.withUnsafeMutableBytes { raw in
            guard let dst = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            for i in 0..<samples.count {
                let bits = UInt16(bitPattern: samples[i])
                dst[i * 2] = UInt8(truncatingIfNeeded: bits)
                dst[i * 2 + 1] = UInt8(truncatingIfNeeded: bits >> 8)
            }
        }
        return out
    }

    @inline(__always)
    private static func floatToInt16(_ v: Float) -> Int16 {
        let clamped = max(-1.0, min(1.0, v))
        let scaled = (clamped * 32767.0).rounded()
        return Int16(max(-32768.0, min(32767.0, scaled)))
    }
}

/// Independent low-latency iPad microphone capture engine.
/// Never touches `ZhichiAudioPlayer`'s playback graph and avoids fragile VPIO node overrides,
/// relying on `AVAudioSession` `.playAndRecord` + `.videoChat` for full-volume speaker playback
/// and system echo suppression.
final class ZhichiMicCapture: @unchecked Sendable {
    typealias FrameHandler = @Sendable (UInt32, UInt64, Data) -> Void

    private let session = ZhichiAudioSession.shared
    private let player: ZhichiAudioPlayer
    private var engine: AVAudioEngine?
    private var observers: [NSObjectProtocol] = []
    private var configurationObserver: NSObjectProtocol?
    private var onFrame: FrameHandler?
    private var onFailure: (@Sendable () -> Void)?
    private var interrupted = false
    private var routeIDs: [String] = []
    private var sampleRate: Double = 0
    private var generation: UInt64 = 0
    private var sequence: UInt32 = 0
    private var pcm = Data()

    init(player: ZhichiAudioPlayer) {
        self.player = player
    }

    func start(onFrame: @escaping FrameHandler, onFailure: @escaping @Sendable () -> Void) throws {
        try session.queue.sync {
            guard self.onFrame == nil else { return }
            self.onFrame = onFrame
            self.onFailure = onFailure
            sequence = 0
            pcm.removeAll(keepingCapacity: true)
            do {
                try session.setMicActive(true)
                player.rebindAfterSessionChange()
                try startEngine()
                observeSession()
            } catch {
                stopOnQueue()
                throw error
            }
        }
    }

    func stop() {
        session.queue.async { self.stopOnQueue() }
    }

    private func startEngine() throws {
        let engine = AVAudioEngine()
        let input = engine.inputNode
        let current = generation
        let resampler = MicResampler()

        // Pass format: nil so CoreAudio always delivers the true active hardware input format
        // without failing or delivering silence after Bluetooth/headset/speaker route changes.
        // Convert synchronously inside the tap callback before CoreAudio can reuse the buffer.
        input.installTap(onBus: 0, bufferSize: 1024, format: nil) { [weak self] buffer, _ in
            guard let bytes = resampler.convert(buffer), !bytes.isEmpty else { return }
            self?.session.queue.async { [weak self] in
                guard let self, self.generation == current else { return }
                self.append(bytes)
            }
        }

        self.engine = engine
        engine.prepare()
        try engine.start()

        let audio = AVAudioSession.sharedInstance()
        routeIDs = Self.routeIDs(for: audio)
        sampleRate = audio.sampleRate
        configurationObserver = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [weak self] _ in
            self?.session.queue.async { [weak self] in
                guard let self, self.generation == current else { return }
                self.scheduleRecovery()
            }
        }
    }

    private func append(_ bytes: Data) {
        pcm.append(bytes)
        let frameBytes = 960 * MemoryLayout<Int16>.size
        while pcm.count >= frameBytes {
            let ptsUs = UInt64(sequence) * 20_000
            onFrame?(sequence, ptsUs, Data(pcm.prefix(frameBytes)))
            pcm.removeFirst(frameBytes)
            sequence &+= 1
        }
    }

    private func stopEngine() {
        generation &+= 1
        if let observer = configurationObserver {
            NotificationCenter.default.removeObserver(observer)
            configurationObserver = nil
        }
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        engine = nil
        pcm.removeAll(keepingCapacity: true)
    }

    private func stopOnQueue() {
        guard onFrame != nil else { return }
        for token in observers { NotificationCenter.default.removeObserver(token) }
        observers.removeAll()
        onFrame = nil
        onFailure = nil
        interrupted = false
        stopEngine()
        try? session.setMicActive(false)
        player.rebindAfterSessionChange()
    }

    private func fail() {
        let notify = onFailure
        stopOnQueue()
        notify?()
    }

    private func scheduleRecovery() {
        guard onFrame != nil, !interrupted else { return }
        let current = generation
        session.queue.asyncAfter(deadline: .now() + .milliseconds(180)) { [weak self] in
            guard let self, self.generation == current, !self.interrupted else { return }
            self.stopEngine()
            do {
                try self.session.activate()
                self.player.rebindAfterSessionChange()
                try self.startEngine()
            } catch {
                self.fail()
            }
        }
    }

    private static func routeIDs(for audio: AVAudioSession) -> [String] {
        let route = audio.currentRoute
        return (route.inputs + route.outputs).map { $0.uid }
    }

    private func routeChanged() {
        let audio = AVAudioSession.sharedInstance()
        guard engine?.isRunning != true || routeIDs != Self.routeIDs(for: audio)
                || sampleRate != audio.sampleRate else { return }
        scheduleRecovery()
    }

    private func observeSession() {
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: AVAudioSession.routeChangeNotification,
                                        object: nil, queue: nil) { [weak self] _ in
            self?.session.queue.async { [weak self] in self?.routeChanged() }
        })
        observers.append(nc.addObserver(forName: AVAudioSession.interruptionNotification,
                                        object: nil, queue: nil) { [weak self] note in
            guard let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                  let type = AVAudioSession.InterruptionType(rawValue: raw) else { return }
            self?.session.queue.async { [weak self] in
                guard let self, self.onFrame != nil else { return }
                self.interrupted = type == .began
                if self.interrupted {
                    self.stopEngine()
                } else {
                    self.scheduleRecovery()
                }
            }
        })
    }
}
