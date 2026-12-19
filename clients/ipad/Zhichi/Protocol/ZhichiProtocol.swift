import CryptoKit
import Foundation

enum ZhichiProto {
    static let maxGamepadSlots: UInt8 = 4
    static let displayVersion: UInt16 = 2
    static let windowVersion: UInt16 = 3
    static let primaryDisplayVersion: UInt16 = 4
    static let maxFrameLen: Int = 16 * 1024 * 1024
    static let udpMagicBind: UInt8 = 0xF0
    static let udpMagicVideoChunk: UInt8 = 0xF1
    static let udpVideoHeaderLen: Int = 27
    static let videoFlagKeyframe: UInt8 = 0x01
    static let cameraFlagKeyframe: UInt8 = 0x01
    static let maxCameraFrame = 2 * 1024 * 1024

    enum HostOs: UInt8 {
        case windows = 1
        case macOS = 2
    }

    enum VideoCodec: UInt8, Codable, CaseIterable, Identifiable {
        case h265 = 1
        case h264 = 2
        case h265_444 = 3

        var id: UInt8 { rawValue }
        var label: String {
            switch self {
            case .h265: return "H.265"
            case .h264: return "H.264"
            case .h265_444: return "H.265 4:4:4"
            }
        }

        var is444: Bool { self == .h265_444 }
    }

    enum AudioCodec: UInt8 {
        case pcm16Le = 1
        case opus = 2
    }

    enum MouseButton: UInt8 {
        case left = 1
        case right = 2
        case middle = 3
        case back = 4
        case forward = 5
    }

    enum TouchPhase: UInt8 {
        case down = 0
        case move = 1
        case up = 2
        case cancel = 3
    }

    enum VideoControlAction: UInt8 {
        case requestKeyFrame = 1
        case updateConfig = 2
        case setTransportTcp = 3
        case setTransportUdp = 4
    }

    struct DisplayRequest {
        let width: UInt16
        let height: UInt16
        let primary: Bool

        init?(pixels: CGSize, primary: Bool = false) {
            guard pixels.width.isFinite, pixels.height.isFinite,
                  pixels.width >= 480, pixels.height >= 480 else { return nil }
            let factor = min(1, 4096 / max(pixels.width, pixels.height),
                             (8_388_608 / (pixels.width * pixels.height)).squareRoot())
            width = UInt16((pixels.width * factor / 2).rounded(.down)) * 2
            height = UInt16((pixels.height * factor / 2).rounded(.down)) * 2
            self.primary = primary
            guard width >= 480, height >= 480 else { return nil }
        }
    }

    static func computeAuthHMAC(secret: String, nonce: Data, display: DisplayRequest?, fps: UInt8, windowOnly: Bool) -> Data {
        let key = SymmetricKey(data: Data(secret.utf8))
        var hmac = HMAC<SHA256>(key: key)
        let domain: String
        if windowOnly {
            domain = "zhichi-window-v3"
        } else if let display {
            domain = display.primary ? "zhichi-primary-display-v4" : "zhichi-display-v2"
        } else {
            domain = "zhichi-v1"
        }
        hmac.update(data: Data(domain.utf8))
        hmac.update(data: nonce)
        if let display {
            var mode = Data()
            mode.appendBE(display.width)
            mode.appendBE(display.height)
            mode.append(fps)
            hmac.update(data: mode)
        }
        return Data(hmac.finalize())
    }

    static func makeUdpBindPacket(sessionToken: UInt64) -> Data {
        var data = Data(capacity: 9)
        data.append(udpMagicBind)
        data.appendBE(sessionToken)
        return data
    }
}

struct SharedFileEntry: Identifiable, Equatable {
    let name: String
    let size: UInt64
    let modifiedUnixMs: UInt64
    var id: String { name }
}

enum ControlMessage {
    case authChallenge(version: UInt16, nonce: Data, hostOs: ZhichiProto.HostOs, width: UInt16, height: UInt16)
    case authResponse(hmac: Data, clientUdpPort: UInt16, preferCodec: ZhichiProto.VideoCodec, targetFps: UInt8, bitrateKbps: UInt32, display: ZhichiProto.DisplayRequest?, windowOnly: Bool)
    case displayUnavailable
    case windowList([String])
    case windowSelect(UInt16)
    case windowUnavailable
    case windowCaptureFailed
    case authResult(ok: Bool, serverUdpPort: UInt16, codec: ZhichiProto.VideoCodec, width: UInt16, height: UInt16, sessionToken: UInt64)
    case ping(clientTsUs: UInt64)
    case pong(clientTsUs: UInt64, serverTsUs: UInt64)
    case videoControl(action: ZhichiProto.VideoControlAction, codec: ZhichiProto.VideoCodec, fps: UInt8, bitrateKbps: UInt32)
    case videoFrameTcp(frameId: UInt32, codec: ZhichiProto.VideoCodec, flags: UInt8, ptsUs: UInt64, data: Data)
    case audioFrame(seq: UInt32, codec: ZhichiProto.AudioCodec, sampleRate: UInt32, channels: UInt8, ptsUs: UInt64, data: Data)
    case audioControl(enabled: Bool)
    case micAudioFrame(seq: UInt32, codec: ZhichiProto.AudioCodec, sampleRate: UInt32, channels: UInt8, ptsUs: UInt64, data: Data)
    case micControl(enabled: Bool)
    case micState(enabled: Bool, code: UInt8)
    case cameraControl(enabled: Bool, facing: UInt8)
    case cameraState(enabled: Bool, code: UInt8)
    case cameraFrame(seq: UInt32, flags: UInt8, width: UInt16, height: UInt16, ptsUs: UInt64, data: Data)
    case mouseMoveRelative(dx: Int16, dy: Int16)
    case mouseMoveAbsolute(x: Int32, y: Int32)
    case mouseButton(button: ZhichiProto.MouseButton, down: Bool)
    case mouseWheel(dx: Int16, dy: Int16)
    case keyEvent(usbHid: UInt16, down: Bool)
    case touchEvent(slot: UInt8, phase: ZhichiProto.TouchPhase, x: Int32, y: Int32)
    case gamepadConnect(slot: UInt8, connected: Bool)
    case gamepadState(slot: UInt8, buttons: UInt16, leftTrigger: UInt8, rightTrigger: UInt8,
                      thumbLX: Int16, thumbLY: Int16, thumbRX: Int16, thumbRY: Int16)
    case gamepadRumble(slot: UInt8, largeMotor: UInt8, smallMotor: UInt8)
    case penEvent(phase: ZhichiProto.TouchPhase, flags: UInt8, x: Int32, y: Int32, pressure: UInt16)
    case cursorState(visible: Bool, x: Int32, y: Int32)
    case queryTextCaret
    case textCaretRect(valid: Bool, left: Int32, top: Int32, right: Int32, bottom: Int32)
    case clipboardText(String)
    case clipboardImage(Data)
    case fileListRequest
    case fileListResponse([SharedFileEntry])
    case fileDownloadRequest(transferId: UInt32, name: String)
    case fileOffer(transferId: UInt32, name: String, size: UInt64)
    case fileChunk(transferId: UInt32, offset: UInt64, data: Data)
    case fileComplete(transferId: UInt32)
    case fileAck(transferId: UInt32, ok: Bool, message: String)
    case fileCancel(transferId: UInt32)
    case setPrivacyMode(enabled: Bool)
    case privacyModeState(enabled: Bool, code: UInt8)

    func encodeFramed() -> Data {
        var body = Data()
        switch self {
        case let .authResponse(hmac, clientUdpPort, preferCodec, targetFps, bitrateKbps, display, windowOnly):
            body.append(0x02)
            body.append(hmac)
            body.appendBE(clientUdpPort)
            body.append(preferCodec.rawValue)
            body.append(targetFps)
            body.appendBE(bitrateKbps)
            if windowOnly {
                body.append(1)
            } else if let display {
                body.appendBE(display.width)
                body.appendBE(display.height)
                if display.primary {
                    body.append(1)
                }
            }
        case let .windowSelect(index):
            body.append(0x08)
            body.appendBE(index)
        case let .ping(clientTsUs):
            body.append(0x04)
            body.appendBE(clientTsUs)
        case let .videoControl(action, codec, fps, bitrateKbps):
            body.append(0x10)
            body.append(action.rawValue)
            body.append(codec.rawValue)
            body.append(fps)
            body.appendBE(bitrateKbps)
        case let .audioControl(enabled):
            body.append(0x13)
            body.append(enabled ? 1 : 0)
        case let .micAudioFrame(seq, codec, sampleRate, channels, ptsUs, data):
            body.append(0x14)
            body.appendBE(seq)
            body.append(codec.rawValue)
            body.appendBE(sampleRate)
            body.append(channels)
            body.appendBE(ptsUs)
            body.append(data)
        case let .micControl(enabled):
            body.append(0x15)
            body.append(enabled ? 1 : 0)
        case let .micState(enabled, code):
            body.append(0x16)
            body.append(enabled ? 1 : 0)
            body.append(code)
        case let .cameraControl(enabled, facing):
            body.append(contentsOf: [0x17, enabled ? 1 : 0, facing])
        case let .cameraState(enabled, code):
            body.append(contentsOf: [0x18, enabled ? 1 : 0, code])
        case let .cameraFrame(seq, flags, width, height, ptsUs, data):
            body.append(0x19)
            body.appendBE(seq)
            body.append(flags)
            body.appendBE(width)
            body.appendBE(height)
            body.appendBE(ptsUs)
            body.append(data)
        case let .mouseMoveRelative(dx, dy):
            body.append(0x20)
            body.appendBE(dx)
            body.appendBE(dy)
        case let .mouseMoveAbsolute(x, y):
            body.append(0x21)
            body.appendBE(x)
            body.appendBE(y)
        case let .mouseButton(button, down):
            body.append(0x22)
            body.append(button.rawValue)
            body.append(down ? 1 : 0)
        case let .mouseWheel(dx, dy):
            body.append(0x23)
            body.appendBE(dx)
            body.appendBE(dy)
        case let .keyEvent(usbHid, down):
            body.append(0x24)
            body.appendBE(usbHid)
            body.append(down ? 1 : 0)
        case let .touchEvent(slot, phase, x, y):
            body.append(0x25)
            body.append(slot)
            body.append(phase.rawValue)
            body.appendBE(x)
            body.appendBE(y)
        case let .penEvent(phase, flags, x, y, pressure):
            body.append(0x26)
            body.append(phase.rawValue)
            body.append(flags)
            body.appendBE(x)
            body.appendBE(y)
            body.appendBE(pressure)
        case let .gamepadConnect(slot, connected):
            guard slot < ZhichiProto.maxGamepadSlots else { return Data() }
            body.append(contentsOf: [0x27, slot, connected ? 1 : 0])
        case let .gamepadState(slot, buttons, lt, rt, lx, ly, rx, ry):
            guard slot < ZhichiProto.maxGamepadSlots else { return Data() }
            body.append(contentsOf: [0x28, slot])
            body.appendBE(buttons)
            body.append(contentsOf: [lt, rt])
            body.appendBE(lx)
            body.appendBE(ly)
            body.appendBE(rx)
            body.appendBE(ry)
        case let .gamepadRumble(slot, large, small):
            guard slot < ZhichiProto.maxGamepadSlots else { return Data() }
            body.append(contentsOf: [0x29, slot, large, small])
        case .queryTextCaret:
            body.append(0x31)
        case let .clipboardText(text):
            body.append(0x40)
            body.append(Data(text.utf8))
        case let .clipboardImage(data):
            body.append(0x43)
            body.append(data)
        case .fileListRequest:
            body.append(0x50)
        case let .fileListResponse(entries):
            body.append(0x51)
            body.appendBE(UInt16(min(entries.count, 256)))
            for entry in entries.prefix(256) {
                guard let length = UInt16(exactly: entry.name.utf8.count) else { return Data() }
                body.appendBE(length)
                body.append(contentsOf: entry.name.utf8)
                body.appendBE(entry.size)
                body.appendBE(entry.modifiedUnixMs)
            }
        case let .fileDownloadRequest(id, name):
            body.append(0x52)
            body.appendBE(id)
            body.append(contentsOf: name.utf8)
        case let .fileOffer(id, name, size):
            guard let length = UInt16(exactly: name.utf8.count) else { return Data() }
            body.append(0x53)
            body.appendBE(id)
            body.appendBE(size)
            body.appendBE(length)
            body.append(contentsOf: name.utf8)
        case let .fileChunk(id, offset, data):
            body.append(0x54)
            body.appendBE(id)
            body.appendBE(offset)
            body.append(data)
        case let .fileComplete(id):
            body.append(0x55)
            body.appendBE(id)
        case let .fileAck(id, ok, message):
            body.append(0x56)
            body.appendBE(id)
            body.append(ok ? 1 : 0)
            body.append(contentsOf: message.utf8)
        case let .fileCancel(id):
            body.append(0x57)
            body.appendBE(id)
        case let .setPrivacyMode(enabled):
            body.append(0x41)
            body.append(enabled ? 1 : 0)
        default:
            break
        }
        var frame = Data(capacity: 4 + body.count)
        frame.appendBE(UInt32(body.count))
        frame.append(body)
        return frame
    }

    static func decode(payload: Data) -> ControlMessage? {
        guard !payload.isEmpty else { return nil }
        var r = ByteReader(payload)
        guard let type = r.readU8() else { return nil }
        switch type {
        case 0x01:
            guard let ver = r.readU16(),
                  let nonce = r.readBytes(32),
                  let osRaw = r.readU8(),
                  let os = ZhichiProto.HostOs(rawValue: osRaw),
                  let w = r.readU16(),
                  let h = r.readU16() else { return nil }
            return .authChallenge(version: ver, nonce: nonce, hostOs: os, width: w, height: h)
        case 0x03:
            guard let ok = r.readU8(),
                  let udpPort = r.readU16(),
                  let codecRaw = r.readU8(),
                  let codec = ZhichiProto.VideoCodec(rawValue: codecRaw),
                  let w = r.readU16(),
                  let h = r.readU16(),
                  let tok = r.readU64() else { return nil }
            return .authResult(ok: ok != 0, serverUdpPort: udpPort, codec: codec, width: w, height: h, sessionToken: tok)
        case 0x06 where payload.count == 1:
            return .displayUnavailable
        case 0x07:
            guard let count = r.readU16(), count <= 64 else { return nil }
            var titles: [String] = []
            for _ in 0..<count {
                guard let len = r.readU16(), len <= 1024,
                      let data = r.readBytes(Int(len)),
                      let title = String(data: data, encoding: .utf8) else { return nil }
                titles.append(title)
            }
            guard r.readRemaining().isEmpty else { return nil }
            return .windowList(titles)
        case 0x09 where payload.count == 1:
            return .windowUnavailable
        case 0x0A where payload.count == 1:
            return .windowCaptureFailed
        case 0x05:
            guard let c = r.readU64(), let s = r.readU64() else { return nil }
            return .pong(clientTsUs: c, serverTsUs: s)
        case 0x11:
            guard let fid = r.readU32(),
                  let codecRaw = r.readU8(),
                  let codec = ZhichiProto.VideoCodec(rawValue: codecRaw),
                  let flags = r.readU8(),
                  let pts = r.readU64() else { return nil }
            return .videoFrameTcp(frameId: fid, codec: codec, flags: flags, ptsUs: pts, data: r.readRemaining())
        case 0x12, 0x14:
            guard let seq = r.readU32(),
                  let codecRaw = r.readU8(),
                  let codec = ZhichiProto.AudioCodec(rawValue: codecRaw),
                  let sr = r.readU32(),
                  let ch = r.readU8(),
                  let pts = r.readU64() else { return nil }
            if type == 0x14 {
                return .micAudioFrame(seq: seq, codec: codec, sampleRate: sr, channels: ch, ptsUs: pts, data: r.readRemaining())
            }
            return .audioFrame(seq: seq, codec: codec, sampleRate: sr, channels: ch, ptsUs: pts, data: r.readRemaining())
        case 0x15 where payload.count == 2:
            guard let enabled = r.readU8(), enabled <= 1 else { return nil }
            return .micControl(enabled: enabled == 1)
        case 0x16 where payload.count == 3:
            guard let enabled = r.readU8(), enabled <= 1, let code = r.readU8() else { return nil }
            return .micState(enabled: enabled == 1, code: code)
        case 0x17 where payload.count == 3:
            guard let enabled = r.readU8(), enabled <= 1, let facing = r.readU8(), facing <= 1 else { return nil }
            return .cameraControl(enabled: enabled == 1, facing: facing)
        case 0x18 where payload.count == 3:
            guard let enabled = r.readU8(), enabled <= 1, let code = r.readU8() else { return nil }
            return .cameraState(enabled: enabled == 1, code: code)
        case 0x19 where (19...(18 + ZhichiProto.maxCameraFrame)).contains(payload.count):
            guard let seq = r.readU32(), let flags = r.readU8(),
                  let width = r.readU16(), let height = r.readU16(), let pts = r.readU64() else { return nil }
            return .cameraFrame(seq: seq, flags: flags, width: width, height: height, ptsUs: pts, data: r.readRemaining())
        case 0x27 where payload.count == 3:
            guard let slot = r.readU8(), slot < ZhichiProto.maxGamepadSlots,
                  let value = r.readU8(), value <= 1 else { return nil }
            return .gamepadConnect(slot: slot, connected: value == 1)
        case 0x28 where payload.count == 14:
            guard let slot = r.readU8(), slot < ZhichiProto.maxGamepadSlots,
                  let buttons = r.readU16(), let lt = r.readU8(), let rt = r.readU8(),
                  let lx = r.readU16(), let ly = r.readU16(),
                  let rx = r.readU16(), let ry = r.readU16() else { return nil }
            return .gamepadState(slot: slot, buttons: buttons, leftTrigger: lt, rightTrigger: rt,
                                 thumbLX: Int16(bitPattern: lx), thumbLY: Int16(bitPattern: ly),
                                 thumbRX: Int16(bitPattern: rx), thumbRY: Int16(bitPattern: ry))
        case 0x29 where payload.count == 4:
            guard let slot = r.readU8(), slot < ZhichiProto.maxGamepadSlots,
                  let large = r.readU8(), let small = r.readU8() else { return nil }
            return .gamepadRumble(slot: slot, largeMotor: large, smallMotor: small)
        case 0x30:
            guard let vis = r.readU8(),
                  let x = r.readI32(),
                  let y = r.readI32() else { return nil }
            return .cursorState(visible: vis != 0, x: x, y: y)
        case 0x32:
            guard let valid = r.readU8(),
                  let l = r.readI32(),
                  let t = r.readI32(),
                  let ri = r.readI32(),
                  let b = r.readI32() else { return nil }
            return .textCaretRect(valid: valid != 0, left: l, top: t, right: ri, bottom: b)
        case 0x40:
            guard r.remaining <= 256 * 1024, let str = String(data: r.readRemaining(), encoding: .utf8) else { return nil }
            return .clipboardText(str)
        case 0x43:
            guard (1...12 * 1024 * 1024).contains(r.remaining) else { return nil }
            return .clipboardImage(r.readRemaining())
        case 0x50:
            return r.remaining == 0 ? .fileListRequest : nil
        case 0x51:
            guard let count = r.readU16(), count <= 256 else { return nil }
            var files: [SharedFileEntry] = []
            for _ in 0..<count {
                guard let name = r.readFileName(), let size = r.readU64(),
                      let modified = r.readU64() else { return nil }
                files.append(SharedFileEntry(name: name, size: size, modifiedUnixMs: modified))
            }
            return r.remaining == 0 ? .fileListResponse(files) : nil
        case 0x52:
            guard let id = r.readU32(), let name = String(data: r.readRemaining(), encoding: .utf8),
                  !name.isEmpty else { return nil }
            return .fileDownloadRequest(transferId: id, name: name)
        case 0x53:
            guard let id = r.readU32(), let size = r.readU64(),
                  let name = r.readFileName(), r.remaining == 0 else { return nil }
            return .fileOffer(transferId: id, name: name, size: size)
        case 0x54:
            guard let id = r.readU32(), let offset = r.readU64(), r.remaining > 0 else { return nil }
            return .fileChunk(transferId: id, offset: offset, data: r.readRemaining())
        case 0x55, 0x57:
            guard let id = r.readU32(), r.remaining == 0 else { return nil }
            return type == 0x55 ? .fileComplete(transferId: id) : .fileCancel(transferId: id)
        case 0x56:
            guard let id = r.readU32(), let ok = r.readU8(), ok <= 1,
                  let message = String(data: r.readRemaining(), encoding: .utf8) else { return nil }
            return .fileAck(transferId: id, ok: ok == 1, message: message)
        case 0x42:
            guard let en = r.readU8(), let code = r.readU8() else { return nil }
            return .privacyModeState(enabled: en != 0, code: code)
        default:
            return nil
        }
    }
}

/// Multi-slot out-of-order resilient UDP video frame reassembler:
/// tolerates slight cross-frame datagram interleaving on virtual TUN/EasyTier links,
/// delivers completed frames immediately, and throttles keyframe requests on genuine loss.
final class UdpVideoAssembler {
    private struct FrameSlot {
        let frameId: UInt32
        let expectedCount: Int
        var receivedCount: Int
        var chunks: [Data?]
        let codec: ZhichiProto.VideoCodec
        let flags: UInt8
        let ptsUs: UInt64
    }

    private var slots: [UInt32: FrameSlot] = [:]
    private var lastDeliveredFrameId: UInt32 = 0
    private let maxActiveSlots = 4

    struct AssembledFrame {
        let frameId: UInt32
        let codec: ZhichiProto.VideoCodec
        let isKeyframe: Bool
        let ptsUs: UInt64
        let data: Data
    }

    func reset() {
        slots.removeAll(keepingCapacity: false)
        lastDeliveredFrameId = 0
    }

    func push(datagram: Data, expectedToken: UInt64, onDrop: () -> Void) -> AssembledFrame? {
        guard datagram.count > ZhichiProto.udpVideoHeaderLen else { return nil }
        var r = ByteReader(datagram)
        guard r.readU8() == ZhichiProto.udpMagicVideoChunk,
              let token = r.readU64(), token == expectedToken,
              let frameId = r.readU32(),
              let idx = r.readU16(),
              let cnt = r.readU16(), cnt > 0, idx < cnt,
              let codecRaw = r.readU8(),
              let codec = ZhichiProto.VideoCodec(rawValue: codecRaw),
              let flags = r.readU8(),
              let ptsUs = r.readU64() else { return nil }

        let payload = r.readRemaining()
        if lastDeliveredFrameId != 0 && frameId <= lastDeliveredFrameId && (lastDeliveredFrameId - frameId) < 10000 {
            return nil
        }

        if slots[frameId] == nil {
            if slots.count >= maxActiveSlots {
                if let oldestId = slots.keys.min() {
                    if let evicted = slots.removeValue(forKey: oldestId),
                       evicted.receivedCount < evicted.expectedCount {
                        onDrop()
                    }
                }
            }
            slots[frameId] = FrameSlot(
                frameId: frameId,
                expectedCount: Int(cnt),
                receivedCount: 0,
                chunks: Array(repeating: nil, count: Int(cnt)),
                codec: codec,
                flags: flags,
                ptsUs: ptsUs
            )
        }

        guard var slot = slots[frameId] else { return nil }
        let i = Int(idx)
        if i < slot.chunks.count && slot.chunks[i] == nil {
            slot.chunks[i] = payload
            slot.receivedCount += 1
        }

        if slot.receivedCount == slot.expectedCount {
            slots.removeValue(forKey: frameId)
            // Evict any strictly older incomplete frames
            var droppedOlder = false
            for key in Array(slots.keys) where key < frameId && (frameId - key) < 10000 {
                if let old = slots.removeValue(forKey: key), old.receivedCount < old.expectedCount {
                    droppedOlder = true
                }
            }
            if droppedOlder && (slot.flags & ZhichiProto.videoFlagKeyframe) == 0 {
                onDrop()
            }

            var totalLen = 0
            for c in slot.chunks { totalLen += c?.count ?? 0 }
            var full = Data(capacity: totalLen)
            for c in slot.chunks {
                if let c { full.append(c) }
            }
            lastDeliveredFrameId = frameId
            return AssembledFrame(
                frameId: frameId,
                codec: slot.codec,
                isKeyframe: (slot.flags & ZhichiProto.videoFlagKeyframe) != 0,
                ptsUs: slot.ptsUs,
                data: full
            )
        } else {
            slots[frameId] = slot
        }
        return nil
    }
}

private struct ByteReader {
    private let data: Data
    private var offset: Int

    init(_ data: Data) {
        self.data = data
        self.offset = data.startIndex
    }

    var remaining: Int { data.endIndex - offset }

    mutating func readFileName() -> String? {
        guard let n = readU16(), n > 0, let bytes = readBytes(Int(n)) else { return nil }
        return String(data: bytes, encoding: .utf8)
    }

    mutating func readU8() -> UInt8? {
        guard offset < data.endIndex else { return nil }
        let v = data[offset]
        offset += 1
        return v
    }

    mutating func readU16() -> UInt16? {
        guard offset + 2 <= data.endIndex else { return nil }
        let v = (UInt16(data[offset]) << 8) | UInt16(data[offset + 1])
        offset += 2
        return v
    }

    mutating func readU32() -> UInt32? {
        guard offset + 4 <= data.endIndex else { return nil }
        let v = (UInt32(data[offset]) << 24)
            | (UInt32(data[offset + 1]) << 16)
            | (UInt32(data[offset + 2]) << 8)
            | UInt32(data[offset + 3])
        offset += 4
        return v
    }

    mutating func readI32() -> Int32? {
        guard let u = readU32() else { return nil }
        return Int32(bitPattern: u)
    }

    mutating func readU64() -> UInt64? {
        guard offset + 8 <= data.endIndex else { return nil }
        var v: UInt64 = 0
        for i in 0..<8 {
            v = (v << 8) | UInt64(data[offset + i])
        }
        offset += 8
        return v
    }

    mutating func readBytes(_ count: Int) -> Data? {
        guard offset + count <= data.endIndex else { return nil }
        let slice = data.subdata(in: offset..<(offset + count))
        offset += count
        return slice
    }

    mutating func readRemaining() -> Data {
        let slice = data.subdata(in: offset..<data.endIndex)
        offset = data.endIndex
        return slice
    }
}

private extension Data {
    mutating func appendBE<T: FixedWidthInteger>(_ value: T) {
        var be = value.bigEndian
        Swift.withUnsafeBytes(of: &be) { append(contentsOf: $0) }
    }
}
