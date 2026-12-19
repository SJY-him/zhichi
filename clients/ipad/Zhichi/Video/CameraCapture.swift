import AVFoundation
import UIKit
import VideoToolbox

final class CameraCapture: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    typealias FrameHandler = (UInt32, Bool, UInt16, UInt16, UInt64, Data) -> Void

    private let queue = DispatchQueue(label: "com.zhichi.camera", qos: .userInitiated)
    private var session: AVCaptureSession?
    private var output: AVCaptureVideoDataOutput?
    private var orientationTimer: DispatchSourceTimer?
    private var orientation: AVCaptureVideoOrientation = .portrait
    private var facing: UInt8 = 0
    private var encoder: VTCompressionSession?
    private var encoderWidth = 0
    private var encoderHeight = 0
    private var forceIDR = true
    private var seq: UInt32 = 0
    private var onFrame: FrameHandler?
    private var onFailure: (() -> Void)?
    private var runtimeObserver: NSObjectProtocol?

    // Keep the callback context alive until invalidate returns. Queued callbacks
    // from the old encoder must not cross a rotation, switch or reconnect.
    private final class Sink {
        weak var owner: CameraCapture?
        init(_ owner: CameraCapture) { self.owner = owner }

        func receive(_ status: OSStatus, _ sample: CMSampleBuffer?) {
            owner?.queue.async { [weak self] in
                guard let self, let owner = self.owner, owner.sink === self else { return }
                guard status == noErr else { owner.fail(); return }
                guard let sample else { owner.forceIDR = true; return }
                owner.emit(sample)
            }
        }
    }
    private var sink: Sink?

    func start(facing: UInt8, onFrame: @escaping FrameHandler, onFailure: @escaping () -> Void) {
        queue.async {
            self.teardown()
            self.onFrame = onFrame
            self.onFailure = onFailure
            let capture = AVCaptureSession()
            capture.automaticallyConfiguresApplicationAudioSession = false
            self.session = capture
            let video = AVCaptureVideoDataOutput()
            video.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String:
                                    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange]
            video.alwaysDiscardsLateVideoFrames = true
            video.setSampleBufferDelegate(self, queue: self.queue)
            self.output = video
            guard self.configure(facing) else { self.fail(); return }
            self.runtimeObserver = NotificationCenter.default.addObserver(
                forName: AVCaptureSession.runtimeErrorNotification, object: capture, queue: nil
            ) { [weak self, weak capture] _ in
                self?.queue.async { [weak self, weak capture] in
                    guard let self, let capture, self.session === capture else { return }
                    self.fail()
                }
            }
            // Interface orientation also changes under Stage Manager and rotation lock.
            let timer = DispatchSource.makeTimerSource(queue: .main)
            timer.setEventHandler { [weak self, weak capture] in
                guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene })
                    .first(where: { $0.activationState == .foregroundActive }) else { return }
                let next: AVCaptureVideoOrientation
                switch scene.interfaceOrientation {
                case .landscapeLeft: next = .landscapeLeft
                case .landscapeRight: next = .landscapeRight
                case .portraitUpsideDown: next = .portraitUpsideDown
                default: next = .portrait
                }
                self?.queue.async { [weak self, weak capture] in
                    guard let self, let capture, self.session === capture else { return }
                    if self.orientation != next {
                        self.orientation = next
                        self.updateConnection()
                        self.forceIDR = true
                    }
                    if !capture.isRunning {
                        capture.startRunning()
                        if !capture.isRunning { self.fail() }
                    }
                }
            }
            self.orientationTimer = timer
            timer.schedule(deadline: .now(), repeating: .milliseconds(250))
            timer.resume()
        }
    }

    func switchFacing(_ facing: UInt8) {
        queue.async {
            guard self.session != nil, self.facing != facing else { return }
            self.invalidateEncoder()
            if !self.configure(facing) { self.fail() }
        }
    }

    func requestKeyFrame() { queue.async { self.forceIDR = true } }

    func stop() { queue.async { self.teardown() } }

    private func configure(_ facing: UInt8) -> Bool {
        guard let session, let output,
              let device = AVCaptureDevice.default(.builtInWideAngleCamera, for: .video,
                                                   position: facing == 1 ? .back : .front),
              let input = try? AVCaptureDeviceInput(device: device) else { return false }
        session.beginConfiguration()
        defer { session.commitConfiguration() }
        for old in session.inputs { session.removeInput(old) }
        guard session.canAddInput(input) else { return false }
        session.addInput(input)
        guard session.canSetSessionPreset(.hd1280x720) else { return false }
        session.sessionPreset = .hd1280x720
        if session.outputs.isEmpty {
            guard session.canAddOutput(output) else { return false }
            session.addOutput(output)
        }
        do {
            try device.lockForConfiguration()
            defer { device.unlockForConfiguration() }
            guard device.activeFormat.videoSupportedFrameRateRanges.contains(where: {
                $0.minFrameRate <= 30 && $0.maxFrameRate >= 30
            }) else { return false }
            device.activeVideoMinFrameDuration = CMTime(value: 1, timescale: 30)
            device.activeVideoMaxFrameDuration = CMTime(value: 1, timescale: 30)
        } catch { return false }
        self.facing = facing
        updateConnection()
        forceIDR = true
        return true
    }

    private func updateConnection() {
        guard let connection = output?.connection(with: .video) else { return }
        if connection.isVideoOrientationSupported { connection.videoOrientation = orientation }
        if connection.isVideoMirroringSupported {
            connection.automaticallyAdjustsVideoMirroring = false
            connection.isVideoMirrored = facing == 0
        }
    }

    private func invalidateEncoder() {
        if let encoder { VTCompressionSessionInvalidate(encoder) }
        encoder = nil
        sink = nil
        forceIDR = true
    }

    private func teardown() {
        orientationTimer?.cancel()
        orientationTimer = nil
        if let runtimeObserver { NotificationCenter.default.removeObserver(runtimeObserver) }
        runtimeObserver = nil
        output?.setSampleBufferDelegate(nil, queue: nil)
        session?.stopRunning()
        invalidateEncoder()
        session = nil
        output = nil
        onFrame = nil
        onFailure = nil
    }

    private func fail() {
        let notify = onFailure
        teardown()
        notify?()
    }

    private func makeEncoder(width: Int, height: Int) -> Bool {
        invalidateEncoder()
        let callback = Sink(self)
        var session: VTCompressionSession?
        var specification: [CFString: Any] = [:]
        if #available(iOS 17.4, *) {
            specification[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder] = true
        }
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault, width: Int32(width), height: Int32(height),
            codecType: kCMVideoCodecType_H264, encoderSpecification: specification as CFDictionary,
            imageBufferAttributes: nil, compressedDataAllocator: nil,
            outputCallback: { context, _, status, _, sample in
                guard let context else { return }
                Unmanaged<Sink>.fromOpaque(context).takeUnretainedValue().receive(status, sample)
            },
            refcon: Unmanaged.passUnretained(callback).toOpaque(), compressionSessionOut: &session
        )
        guard status == noErr, let session else { return false }
        sink = callback
        encoder = session
        encoderWidth = width
        encoderHeight = height
        let properties: [CFString: Any] = [
            kVTCompressionPropertyKey_ProfileLevel: kVTProfileLevel_H264_Main_AutoLevel,
            kVTCompressionPropertyKey_RealTime: true,
            kVTCompressionPropertyKey_AllowFrameReordering: false,
            kVTCompressionPropertyKey_ExpectedFrameRate: 30,
            kVTCompressionPropertyKey_AverageBitRate: 2_000_000,
            kVTCompressionPropertyKey_MaxKeyFrameInterval: 60
        ]
        return VTSessionSetProperties(session, propertyDictionary: properties as CFDictionary) == noErr
            && VTCompressionSessionPrepareToEncodeFrames(session) == noErr
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer,
                       from connection: AVCaptureConnection) {
        guard output === self.output, let pixel = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let width = CVPixelBufferGetWidth(pixel)
        let height = CVPixelBufferGetHeight(pixel)
        if encoder == nil || width != encoderWidth || height != encoderHeight {
            guard makeEncoder(width: width, height: height) else { fail(); return }
        }
        guard let encoder else { return }
        let options: CFDictionary? = forceIDR
            ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
        forceIDR = false
        let status = VTCompressionSessionEncodeFrame(
            encoder, imageBuffer: pixel,
            presentationTimeStamp: CMSampleBufferGetPresentationTimeStamp(sampleBuffer),
            duration: CMTime(value: 1, timescale: 30), frameProperties: options,
            sourceFrameRefcon: nil, infoFlagsOut: nil
        )
        if status != noErr { fail() }
    }

    private func emit(_ sample: CMSampleBuffer) {
        guard let block = CMSampleBufferGetDataBuffer(sample),
              let format = CMSampleBufferGetFormatDescription(sample) else { forceIDR = true; return }
        let length = CMBlockBufferGetDataLength(block)
        guard (1...ZhichiProto.maxCameraFrame).contains(length) else { forceIDR = true; return }
        var bytes = Data(count: length)
        let status = bytes.withUnsafeMutableBytes { (dst: UnsafeMutableRawBufferPointer) in
            CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: dst.baseAddress!)
        }
        guard status == noErr, let (idr, data) = Self.annexB(bytes, format: format) else {
            forceIDR = true
            return
        }
        let pts = CMTimeConvertScale(CMSampleBufferGetPresentationTimeStamp(sample),
                                     timescale: 1_000_000, method: .default)
        onFrame?(seq, idr, UInt16(encoderWidth), UInt16(encoderHeight), UInt64(max(0, pts.value)), data)
        seq &+= 1
    }

    private static func annexB(_ bytes: Data, format: CMVideoFormatDescription) -> (Bool, Data)? {
        var count = 0
        var header: Int32 = 0
        guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
            parameterSetCountOut: &count, nalUnitHeaderLengthOut: &header
        ) == noErr, (1...4).contains(header) else { return nil }
        let startCode: [UInt8] = [0, 0, 0, 1]
        var payload = Data(capacity: bytes.count)
        var offset = 0
        var idr = false
        while offset < bytes.count {
            guard bytes.count - offset >= Int(header) else { return nil }
            var size = 0
            for _ in 0..<header {
                size = (size << 8) | Int(bytes[offset])
                offset += 1
            }
            guard size > 0, size <= bytes.count - offset else { return nil }
            if bytes[offset] & 0x1f == 5 { idr = true }
            payload.append(contentsOf: startCode)
            payload.append(bytes[offset..<(offset + size)])
            offset += size
        }
        if idr {
            guard count >= 2 else { return nil }
            var prefix = Data()
            for index in 0..<count {
                var parameter: UnsafePointer<UInt8>?
                var size = 0
                guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    format, parameterSetIndex: index, parameterSetPointerOut: &parameter,
                    parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                ) == noErr, let parameter, size > 0 else { return nil }
                prefix.append(contentsOf: startCode)
                prefix.append(parameter, count: size)
            }
            prefix.append(payload)
            payload = prefix
        }
        guard !payload.isEmpty, payload.count <= ZhichiProto.maxCameraFrame else { return nil }
        return (idr, payload)
    }
}
