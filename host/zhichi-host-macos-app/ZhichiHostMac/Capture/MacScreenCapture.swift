import AppKit
import AudioToolbox
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

struct CapturedAudioChunk {
    let seq: UInt32
    let sampleRate: UInt32
    let channels: UInt8
    let ptsUs: UInt64
    let data: Data
}

/// Captures the main macOS display (NV12) and native system audio (48 kHz stereo PCM16LE)
/// via ScreenCaptureKit without requiring any third-party virtual audio driver.
final class MacScreenCapture: NSObject, SCStreamOutput, SCStreamDelegate {
    private let videoQueue = DispatchQueue(label: "com.zhichi.mac.capture.video", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "com.zhichi.mac.capture.audio", qos: .userInteractive)
    private var stream: SCStream?
    private var audioEnabled = true
    private var audioSeq: UInt32 = 0
    private var audioAccumulator = Data()
    private var startTimeNs: UInt64 = DispatchTime.now().uptimeNanoseconds

    private(set) var captureWidth: UInt16 = 1920
    private(set) var captureHeight: UInt16 = 1080

    var onVideoFrame: ((CVPixelBuffer, UInt64) -> Void)?
    var onAudioChunk: ((CapturedAudioChunk) -> Void)?
    var onStreamError: ((Error) -> Void)?

    static func captureSize(for displayID: CGDirectDisplayID? = nil, preferred: (UInt16, UInt16)? = nil) -> (UInt16, UInt16) {
        if let preferred, preferred.0 >= 640, preferred.1 >= 480 {
            return clampEvenSize(width: Int(preferred.0), height: Int(preferred.1))
        }
        let targetId = displayID ?? CGMainDisplayID()
        let bounds = CGDisplayBounds(targetId)
        let mode = CGDisplayCopyDisplayMode(targetId)
        let backingScale = NSScreen.screens
            .first(where: { ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID) == targetId })?
            .backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1.0
        let scaledW = Int((bounds.width * backingScale).rounded())
        let scaledH = Int((bounds.height * backingScale).rounded())
        let rawW = max(Int(mode?.pixelWidth ?? 0), scaledW, Int(bounds.width))
        let rawH = max(Int(mode?.pixelHeight ?? 0), scaledH, Int(bounds.height))
        return clampEvenSize(width: rawW, height: rawH)
    }

    static func mainDisplayCaptureSize() -> (UInt16, UInt16) {
        captureSize(for: nil, preferred: nil)
    }

    private static func clampEvenSize(width: Int, height: Int) -> (UInt16, UInt16) {
        let maxW = 3840.0
        let maxH = 2400.0
        let w = Double(max(640, width))
        let h = Double(max(480, height))
        let scale = min(1.0, min(maxW / w, maxH / h))
        let outW = max(640, Int((w * scale).rounded(.down)) & ~1)
        let outH = max(480, Int((h * scale).rounded(.down)) & ~1)
        return (UInt16(outW), UInt16(outH))
    }

    func setAudioEnabled(_ enabled: Bool) {
        audioQueue.async { [weak self] in
            self?.audioEnabled = enabled
            if !enabled {
                self?.audioAccumulator.removeAll(keepingCapacity: true)
            }
        }
    }

    func start(
        fps: Int,
        targetDisplayID: CGDirectDisplayID? = nil,
        preferredPixelSize: (UInt16, UInt16)? = nil
    ) async throws -> (UInt16, UInt16, CGDirectDisplayID) {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        let desiredId = targetDisplayID ?? CGMainDisplayID()
        guard let display = content.displays.first(where: { $0.displayID == desiredId })
            ?? content.displays.first(where: { $0.displayID == CGMainDisplayID() })
            ?? content.displays.first else {
            throw NSError(domain: "ZhichiHostMac", code: -1, userInfo: [NSLocalizedDescriptionKey: "未找到可用显示器"])
        }

        // Only apply virtual display preferredPixelSize if SCStream actually matched that display;
        // otherwise use the fallback display's own native aspect ratio so click coordinates never skew.
        let effectivePreferred = (targetDisplayID != nil && display.displayID == targetDisplayID) ? preferredPixelSize : nil
        let (targetW, targetH) = Self.captureSize(for: display.displayID, preferred: effectivePreferred)
        self.captureWidth = targetW
        self.captureHeight = targetH
        self.startTimeNs = DispatchTime.now().uptimeNanoseconds

        let filter = SCContentFilter(display: display, excludingWindows: [])
        let config = SCStreamConfiguration()
        config.width = Int(targetW)
        config.height = Int(targetH)
        config.scalesToFit = true
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        config.colorSpaceName = CGColorSpace.itur_709
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(15, min(120, fps))))
        config.queueDepth = 4
        config.showsCursor = true
        config.capturesAudio = true
        config.sampleRate = 48_000
        config.channelCount = 2
        config.excludesCurrentProcessAudio = true

        let scStream = SCStream(filter: filter, configuration: config, delegate: self)
        try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: videoQueue)
        try scStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue)
        try await scStream.startCapture()
        self.stream = scStream
        return (targetW, targetH, display.displayID)
    }

    func updateFps(_ fps: Int) {
        guard let stream else { return }
        let clamped = max(15, min(120, fps))
        let config = SCStreamConfiguration()
        config.width = Int(captureWidth)
        config.height = Int(captureHeight)
        config.scalesToFit = true
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        config.colorSpaceName = CGColorSpace.itur_709
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(clamped))
        config.queueDepth = 4
        config.showsCursor = true
        config.capturesAudio = true
        config.sampleRate = 48_000
        config.channelCount = 2
        config.excludesCurrentProcessAudio = true
        Task {
            try? await stream.updateConfiguration(config)
        }
    }

    func stop() {
        let current = stream
        stream = nil
        if let current {
            Task {
                try? await current.stopCapture()
            }
        }
        audioQueue.async { [weak self] in
            self?.audioAccumulator.removeAll(keepingCapacity: false)
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        onStreamError?(error)
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard CMSampleBufferIsValid(sampleBuffer) else { return }
        switch type {
        case .screen:
            handleVideoSample(sampleBuffer)
        case .audio:
            handleAudioSample(sampleBuffer)
        default:
            break
        }
    }

    private func handleVideoSample(_ sampleBuffer: CMSampleBuffer) {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let statusRaw = attachments.first?[.status] as? Int,
              let status = SCFrameStatus(rawValue: statusRaw),
              status == .complete || status == .idle else {
            return
        }
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let ptsUs = (nowNs >= startTimeNs ? nowNs - startTimeNs : 0) / 1_000
        onVideoFrame?(pixelBuffer, ptsUs)
    }

    private func handleAudioSample(_ sampleBuffer: CMSampleBuffer) {
        guard audioEnabled,
              let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(formatDesc) else {
            return
        }
        let asbd = asbdPtr.pointee
        let numFrames = CMSampleBufferGetNumSamples(sampleBuffer)
        guard numFrames > 0 else { return }

        let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
        let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
        let channels = Int(max(1, asbd.mChannelsPerFrame))

        var bufferListSizeNeeded = 0
        var blockBuffer: CMBlockBuffer?
        let probeStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: &bufferListSizeNeeded,
            bufferListOut: nil,
            bufferListSize: 0,
            blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &blockBuffer
        )
        guard probeStatus == noErr || bufferListSizeNeeded > 0 else { return }

        let rawList = UnsafeMutableRawPointer.allocate(
            byteCount: max(bufferListSizeNeeded, MemoryLayout<AudioBufferList>.size),
            alignment: MemoryLayout<AudioBufferList>.alignment
        )
        defer { rawList.deallocate() }
        let ablPtr = rawList.assumingMemoryBound(to: AudioBufferList.self)

        let status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: ablPtr,
            bufferListSize: max(bufferListSizeNeeded, MemoryLayout<AudioBufferList>.size),
            blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &blockBuffer
        )
        guard status == noErr else { return }

        let buffers = UnsafeMutableAudioBufferListPointer(ablPtr)
        guard !buffers.isEmpty else { return }

        var pcm = Data(capacity: numFrames * 4)
        if isFloat {
            if isNonInterleaved && buffers.count >= 2,
               let leftRaw = buffers[0].mData,
               let rightRaw = buffers[1].mData {
                let left = leftRaw.assumingMemoryBound(to: Float.self)
                let right = rightRaw.assumingMemoryBound(to: Float.self)
                for i in 0..<numFrames {
                    appendInt16LE(floatToInt16(left[i]), to: &pcm)
                    appendInt16LE(floatToInt16(right[i]), to: &pcm)
                }
            } else if let raw = buffers[0].mData {
                let samples = raw.assumingMemoryBound(to: Float.self)
                for i in 0..<numFrames {
                    let l = samples[i * channels]
                    let r = channels >= 2 ? samples[i * channels + 1] : l
                    appendInt16LE(floatToInt16(l), to: &pcm)
                    appendInt16LE(floatToInt16(r), to: &pcm)
                }
            }
        } else if asbd.mBitsPerChannel == 16 {
            if isNonInterleaved && buffers.count >= 2,
               let leftRaw = buffers[0].mData,
               let rightRaw = buffers[1].mData {
                let left = leftRaw.assumingMemoryBound(to: Int16.self)
                let right = rightRaw.assumingMemoryBound(to: Int16.self)
                for i in 0..<numFrames {
                    appendInt16LE(left[i], to: &pcm)
                    appendInt16LE(right[i], to: &pcm)
                }
            } else if let raw = buffers[0].mData {
                let samples = raw.assumingMemoryBound(to: Int16.self)
                for i in 0..<numFrames {
                    let l = samples[i * channels]
                    let r = channels >= 2 ? samples[i * channels + 1] : l
                    appendInt16LE(l, to: &pcm)
                    appendInt16LE(r, to: &pcm)
                }
            }
        }

        guard !pcm.isEmpty else { return }
        audioAccumulator.append(pcm)

        // Emit 20 ms chunks (960 stereo Int16 frames = 3840 bytes at 48 kHz)
        let chunkBytes = 960 * 2 * 2
        let sampleRate = UInt32(asbd.mSampleRate.rounded())
        while audioAccumulator.count >= chunkBytes {
            let slice = Data(audioAccumulator.prefix(chunkBytes))
            audioAccumulator.removeFirst(chunkBytes)
            audioSeq &+= 1
            let nowNs = DispatchTime.now().uptimeNanoseconds
            let ptsUs = (nowNs >= startTimeNs ? nowNs - startTimeNs : 0) / 1_000
            onAudioChunk?(CapturedAudioChunk(
                seq: audioSeq,
                sampleRate: sampleRate == 0 ? 48_000 : sampleRate,
                channels: 2,
                ptsUs: ptsUs,
                data: slice
            ))
        }
    }

    @inline(__always)
    private func floatToInt16(_ value: Float) -> Int16 {
        let clamped = max(-1.0, min(1.0, value))
        return Int16((clamped * 32767.0).rounded())
    }

    @inline(__always)
    private func appendInt16LE(_ sample: Int16, to data: inout Data) {
        var le = sample.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }
}
