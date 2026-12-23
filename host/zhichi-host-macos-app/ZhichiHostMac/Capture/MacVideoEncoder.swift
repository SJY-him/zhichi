import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

struct EncodedVideoOutput {
    let frameId: UInt32
    let codec: MacProto.VideoCodec
    let isKeyframe: Bool
    let ptsUs: UInt64
    let data: Data
}

/// Hardware H.264 encoder using Apple VideoToolbox.
/// Outputs Annex-B byte streams with inline SPS/PPS on every IDR keyframe so
/// Windows Media Foundation and iPadOS VideoToolbox decoders can start immediately.
final class MacVideoEncoder {
    private let queue = DispatchQueue(label: "com.zhichi.mac.encoder", qos: .userInteractive)
    private var session: VTCompressionSession?
    private var width: Int = 0
    private var height: Int = 0
    private var fps: Int = 60
    private var bitrateKbps: Int = 20_000
    private var frameCounter: UInt32 = 0
    private var pendingKeyframe = true

    private let lock = NSLock()
    private var encoding = false
    private var pendingFrame: (CVPixelBuffer, UInt64)?
    private var lastPixelBuffer: CVPixelBuffer?
    private var lastPtsUs: UInt64 = 0

    var canStartEncode: (() -> Bool)?
    var onEncodedFrame: ((EncodedVideoOutput) -> Void)?

    func configure(fps: Int, bitrateKbps: Int) {
        queue.async { [weak self] in
            guard let self else { return }
            self.fps = max(15, min(120, fps))
            self.bitrateKbps = max(1_000, min(150_000, bitrateKbps))
            self.applyDynamicProperties()
        }
    }

    func requestKeyframe() {
        queue.async { [weak self] in
            guard let self else { return }
            self.pendingKeyframe = true
            // Immediately re-encode the latest captured frame as an IDR even if the desktop is static.
            self.lock.lock()
            let cached = self.lastPixelBuffer
            let cachedPts = self.lastPtsUs
            if let cached, self.pendingFrame == nil {
                self.pendingFrame = (cached, cachedPts)
            }
            self.lock.unlock()
            self.drainIfReady()
        }
    }

    /// Coalesces incoming raw frames into a single latest-frame slot so the final resting frame
    /// when the cursor stops is NEVER dropped, while H.264 reference frames stay 100% intact.
    func submit(pixelBuffer: CVPixelBuffer, ptsUs: UInt64) {
        lock.lock()
        lastPixelBuffer = pixelBuffer
        lastPtsUs = ptsUs
        pendingFrame = (pixelBuffer, ptsUs)
        lock.unlock()
        drainIfReady()
    }

    /// Called when a network send finishes so any coalesced latest frame encodes immediately.
    func drainIfReady() {
        lock.lock()
        if encoding {
            lock.unlock()
            return
        }
        if let check = canStartEncode, !check() {
            lock.unlock()
            return
        }
        guard let (pixelBuffer, ptsUs) = pendingFrame else {
            lock.unlock()
            return
        }
        pendingFrame = nil
        encoding = true
        lock.unlock()

        queue.async { [weak self] in
            guard let self else { return }
            let w = CVPixelBufferGetWidth(pixelBuffer)
            let h = CVPixelBufferGetHeight(pixelBuffer)
            guard w >= 2, h >= 2 else {
                self.finishEncodeSlot()
                return
            }

            if self.session == nil || self.width != w || self.height != h {
                self.teardownSession()
                if !self.createSession(width: w, height: h) {
                    self.finishEncodeSlot()
                    return
                }
            }
            guard let session = self.session else {
                self.finishEncodeSlot()
                return
            }

            var frameProps: CFDictionary? = nil
            if self.pendingKeyframe {
                let dict: [CFString: Any] = [
                    kVTEncodeFrameOptionKey_ForceKeyFrame: true
                ]
                frameProps = dict as CFDictionary
                self.pendingKeyframe = false
            }

            let pts = CMTime(value: Int64(ptsUs), timescale: 1_000_000)
            let duration = CMTime(value: 1, timescale: CMTimeScale(max(15, self.fps)))
            let status = VTCompressionSessionEncodeFrame(
                session,
                imageBuffer: pixelBuffer,
                presentationTimeStamp: pts,
                duration: duration,
                frameProperties: frameProps,
                infoFlagsOut: nil
            ) { [weak self] status, _, sampleBuffer in
                guard let self else { return }
                if status == noErr, let sampleBuffer {
                    self.handleEncodedSample(sampleBuffer)
                }
                self.finishEncodeSlot()
            }
            if status != noErr {
                self.teardownSession()
                self.pendingKeyframe = true
                self.finishEncodeSlot()
            }
        }
    }

    private func finishEncodeSlot() {
        lock.lock()
        encoding = false
        lock.unlock()
        drainIfReady()
    }

    func stop() {
        lock.lock()
        pendingFrame = nil
        lastPixelBuffer = nil
        encoding = false
        lock.unlock()
        queue.sync {
            teardownSession()
        }
    }

    private func createSession(width: Int, height: Int) -> Bool {
        let encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true
        ]
        var created: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: encoderSpec as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &created
        )
        guard status == noErr, let created else {
            return false
        }

        self.session = created
        self.width = width
        self.height = height
        self.pendingKeyframe = true

        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: NSNumber(value: 1))
        // High Profile + CABAC + 8x8 transform yields dramatically sharper HiDPI text than Baseline
        // at the same bitrate, while AllowFrameReordering=false + client SPS VUI patching keeps 0-frame delay.
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_H264EntropyMode, value: kVTH264EntropyMode_CABAC)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_ColorPrimaries, value: kCVImageBufferColorPrimaries_ITU_R_709_2)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_TransferFunction, value: kCVImageBufferTransferFunction_ITU_R_709_2)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_YCbCrMatrix, value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        applyDynamicProperties()
        VTCompressionSessionPrepareToEncodeFrames(created)
        return true
    }

    private func applyDynamicProperties() {
        guard let session else { return }
        let bps = bitrateKbps * 1000
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: bps))
        // Allow up to 2.0x short burst so 120fps / HiDPI text frames stay razor sharp without stalling TCP.
        let byteLimit = max(500_000, Int(Double(bps) / 8.0 * 2.0))
        let limits: [NSNumber] = [NSNumber(value: byteLimit), NSNumber(value: 1.0)]
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: fps))
        // Over reliable TCP, avoid frequent 2s IDR keyframes that cause 200ms+ decoder spikes.
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: NSNumber(value: fps * 60))
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: NSNumber(value: 60.0))
    }

    private func teardownSession() {
        if let session {
            VTCompressionSessionInvalidate(session)
        }
        session = nil
        width = 0
        height = 0
    }

    private func handleEncodedSample(_ sampleBuffer: CMSampleBuffer) {
        guard CMSampleBufferDataIsReady(sampleBuffer),
              let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }

        let isKeyframe = isSyncSample(sampleBuffer)
        var annexB = Data()

        if isKeyframe, let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) {
            appendH264ParameterSets(from: formatDesc, to: &annexB)
        }

        var totalLength = 0
        var dataPointer: UnsafeMutablePointer<Int8>?
        let blockStatus = CMBlockBufferGetDataPointer(
            dataBuffer,
            atOffset: 0,
            lengthAtOffsetOut: nil,
            totalLengthOut: &totalLength,
            dataPointerOut: &dataPointer
        )
        guard blockStatus == kCMBlockBufferNoErr, let base = dataPointer, totalLength > 4 else { return }

        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        var offset = 0
        while offset + 4 <= totalLength {
            var naluLenBE: UInt32 = 0
            memcpy(&naluLenBE, base.advanced(by: offset), 4)
            let naluLen = Int(UInt32(bigEndian: naluLenBE))
            offset += 4
            guard naluLen > 0, offset + naluLen <= totalLength else { break }
            annexB.append(contentsOf: startCode)
            base.advanced(by: offset).withMemoryRebound(to: UInt8.self, capacity: naluLen) { ptr in
                annexB.append(ptr, count: naluLen)
            }
            offset += naluLen
        }

        guard !annexB.isEmpty else { return }

        frameCounter &+= 1
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs: UInt64
        if pts.isValid && pts.timescale > 0 {
            ptsUs = UInt64(max(0.0, CMTimeGetSeconds(pts) * 1_000_000.0))
        } else {
            ptsUs = UInt64(Date().timeIntervalSince1970 * 1_000_000.0)
        }

        onEncodedFrame?(EncodedVideoOutput(
            frameId: frameCounter,
            codec: .h264,
            isKeyframe: isKeyframe,
            ptsUs: ptsUs,
            data: annexB
        ))
    }

    private func isSyncSample(_ sampleBuffer: CMSampleBuffer) -> Bool {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
              let first = attachments.first else {
            return true
        }
        let notSync = (first[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        return !notSync
    }

    private func appendH264ParameterSets(from formatDesc: CMFormatDescription, to out: inout Data) {
        var count = 0
        let countStatus = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            formatDesc,
            parameterSetIndex: 0,
            parameterSetPointerOut: nil,
            parameterSetSizeOut: nil,
            parameterSetCountOut: &count,
            nalUnitHeaderLengthOut: nil
        )
        guard countStatus == noErr, count > 0 else { return }
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        for idx in 0..<count {
            var ptr: UnsafePointer<UInt8>?
            var size = 0
            let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                formatDesc,
                parameterSetIndex: idx,
                parameterSetPointerOut: &ptr,
                parameterSetSizeOut: &size,
                parameterSetCountOut: nil,
                nalUnitHeaderLengthOut: nil
            )
            if status == noErr, let ptr, size > 0 {
                out.append(contentsOf: startCode)
                out.append(ptr, count: size)
            }
        }
    }
}
