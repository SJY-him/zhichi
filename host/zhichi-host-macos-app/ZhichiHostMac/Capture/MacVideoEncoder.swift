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

    var onEncodedFrame: ((EncodedVideoOutput) -> Void)?

    func configure(fps: Int, bitrateKbps: Int) {
        queue.async { [weak self] in
            guard let self else { return }
            self.fps = max(15, min(120, fps))
            self.bitrateKbps = max(1_000, min(100_000, bitrateKbps))
            self.applyDynamicProperties()
        }
    }

    func requestKeyframe() {
        queue.async { [weak self] in
            self?.pendingKeyframe = true
        }
    }

    /// Returns false if encoder is still busy with a previous frame, allowing caller
    /// to drop the raw frame BEFORE encoding so H.264 reference frames stay intact.
    func tryEncode(pixelBuffer: CVPixelBuffer, ptsUs: UInt64) -> Bool {
        lock.lock()
        if encoding {
            lock.unlock()
            return false
        }
        encoding = true
        lock.unlock()

        queue.async { [weak self] in
            guard let self else { return }
            defer {
                self.lock.lock()
                self.encoding = false
                self.lock.unlock()
            }
            let w = CVPixelBufferGetWidth(pixelBuffer)
            let h = CVPixelBufferGetHeight(pixelBuffer)
            guard w >= 2, h >= 2 else { return }

            if self.session == nil || self.width != w || self.height != h {
                self.teardownSession()
                if !self.createSession(width: w, height: h) {
                    return
                }
            }
            guard let session = self.session else { return }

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
                guard status == noErr, let sampleBuffer else { return }
                self?.handleEncodedSample(sampleBuffer)
            }
            if status != noErr {
                self.teardownSession()
                self.pendingKeyframe = true
            }
        }
        return true
    }

    func stop() {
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
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_H264EntropyMode, value: kVTH264EntropyMode_CABAC)
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_Quality, value: NSNumber(value: 0.85))
        VTSessionSetProperty(created, key: kVTCompressionPropertyKey_MaxAllowedFrameQP, value: NSNumber(value: 24))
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
        let byteLimit = max(500_000, bps / 2) // allow 4x peak burst so text & keyframes stay crisp
        let limits: [NSNumber] = [NSNumber(value: byteLimit), NSNumber(value: 1.0)]
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: fps))
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: NSNumber(value: fps * 2))
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: NSNumber(value: 2.0))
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
