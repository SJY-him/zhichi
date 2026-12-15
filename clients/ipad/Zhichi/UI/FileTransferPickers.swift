import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

struct TransferDocumentPicker: UIViewControllerRepresentable {
    let session: ZhichiSession
    @Binding var presented: Bool

    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        let owner: TransferDocumentPicker
        let generation: UUID
        init(_ owner: TransferDocumentPicker) {
            self.owner = owner
            generation = owner.session.pickerGeneration
        }

        func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
            owner.presented = false
            guard owner.session.pickerGeneration == generation else { return }
            if let url = urls.first { owner.session.sendFile(at: url) }
        }

        func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
            owner.presented = false
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.data], asCopy: false)
        picker.delegate = context.coordinator
        picker.allowsMultipleSelection = false
        return picker
    }

    func updateUIViewController(_ controller: UIDocumentPickerViewController, context: Context) {}
}

struct TransferPhotoPicker: UIViewControllerRepresentable {
    let session: ZhichiSession
    @Binding var presented: Bool

    private enum Selection {
        case image(Data, String)
        case file(TemporaryTransferFile)
    }

    final class Coordinator: NSObject, PHPickerViewControllerDelegate {
        let owner: TransferPhotoPicker
        let generation: UUID
        init(_ owner: TransferPhotoPicker) {
            self.owner = owner
            generation = owner.session.pickerGeneration
        }

        func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
            owner.presented = false
            guard let provider = results.first?.itemProvider else { return }
            let session = owner.session
            let video = provider.hasItemConformingToTypeIdentifier(UTType.movie.identifier)
            let kind: UTType = video ? .movie : .image
            let suggested = provider.suggestedName
            let generation = self.generation
            provider.loadFileRepresentation(forTypeIdentifier: kind.identifier) { [weak session] url, _ in
                // The provider's URL is valid only inside this callback. Stage videos on disk.
                let staged = Result { () throws -> Selection in
                    guard let url else { throw CocoaError(.fileReadUnknown) }
                    let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize
                    if let size, size > Int(FileTransfer.maxSize) { throw CocoaError(.fileReadTooLarge) }
                    let stem = ((suggested ?? "") as NSString).deletingPathExtension
                    let ext = url.pathExtension
                    let base = stem.isEmpty ? (video ? "视频" : "照片") : stem
                    let name = ext.isEmpty ? base : base + "." + ext
                    if !video, let size, size <= 6 * 1024 * 1024 {
                        return .image(try Data(contentsOf: url), name)
                    }
                    let file = try TemporaryTransferFile(name: name)
                    try FileManager.default.copyItem(at: url, to: file.url)
                    return .file(file)
                }
                DispatchQueue.main.async { [weak session] in
                    guard let session, session.pickerGeneration == generation else { return }
                    switch staged {
                    case let .success(.image(data, name)): session.sendImageData(data, suggestedName: name)
                    case let .success(.file(file)): session.sendPickedMedia(file)
                    case .failure: session.mediaPickerFailed()
                    }
                }
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIViewController(context: Context) -> PHPickerViewController {
        var config = PHPickerConfiguration()
        config.filter = .any(of: [.images, .videos])
        config.selectionLimit = 1
        config.preferredAssetRepresentationMode = .current
        let picker = PHPickerViewController(configuration: config)
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: PHPickerViewController, context: Context) {}
}

// Anchor the popover to the active session's view, including in split view and Stage Manager.
struct DownloadSharePresenter: UIViewControllerRepresentable {
    let url: URL?
    let onDismiss: () -> Void

    final class Anchor: UIViewController, UIAdaptivePresentationControllerDelegate {
        var url: URL?
        var onDismiss: (() -> Void)?
        private weak var activity: UIActivityViewController?
        private var shown: URL?

        override func viewDidAppear(_ animated: Bool) {
            super.viewDidAppear(animated)
            presentIfNeeded()
        }

        override func viewDidLayoutSubviews() {
            super.viewDidLayoutSubviews()
            activity?.popoverPresentationController?.sourceRect = anchorRect
        }

        private var anchorRect: CGRect {
            CGRect(x: view.bounds.midX, y: view.bounds.midY, width: 1, height: 1)
        }

        func presentIfNeeded() {
            guard let url else {
                activity?.dismiss(animated: false)
                shown = nil
                return
            }
            guard viewIfLoaded?.window != nil, shown != url, presentedViewController == nil else { return }
            let sheet = UIActivityViewController(activityItems: [url], applicationActivities: nil)
            sheet.modalPresentationStyle = .popover
            if let popover = sheet.popoverPresentationController {
                popover.sourceView = view
                popover.sourceRect = anchorRect
                popover.permittedArrowDirections = []
            }
            sheet.presentationController?.delegate = self
            sheet.completionWithItemsHandler = { [weak self] _, _, _, _ in
                DispatchQueue.main.async { self?.finished(url) }
            }
            activity = sheet
            shown = url
            present(sheet, animated: true)
        }

        func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
            if let shown { finished(shown) }
        }

        private func finished(_ value: URL) {
            guard shown == value, url == value else { return }
            url = nil
            onDismiss?()
        }
    }

    func makeUIViewController(context: Context) -> Anchor {
        let controller = Anchor()
        controller.view.backgroundColor = .clear
        controller.view.isUserInteractionEnabled = false
        return controller
    }

    func updateUIViewController(_ controller: Anchor, context: Context) {
        controller.url = url
        controller.onDismiss = onDismiss
        DispatchQueue.main.async { controller.presentIfNeeded() }
    }
}
