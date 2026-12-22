import Foundation

/// Handles streaming bidirectional file transfers (0x50..0x57) for a single client session.
final class MacFileShareSession {
    private static let maxFileSize: UInt64 = 2 * 1024 * 1024 * 1024
    private static let chunkSize: Int = 64 * 1024

    private let shareDirProvider: () -> URL
    private let sendControl: (MacOutgoingMessage) -> Void
    private let sendBulk: (MacOutgoingMessage, @escaping () -> Void) -> Void

    private let ioQueue = DispatchQueue(label: "com.zhichi.mac.fileshare", qos: .utility)
    private var activeUpload: ActiveUpload?
    private var downloadCancelFlag: CancelBox?
    private var closed = false

    private final class CancelBox {
        private let lock = NSLock()
        private var cancelled = false
        var isCancelled: Bool {
            lock.lock()
            defer { lock.unlock() }
            return cancelled
        }
        func cancel() {
            lock.lock()
            cancelled = true
            lock.unlock()
        }
    }

    private final class ActiveUpload {
        let id: UInt32
        let partURL: URL
        let dirURL: URL
        let name: String
        let expectedSize: UInt64
        var handle: FileHandle?
        var written: UInt64 = 0

        init(id: UInt32, dirURL: URL, name: String, size: UInt64) throws {
            let fm = FileManager.default
            try fm.createDirectory(at: dirURL, withIntermediateDirectories: true)
            let part = dirURL.appendingPathComponent(".\(id).zhichi.part")
            try? fm.removeItem(at: part)
            guard fm.createFile(atPath: part.path, contents: nil) else {
                throw NSError(domain: "ZhichiFileShare", code: -1, userInfo: [NSLocalizedDescriptionKey: "无法创建临时文件"])
            }
            self.id = id
            self.partURL = part
            self.dirURL = dirURL
            self.name = name
            self.expectedSize = size
            self.handle = try FileHandle(forWritingTo: part)
        }

        func append(offset: UInt64, data: Data) throws {
            guard offset == written, !data.isEmpty, UInt64(data.count) <= expectedSize - written else {
                throw NSError(domain: "ZhichiFileShare", code: -2, userInfo: [NSLocalizedDescriptionKey: "文件分块无效"])
            }
            try handle?.write(contentsOf: data)
            written += UInt64(data.count)
        }

        func finish() throws -> String {
            try handle?.synchronize()
            try handle?.close()
            handle = nil
            guard written == expectedSize else {
                throw NSError(domain: "ZhichiFileShare", code: -3, userInfo: [NSLocalizedDescriptionKey: "文件不完整"])
            }
            let fm = FileManager.default
            let nsName = name as NSString
            let ext = nsName.pathExtension
            let stem = ext.isEmpty ? name : nsName.deletingPathExtension

            for n in 0..<10_000 {
                let candidate: String
                if n == 0 {
                    candidate = name
                } else if ext.isEmpty {
                    candidate = "\(stem) (\(n))"
                } else {
                    candidate = "\(stem) (\(n)).\(ext)"
                }
                let dst = dirURL.appendingPathComponent(candidate)
                if !fm.fileExists(atPath: dst.path) {
                    try fm.moveItem(at: partURL, to: dst)
                    return candidate
                }
            }
            throw NSError(domain: "ZhichiFileShare", code: -4, userInfo: [NSLocalizedDescriptionKey: "文件重名过多"])
        }

        func cleanup() {
            try? handle?.close()
            handle = nil
            try? FileManager.default.removeItem(at: partURL)
        }
    }

    init(
        shareDirProvider: @escaping () -> URL,
        sendControl: @escaping (MacOutgoingMessage) -> Void,
        sendBulk: @escaping (MacOutgoingMessage, @escaping () -> Void) -> Void
    ) {
        self.shareDirProvider = shareDirProvider
        self.sendControl = sendControl
        self.sendBulk = sendBulk
    }

    func close() {
        ioQueue.async { [weak self] in
            guard let self else { return }
            self.closed = true
            self.downloadCancelFlag?.cancel()
            self.downloadCancelFlag = nil
            self.activeUpload?.cleanup()
            self.activeUpload = nil
        }
    }

    func handle(_ msg: MacIncomingMessage) {
        ioQueue.async { [weak self] in
            guard let self, !self.closed else { return }
            switch msg {
            case .fileListRequest:
                self.handleList()
            case let .fileDownloadRequest(id, name):
                self.handleDownload(id: id, rawName: name)
            case let .fileOffer(id, name, size):
                self.handleOffer(id: id, rawName: name, size: size)
            case let .fileChunk(id, offset, data):
                self.handleChunk(id: id, offset: offset, data: data)
            case let .fileComplete(id):
                self.handleComplete(id: id)
            case let .fileCancel(id):
                self.handleCancel(id: id)
            case let .fileAck(id, _, _):
                if self.activeUpload?.id == id {
                    self.activeUpload?.cleanup()
                    self.activeUpload = nil
                }
            default:
                break
            }
        }
    }

    private func handleList() {
        let dir = shareDirProvider()
        let fm = FileManager.default
        do {
            try fm.createDirectory(at: dir, withIntermediateDirectories: true)
            let urls = try fm.contentsOfDirectory(
                at: dir,
                includingPropertiesForKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .contentModificationDateKey],
                options: [.skipsHiddenFiles]
            )
            var entries: [MacSharedFileEntry] = []
            for url in urls {
                guard let name = Self.sanitizeFilename(url.lastPathComponent) else { continue }
                let vals = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .contentModificationDateKey])
                guard vals?.isRegularFile == true, vals?.isSymbolicLink != true else { continue }
                let size = UInt64(max(0, vals?.fileSize ?? 0))
                let modMs = UInt64(max(0.0, (vals?.contentModificationDate?.timeIntervalSince1970 ?? 0.0) * 1000.0))
                entries.append(MacSharedFileEntry(name: name, size: size, modifiedUnixMs: modMs))
            }
            entries.sort { $0.modifiedUnixMs > $1.modifiedUnixMs }
            if entries.count > 256 {
                entries = Array(entries.prefix(256))
            }
            sendControl(.fileListResponse(entries))
        } catch {
            sendControl(.fileAck(transferId: 0, ok: false, message: "无法读取共享文件夹"))
        }
    }

    private func handleOffer(id: UInt32, rawName: String, size: UInt64) {
        activeUpload?.cleanup()
        activeUpload = nil
        guard let name = Self.sanitizeFilename(rawName) else {
            sendControl(.fileAck(transferId: id, ok: false, message: "文件名无效"))
            return
        }
        guard size <= Self.maxFileSize else {
            sendControl(.fileAck(transferId: id, ok: false, message: "文件超过 2 GiB"))
            return
        }
        do {
            activeUpload = try ActiveUpload(id: id, dirURL: shareDirProvider(), name: name, size: size)
        } catch {
            sendControl(.fileAck(transferId: id, ok: false, message: error.localizedDescription))
        }
    }

    private func handleChunk(id: UInt32, offset: UInt64, data: Data) {
        guard let upload = activeUpload, upload.id == id else { return }
        do {
            try upload.append(offset: offset, data: data)
        } catch {
            upload.cleanup()
            activeUpload = nil
            sendControl(.fileAck(transferId: id, ok: false, message: error.localizedDescription))
        }
    }

    private func handleComplete(id: UInt32) {
        guard let upload = activeUpload, upload.id == id else { return }
        activeUpload = nil
        do {
            let finalName = try upload.finish()
            sendControl(.fileAck(transferId: id, ok: true, message: finalName))
        } catch {
            upload.cleanup()
            sendControl(.fileAck(transferId: id, ok: false, message: error.localizedDescription))
        }
    }

    private func handleCancel(id: UInt32) {
        if activeUpload?.id == id {
            activeUpload?.cleanup()
            activeUpload = nil
        }
        downloadCancelFlag?.cancel()
    }

    private func handleDownload(id: UInt32, rawName: String) {
        downloadCancelFlag?.cancel()
        let cancel = CancelBox()
        downloadCancelFlag = cancel

        guard let name = Self.sanitizeFilename(rawName) else {
            sendControl(.fileAck(transferId: id, ok: false, message: "文件名无效"))
            return
        }
        let url = shareDirProvider().appendingPathComponent(name)
        let vals = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
        guard vals?.isRegularFile == true, vals?.isSymbolicLink != true else {
            sendControl(.fileAck(transferId: id, ok: false, message: "文件不可用"))
            return
        }
        let size = UInt64(max(0, vals?.fileSize ?? 0))
        guard size <= Self.maxFileSize else {
            sendControl(.fileAck(transferId: id, ok: false, message: "文件超过 2 GiB"))
            return
        }
        guard let fh = try? FileHandle(forReadingFrom: url) else {
            sendControl(.fileAck(transferId: id, ok: false, message: "无法打开文件"))
            return
        }

        DispatchQueue.global(qos: .utility).async { [weak self] in
            defer { try? fh.close() }
            guard let self else { return }
            let sema = DispatchSemaphore(value: 0)
            self.sendBulk(.fileOffer(transferId: id, name: name, size: size)) { sema.signal() }
            sema.wait()

            var offset: UInt64 = 0
            while offset < size && !cancel.isCancelled {
                let toRead = Int(min(UInt64(Self.chunkSize), size - offset))
                let chunk: Data
                do {
                    chunk = try fh.read(upToCount: toRead) ?? Data()
                } catch {
                    self.sendControl(.fileAck(transferId: id, ok: false, message: "读取文件失败"))
                    return
                }
                if chunk.isEmpty { break }
                let curOffset = offset
                offset += UInt64(chunk.count)
                self.sendBulk(.fileChunk(transferId: id, offset: curOffset, data: chunk)) { sema.signal() }
                sema.wait()
            }

            if !cancel.isCancelled {
                self.sendBulk(.fileComplete(transferId: id)) { sema.signal() }
                sema.wait()
            }
        }
    }

    static func sanitizeFilename(_ name: String) -> String? {
        guard !name.isEmpty, name.utf8.count <= 200 else { return nil }
        if name.hasSuffix(".") || name.hasSuffix(" ") { return nil }
        if name.lowercased().hasSuffix(".zhichi.part") { return nil }
        let forbidden = CharacterSet(charactersIn: "/\\:*?\"<>|").union(.controlCharacters)
        if name.rangeOfCharacter(from: forbidden) != nil { return nil }
        let base = name.split(separator: ".", maxSplits: 1, omittingEmptySubsequences: false)
            .first?
            .trimmingCharacters(in: .whitespaces)
            .uppercased() ?? ""
        let reserved: Set<String> = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        if reserved.contains(base) { return nil }
        if (base.hasPrefix("COM") || base.hasPrefix("LPT")), base.count == 4,
           let last = base.last, "0123456789".contains(last) {
            return nil
        }
        return name
    }
}
