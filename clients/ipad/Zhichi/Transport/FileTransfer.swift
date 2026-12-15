import Foundation

struct FileTransferProgress {
    let transferId: UInt32
    let fileName: String
    let isUpload: Bool
    var bytesTransferred: UInt64
    var totalBytes: UInt64
}

// Only directories created here are eligible for automatic removal.
final class TemporaryTransferFile {
    let url: URL
    private let directory: URL

    init(name: String) throws {
        guard FileTransfer.validName(name) else { throw CocoaError(.fileWriteInvalidFileName) }
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        url = directory.appendingPathComponent(name, isDirectory: false)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
    }

    deinit { try? FileManager.default.removeItem(at: directory) }
}

final class UploadSource {
    private let scopedURL: URL?
    private let temporary: TemporaryTransferFile?
    let handle: FileHandle
    let size: UInt64

    init(url: URL, temporary: TemporaryTransferFile?) throws {
        let scoped = url.startAccessingSecurityScopedResource()
        do {
            let file = try FileHandle(forReadingFrom: url)
            let length = try file.seekToEnd()
            try file.seek(toOffset: 0)
            handle = file
            size = length
            scopedURL = scoped ? url : nil
            self.temporary = temporary
        } catch {
            if scoped { url.stopAccessingSecurityScopedResource() }
            throw error
        }
    }

    deinit {
        try? handle.close()
        scopedURL?.stopAccessingSecurityScopedResource()
    }
}

// State belongs to ZhichiSession's serial network queue. Only the upload worker reads source.handle.
final class FileTransfer {
    static let maxSize: UInt64 = 2 * 1024 * 1024 * 1024
    static let chunkSize = 64 * 1024
    static func validName(_ name: String) -> Bool {
        !name.isEmpty && name.utf8.count <= 200 &&
        !name.hasSuffix(".") && !name.hasSuffix(" ") &&
        name.rangeOfCharacter(from: CharacterSet(charactersIn: "/\\:*?\"<>|").union(.controlCharacters)) == nil
    }

    let id = UInt32.random(in: 1...UInt32.max)
    var progress: FileTransferProgress
    var source: UploadSource?
    var destination: TemporaryTransferFile?
    var output: FileHandle?
    var awaitingAck = false
    var lastProgress = Date.distantPast
    var lastActivity = Date()

    init(name: String, upload: Bool, size: UInt64) {
        progress = FileTransferProgress(transferId: id, fileName: name, isUpload: upload,
                                        bytesTransferred: 0, totalBytes: size)
    }

    deinit { try? output?.close() }
}
