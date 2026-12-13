import AVFoundation
import Foundation

private enum CaptureError: Error {
    case invalidFormat
    case conversion
}

/// One converter per tap. AVAudioConverter pulls each hardware buffer exactly once.
private final class MicConverter: @unchecked Sendable {
    private let converter: AVAudioConverter
    private let target: AVAudioFormat
    private var pending: AVAudioPCMBuffer?
    private var output: AVAudioPCMBuffer?

    init(input: AVAudioFormat) throws {
        guard input.channelCount > 0, input.sampleRate > 0,
              let mono = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 48_000,
                                       channels: 1, interleaved: true),
              let converter = AVAudioConverter(from: input, to: mono) else {
            throw CaptureError.invalidFormat
        }
        self.converter = converter
        target = mono
    }

    func convert(_ input: AVAudioPCMBuffer) throws -> Data {
        guard input.format.sampleRate > 0, input.format.channelCount > 0 else {
            throw CaptureError.invalidFormat
        }
        let capacity = AVAudioFrameCount(ceil(Double(input.frameLength) * 48_000 / input.format.sampleRate)) + 256
        if (output?.frameCapacity ?? 0) < capacity {
            output = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: capacity)
        }
        guard let output else { throw CaptureError.conversion }
        output.frameLength = 0
        pending = input
        defer { pending = nil }
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { [self] _, status in
            guard let buffer = pending else {
                status.pointee = .noDataNow
                return nil
            }
            pending = nil
            status.pointee = .haveData
            return buffer
        }
        guard status != .error, let samples = output.int16ChannelData else {
            throw CaptureError.conversion
        }
        return Data(bytes: samples[0], count: Int(output.frameLength) * 2)
    }
}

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

    // Called from the session's network queue. Never block the tap on network or UI work.
    func start(onFrame: @escaping FrameHandler, onFailure: @escaping @Sendable () -> Void) throws {
        try session.queue.sync {
            guard self.onFrame == nil else { return }
            self.onFrame = onFrame
            self.onFailure = onFailure
            sequence = 0
            player.pauseForMic()
            do {
                try session.setMicActive(true)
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
        try? input.setVoiceProcessingEnabled(true)
        let format = input.outputFormat(forBus: 0)
        let converter = try MicConverter(input: format)
        player.attachPlayback(to: engine)
        let current = generation
        input.installTap(onBus: 0, bufferSize: 960, format: format) { [weak self] buffer, _ in
            let bytes = try? converter.convert(buffer)
            self?.session.queue.async { [weak self] in
                guard let self, self.generation == current else { return }
                guard let bytes else {
                    self.fail()
                    return
                }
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
        player.resumeAfterMic()
    }

    private func fail() {
        let notify = onFailure
        stopOnQueue()
        notify?()
    }

    private func scheduleRecovery() {
        guard onFrame != nil, !interrupted else { return }
        let current = generation
        // Route and engine notifications often arrive together. Rebuild only once per graph.
        session.queue.asyncAfter(deadline: .now() + .milliseconds(150)) { [weak self] in
            guard let self, self.generation == current, !self.interrupted else { return }
            self.stopEngine()
            do {
                try self.session.activate()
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
                                        object: nil, queue: nil) { [weak self] note in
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
