import CryptoKit
import Foundation

enum MacProto {
    static let protocolVersion: UInt16 = 4
    static let maxFrameLen: Int = 16 * 1024 * 1024
    static let maxClipboardImage: Int = 12 * 1024 * 1024
    static let videoFlagKeyframe: UInt8 = 0x01

    enum HostOs: UInt8 {
        case windows = 1
        case macOS = 2
    }

    enum VideoCodec: UInt8 {
        case h265 = 1
        case h264 = 2
        case h265_444 = 3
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

    enum VideoControlAction: UInt8 {
        case requestKeyFrame = 1
        case updateConfig = 2
        case setTransportTcp = 3
        case setTransportUdp = 4
    }

    static func verifyAuthHMAC(
        secret: String,
        nonce: Data,
        provided: Data,
        display: (UInt16, UInt16)?,
        displayPrimary: Bool,
        fps: UInt8,
        windowMode: Bool
    ) -> Bool {
        guard provided.count == 32 else { return false }
        let key = SymmetricKey(data: Data(secret.utf8))
        var mac = HMAC<SHA256>(key: key)
        let domain: String
        if windowMode {
            domain = "zhichi-window-v3"
        } else if display != nil {
            domain = displayPrimary ? "zhichi-primary-display-v4" : "zhichi-display-v2"
        } else {
            domain = "zhichi-v1"
        }
        mac.update(data: Data(domain.utf8))
        mac.update(data: nonce)
        if let (w, h) = display {
            var extra = Data(capacity: 5)
            extra.appendBE(w)
            extra.appendBE(h)
            extra.append(fps)
            mac.update(data: extra)
        }
        let expected = Data(mac.finalize())
        return expected == provided
    }

    static func sha256(_ data: Data) -> Data {
        Data(SHA256.hash(data: data))
    }
}

struct MacSharedFileEntry: Equatable {
    let name: String
    let size: UInt64
    let modifiedUnixMs: UInt64
}

enum MacIncomingMessage {
    case authResponse(
        hmac: Data,
        clientUdpPort: UInt16,
        preferCodec: MacProto.VideoCodec,
        targetFps: UInt8,
        bitrateKbps: UInt32,
        display: (UInt16, UInt16)?,
        displayPrimary: Bool,
        windowMode: Bool
    )
    case ping(clientTsUs: UInt64)
    case videoControl(action: MacProto.VideoControlAction, codec: MacProto.VideoCodec, fps: UInt8, bitrateKbps: UInt32)
    case audioControl(enabled: Bool)
    case mouseMoveRelative(dx: Int16, dy: Int16)
    case mouseMoveAbsolute(x: Int32, y: Int32)
    case mouseButton(button: MacProto.MouseButton, down: Bool)
    case mouseWheel(dx: Int16, dy: Int16)
    case keyEvent(usbHid: UInt16, down: Bool)
    case clipboardText(String)
    case clipboardImage(Data)
    case fileListRequest
    case fileDownloadRequest(transferId: UInt32, name: String)
    case fileOffer(transferId: UInt32, name: String, size: UInt64)
    case fileChunk(transferId: UInt32, offset: UInt64, data: Data)
    case fileComplete(transferId: UInt32)
    case fileAck(transferId: UInt32, ok: Bool, message: String)
    case fileCancel(transferId: UInt32)
    case unsupported(UInt8)

    static func decode(payload: Data) -> MacIncomingMessage? {
        guard !payload.isEmpty else { return nil }
        var r = MacByteReader(payload)
        guard let op = r.readU8() else { return nil }
        switch op {
        case 0x02:
            guard let hmac = r.readBytes(32),
                  let udpPort = r.readU16(),
                  let codecRaw = r.readU8(),
                  let codec = MacProto.VideoCodec(rawValue: codecRaw),
                  let fps = r.readU8(),
                  let bitrate = r.readU32() else { return nil }
            let rem = r.remainingCount
            var display: (UInt16, UInt16)? = nil
            var displayPrimary = false
            var windowMode = false
            if rem == 1 {
                guard let flag = r.readU8(), flag == 1 else { return nil }
                windowMode = true
            } else if rem == 4 {
                guard let w = r.readU16(), let h = r.readU16() else { return nil }
                display = (w, h)
            } else if rem == 5 {
                guard let w = r.readU16(), let h = r.readU16(), let flag = r.readU8(), flag == 1 else { return nil }
                display = (w, h)
                displayPrimary = true
            } else if rem != 0 {
                return nil
            }
            return .authResponse(
                hmac: hmac,
                clientUdpPort: udpPort,
                preferCodec: codec,
                targetFps: fps,
                bitrateKbps: bitrate,
                display: display,
                displayPrimary: displayPrimary,
                windowMode: windowMode
            )
        case 0x04:
            guard let ts = r.readU64() else { return nil }
            return .ping(clientTsUs: ts)
        case 0x10:
            guard let actionRaw = r.readU8(),
                  let action = MacProto.VideoControlAction(rawValue: actionRaw),
                  let codecRaw = r.readU8(),
                  let codec = MacProto.VideoCodec(rawValue: codecRaw),
                  let fps = r.readU8(),
                  let bitrate = r.readU32() else { return nil }
            return .videoControl(action: action, codec: codec, fps: fps, bitrateKbps: bitrate)
        case 0x13:
            guard let enabled = r.readU8() else { return nil }
            return .audioControl(enabled: enabled != 0)
        case 0x20:
            guard let dx = r.readI16(), let dy = r.readI16() else { return nil }
            return .mouseMoveRelative(dx: dx, dy: dy)
        case 0x21:
            guard let x = r.readI32(), let y = r.readI32() else { return nil }
            return .mouseMoveAbsolute(x: x, y: y)
        case 0x22:
            guard let btnRaw = r.readU8(),
                  let btn = MacProto.MouseButton(rawValue: btnRaw),
                  let down = r.readU8() else { return nil }
            return .mouseButton(button: btn, down: down != 0)
        case 0x23:
            guard let dx = r.readI16(), let dy = r.readI16() else { return nil }
            return .mouseWheel(dx: dx, dy: dy)
        case 0x24:
            guard let hid = r.readU16(), let down = r.readU8() else { return nil }
            return .keyEvent(usbHid: hid, down: down != 0)
        case 0x40:
            let data = r.readRemaining()
            guard let text = String(data: data, encoding: .utf8) else { return nil }
            return .clipboardText(text)
        case 0x43:
            let data = r.readRemaining()
            guard !data.isEmpty, data.count <= MacProto.maxClipboardImage else { return nil }
            return .clipboardImage(data)
        case 0x50 where payload.count == 1:
            return .fileListRequest
        case 0x52:
            guard let id = r.readU32(),
                  let name = String(data: r.readRemaining(), encoding: .utf8),
                  !name.isEmpty else { return nil }
            return .fileDownloadRequest(transferId: id, name: name)
        case 0x53:
            guard let id = r.readU32(),
                  let size = r.readU64(),
                  let len = r.readU16(), len > 0,
                  let nameData = r.readBytes(Int(len)),
                  let name = String(data: nameData, encoding: .utf8),
                  r.remainingCount == 0 else { return nil }
            return .fileOffer(transferId: id, name: name, size: size)
        case 0x54:
            guard let id = r.readU32(), let offset = r.readU64() else { return nil }
            let data = r.readRemaining()
            guard !data.isEmpty else { return nil }
            return .fileChunk(transferId: id, offset: offset, data: data)
        case 0x55:
            guard let id = r.readU32(), r.remainingCount == 0 else { return nil }
            return .fileComplete(transferId: id)
        case 0x56:
            guard let id = r.readU32(), let ok = r.readU8(),
                  let msg = String(data: r.readRemaining(), encoding: .utf8) else { return nil }
            return .fileAck(transferId: id, ok: ok != 0, message: msg)
        case 0x57:
            guard let id = r.readU32(), r.remainingCount == 0 else { return nil }
            return .fileCancel(transferId: id)
        default:
            return .unsupported(op)
        }
    }
}

enum MacOutgoingMessage {
    case authChallenge(version: UInt16, nonce: Data, hostOs: MacProto.HostOs, width: UInt16, height: UInt16)
    case authResult(ok: Bool, serverUdpPort: UInt16, codec: MacProto.VideoCodec, width: UInt16, height: UInt16, sessionToken: UInt64)
    case displayUnavailable
    case windowUnavailable
    case pong(clientTsUs: UInt64, serverTsUs: UInt64)
    case videoFrameTcp(frameId: UInt32, codec: MacProto.VideoCodec, flags: UInt8, ptsUs: UInt64, data: Data)
    case audioFrame(seq: UInt32, codec: MacProto.AudioCodec, sampleRate: UInt32, channels: UInt8, ptsUs: UInt64, data: Data)
    case clipboardText(String)
    case clipboardImage(Data)
    case fileListResponse([MacSharedFileEntry])
    case fileOffer(transferId: UInt32, name: String, size: UInt64)
    case fileChunk(transferId: UInt32, offset: UInt64, data: Data)
    case fileComplete(transferId: UInt32)
    case fileAck(transferId: UInt32, ok: Bool, message: String)
    case fileCancel(transferId: UInt32)

    func encodeFramed() -> Data {
        var body = Data()
        switch self {
        case let .authChallenge(version, nonce, hostOs, width, height):
            body.reserveCapacity(40)
            body.append(0x01)
            body.appendBE(version)
            body.append(nonce)
            body.append(hostOs.rawValue)
            body.appendBE(width)
            body.appendBE(height)
        case let .authResult(ok, serverUdpPort, codec, width, height, sessionToken):
            body.reserveCapacity(17)
            body.append(0x03)
            body.append(ok ? 1 : 0)
            body.appendBE(serverUdpPort)
            body.append(codec.rawValue)
            body.appendBE(width)
            body.appendBE(height)
            body.appendBE(sessionToken)
        case .displayUnavailable:
            body.append(0x06)
        case .windowUnavailable:
            body.append(0x09)
        case let .pong(clientTsUs, serverTsUs):
            body.reserveCapacity(17)
            body.append(0x05)
            body.appendBE(clientTsUs)
            body.appendBE(serverTsUs)
        case let .videoFrameTcp(frameId, codec, flags, ptsUs, data):
            body.reserveCapacity(15 + data.count)
            body.append(0x11)
            body.appendBE(frameId)
            body.append(codec.rawValue)
            body.append(flags)
            body.appendBE(ptsUs)
            body.append(data)
        case let .audioFrame(seq, codec, sampleRate, channels, ptsUs, data):
            body.reserveCapacity(19 + data.count)
            body.append(0x12)
            body.appendBE(seq)
            body.append(codec.rawValue)
            body.appendBE(sampleRate)
            body.append(channels)
            body.appendBE(ptsUs)
            body.append(data)
        case let .clipboardText(text):
            let utf8 = Data(text.utf8)
            body.reserveCapacity(1 + utf8.count)
            body.append(0x40)
            body.append(utf8)
        case let .clipboardImage(data):
            body.reserveCapacity(1 + data.count)
            body.append(0x43)
            body.append(data)
        case let .fileListResponse(entries):
            body.append(0x51)
            body.appendBE(UInt16(min(entries.count, 256)))
            for entry in entries.prefix(256) {
                let utf8 = Data(entry.name.utf8)
                guard let len = UInt16(exactly: utf8.count) else { continue }
                body.appendBE(len)
                body.append(utf8)
                body.appendBE(entry.size)
                body.appendBE(entry.modifiedUnixMs)
            }
        case let .fileOffer(id, name, size):
            let utf8 = Data(name.utf8)
            guard let len = UInt16(exactly: utf8.count) else { return Data() }
            body.append(0x53)
            body.appendBE(id)
            body.appendBE(size)
            body.appendBE(len)
            body.append(utf8)
        case let .fileChunk(id, offset, data):
            body.reserveCapacity(13 + data.count)
            body.append(0x54)
            body.appendBE(id)
            body.appendBE(offset)
            body.append(data)
        case let .fileComplete(id):
            body.append(0x55)
            body.appendBE(id)
        case let .fileAck(id, ok, message):
            let utf8 = Data(message.utf8)
            body.reserveCapacity(6 + utf8.count)
            body.append(0x56)
            body.appendBE(id)
            body.append(ok ? 1 : 0)
            body.append(utf8)
        case let .fileCancel(id):
            body.append(0x57)
            body.appendBE(id)
        }
        var frame = Data(capacity: 4 + body.count)
        frame.appendBE(UInt32(body.count))
        frame.append(body)
        return frame
    }
}

struct MacByteReader {
    private let data: Data
    private var offset: Int

    init(_ data: Data) {
        self.data = data
        self.offset = data.startIndex
    }

    var remainingCount: Int {
        data.endIndex - offset
    }

    mutating func readU8() -> UInt8? {
        guard remainingCount >= 1 else { return nil }
        let v = data[offset]
        offset += 1
        return v
    }

    mutating func readU16() -> UInt16? {
        guard remainingCount >= 2 else { return nil }
        let v = (UInt16(data[offset]) << 8) | UInt16(data[offset + 1])
        offset += 2
        return v
    }

    mutating func readI16() -> Int16? {
        readU16().map { Int16(bitPattern: $0) }
    }

    mutating func readU32() -> UInt32? {
        guard remainingCount >= 4 else { return nil }
        let v = (UInt32(data[offset]) << 24)
            | (UInt32(data[offset + 1]) << 16)
            | (UInt32(data[offset + 2]) << 8)
            | UInt32(data[offset + 3])
        offset += 4
        return v
    }

    mutating func readI32() -> Int32? {
        readU32().map { Int32(bitPattern: $0) }
    }

    mutating func readU64() -> UInt64? {
        guard let hi = readU32(), let lo = readU32() else { return nil }
        return (UInt64(hi) << 32) | UInt64(lo)
    }

    mutating func readBytes(_ count: Int) -> Data? {
        guard count >= 0, remainingCount >= count else { return nil }
        let slice = data[offset..<(offset + count)]
        offset += count
        return Data(slice)
    }

    mutating func readRemaining() -> Data {
        let slice = data[offset..<data.endIndex]
        offset = data.endIndex
        return Data(slice)
    }
}

extension Data {
    mutating func appendBE(_ value: UInt16) {
        var be = value.bigEndian
        Swift.withUnsafeBytes(of: &be) { append(contentsOf: $0) }
    }

    mutating func appendBE(_ value: UInt32) {
        var be = value.bigEndian
        Swift.withUnsafeBytes(of: &be) { append(contentsOf: $0) }
    }

    mutating func appendBE(_ value: UInt64) {
        var be = value.bigEndian
        Swift.withUnsafeBytes(of: &be) { append(contentsOf: $0) }
    }
}
