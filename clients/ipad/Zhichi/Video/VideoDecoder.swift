import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// Hardware VideoToolbox decoder converting Annex-B HEVC / H.264 streams
/// directly into zero-copy NV12 `CVPixelBuffer`s for Metal rendering.
final class VideoDecoder {
    private var session: VTDecompressionSession?
    private var formatDesc: CMVideoFormatDescription?
    private var currentCodec: ZhichiProto.VideoCodec?

    private var vps: Data?
    private var sps: Data?
    private var pps: Data?
    private let stateLock = NSLock()
    private var consecutiveErrors: Int = 0
    private var needsSessionReset: Bool = false
    private var waitingForKeyframe: Bool = true
    private var hasDecoded444Frame: Bool = false

    var onPixelBuffer: ((CVPixelBuffer) -> Void)?
    var onDecodeError: ((OSStatus) -> Void)?
    var onUnsupported444: (() -> Void)?

    deinit {
        invalidate()
    }

    func invalidate() {
        if let session {
            VTDecompressionSessionInvalidate(session)
        }
        session = nil
        formatDesc = nil
        vps = nil
        sps = nil
        pps = nil
        currentCodec = nil
        stateLock.lock()
        consecutiveErrors = 0
        needsSessionReset = false
        hasDecoded444Frame = false
        stateLock.unlock()
        waitingForKeyframe = true
    }

    func decode(annexB: Data, codec: ZhichiProto.VideoCodec) {
        if currentCodec != codec {
            invalidate()
            currentCodec = codec
        }

        stateLock.lock()
        let shouldReset = needsSessionReset
        needsSessionReset = false
        stateLock.unlock()
        if shouldReset {
            if let session {
                VTDecompressionSessionInvalidate(session)
                self.session = nil
            }
            waitingForKeyframe = true
        }

        let nalus = splitAnnexB(annexB)
        guard !nalus.isEmpty else { return }

        var paramChanged = false
        var isKeyframe = false
        var sliceNalus: [Data] = []
        sliceNalus.reserveCapacity(nalus.count)

        for nalu in nalus {
            guard !nalu.isEmpty else { continue }
            switch codec {
            case .h265, .h265_444:
                let naluType = (nalu[0] >> 1) & 0x3F
                switch naluType {
                case 32: // VPS
                    if vps != nalu { vps = nalu; paramChanged = true }
                case 33: // SPS
                    if sps != nalu { sps = nalu; paramChanged = true }
                case 34: // PPS
                    if pps != nalu { pps = nalu; paramChanged = true }
                case 35, 39, 40: // AUD / SEI
                    continue
                case 19, 20, 21: // IDR_W_RADL / IDR_N_LP / CRA_NUT
                    isKeyframe = true
                    sliceNalus.append(nalu)
                default:
                    sliceNalus.append(nalu)
                }
            case .h264:
                let naluType = nalu[0] & 0x1F
                switch naluType {
                case 7: // SPS
                    if sps != nalu { sps = nalu; paramChanged = true }
                case 8: // PPS
                    if pps != nalu { pps = nalu; paramChanged = true }
                case 6, 9: // SEI / AUD
                    continue
                case 5: // IDR slice
                    isKeyframe = true
                    sliceNalus.append(nalu)
                default:
                    sliceNalus.append(nalu)
                }
            }
        }

        if paramChanged || session == nil {
            rebuildSession(codec: codec)
        }
        guard !sliceNalus.isEmpty else { return }
        guard let session, let formatDesc else {
            onDecodeError?(0)
            return
        }
        if waitingForKeyframe {
            guard isKeyframe else {
                onDecodeError?(0)
                return
            }
            waitingForKeyframe = false
        }

        // Pack slice NALUs with 4-byte big-endian length prefixes (AVCC/HVCC)
        var totalLen = 0
        for n in sliceNalus { totalLen += 4 + n.count }
        var avcc = Data(capacity: totalLen)
        for n in sliceNalus {
            var lenBE = UInt32(n.count).bigEndian
            withUnsafeBytes(of: &lenBE) { avcc.append(contentsOf: $0) }
            avcc.append(n)
        }

        var blockBuffer: CMBlockBuffer?
        let status = avcc.withUnsafeBytes { rawBuf -> OSStatus in
            guard let base = rawBuf.baseAddress else { return kCMBlockBufferBadPointerParameterErr }
            var bb: CMBlockBuffer?
            let st1 = CMBlockBufferCreateWithMemoryBlock(
                allocator: kCFAllocatorDefault,
                memoryBlock: nil,
                blockLength: avcc.count,
                blockAllocator: kCFAllocatorDefault,
                customBlockSource: nil,
                offsetToData: 0,
                dataLength: avcc.count,
                flags: 0,
                blockBufferOut: &bb
            )
            guard st1 == kCMBlockBufferNoErr, let bb else { return st1 }
            let st2 = CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: bb,
                offsetIntoDestination: 0,
                dataLength: avcc.count
            )
            blockBuffer = bb
            return st2
        }
        guard status == noErr, let blockBuffer else { return }

        var sampleBuffer: CMSampleBuffer?
        var sampleSize = avcc.count
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: formatDesc,
            sampleCount: 1,
            sampleTimingEntryCount: 0,
            sampleTimingArray: nil,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sbStatus == noErr, let sampleBuffer else { return }

        let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true)
        if let arr = attachments, CFArrayGetCount(arr) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(arr, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }

        var infoFlags = VTDecodeInfoFlags()
        let decodeFlags: VTDecodeFrameFlags = [._EnableAsynchronousDecompression]
        let decStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sampleBuffer,
            flags: decodeFlags,
            infoFlagsOut: &infoFlags
        ) { [weak self] status, _, imageBuffer, _, _ in
            guard let self else { return }
            guard status == noErr, let pixelBuffer = imageBuffer else {
                if status != noErr {
                    self.handleDecodeFailure(status)
                }
                return
            }
            self.stateLock.lock()
            self.consecutiveErrors = 0
            if codec == .h265_444 {
                self.hasDecoded444Frame = true
            }
            self.stateLock.unlock()
            self.onPixelBuffer?(pixelBuffer)
        }
        if decStatus != noErr {
            handleDecodeFailure(decStatus)
        }
    }

    private func handleDecodeFailure(_ status: OSStatus) {
        var trigger444Fallback = false
        stateLock.lock()
        consecutiveErrors += 1
        if consecutiveErrors >= 3 {
            consecutiveErrors = 0
            needsSessionReset = true
            if currentCodec == .h265_444 && !hasDecoded444Frame {
                trigger444Fallback = true
            }
        }
        stateLock.unlock()
        if trigger444Fallback {
            onUnsupported444?()
        } else {
            onDecodeError?(status)
        }
    }

    private func rebuildSession(codec: ZhichiProto.VideoCodec) {
        if let session {
            VTDecompressionSessionInvalidate(session)
            self.session = nil
        }

        var newDesc: CMVideoFormatDescription?
        let status: OSStatus
        switch codec {
        case .h265, .h265_444:
            guard let vps, let sps, let pps else { return }
            status = vps.withUnsafeBytes { vPtr in
                sps.withUnsafeBytes { sPtr in
                    pps.withUnsafeBytes { pPtr in
                        let ptrs: [UnsafePointer<UInt8>] = [
                            vPtr.bindMemory(to: UInt8.self).baseAddress!,
                            sPtr.bindMemory(to: UInt8.self).baseAddress!,
                            pPtr.bindMemory(to: UInt8.self).baseAddress!,
                        ]
                        let sizes: [Int] = [vps.count, sps.count, pps.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: ptrs,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &newDesc
                        )
                    }
                }
            }
        case .h264:
            guard let sps, let pps else { return }
            status = sps.withUnsafeBytes { sPtr in
                pps.withUnsafeBytes { pPtr in
                    let ptrs: [UnsafePointer<UInt8>] = [
                        sPtr.bindMemory(to: UInt8.self).baseAddress!,
                        pPtr.bindMemory(to: UInt8.self).baseAddress!,
                    ]
                    let sizes: [Int] = [sps.count, pps.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: ptrs,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &newDesc
                    )
                }
            }
        }

        guard status == noErr, let newDesc else { return }
        formatDesc = newDesc

        let pixelFormats: [OSType] = codec.is444
            ? [
                kCVPixelFormatType_444YpCbCr8BiPlanarFullRange,
                kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange,
                kCVPixelFormatType_32BGRA,
            ]
            : [
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            ]
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: pixelFormats,
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        var newSession: VTDecompressionSession?
        let createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: newDesc,
            decoderSpecification: nil,
            imageBufferAttributes: attrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &newSession
        )
        if createStatus == noErr, let newSession {
            VTSessionSetProperty(newSession, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            session = newSession
            waitingForKeyframe = true
        } else if codec == .h265_444 {
            onUnsupported444?()
        }
    }

    private func splitAnnexB(_ data: Data) -> [Data] {
        var result: [Data] = []
        let bytes = [UInt8](data)
        let count = bytes.count
        var i = 0
        var naluStart: Int?

        while i < count {
            var scLen = 0
            if i + 3 < count && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                scLen = 4
            } else if i + 2 < count && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1 {
                scLen = 3
            }

            if scLen > 0 {
                if let start = naluStart, i > start {
                    result.append(Data(bytes[start..<i]))
                }
                i += scLen
                naluStart = i
            } else {
                i += 1
            }
        }
        if let start = naluStart, start < count {
            result.append(Data(bytes[start..<count]))
        }
        return result
    }
}
