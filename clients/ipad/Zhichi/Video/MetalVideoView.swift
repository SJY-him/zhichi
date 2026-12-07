import CoreVideo
import Metal
import MetalKit
import SwiftUI

struct RenderUniforms {
    var scale: SIMD2<Float>
    var offset: SIMD2<Float>
}

/// Zero-copy Metal NV12 renderer consuming `CVPixelBuffer`s directly from VideoToolbox.
final class MetalVideoRenderer: NSObject, MTKViewDelegate {
    private let device: MTLDevice
    private let commandQueue: MTLCommandQueue
    private let pipelineState: MTLRenderPipelineState
    private var textureCache: CVMetalTextureCache?

    private let lock = NSLock()
    private var latestPixelBuffer: CVPixelBuffer?
    private(set) var videoSize: CGSize = CGSize(width: 2560, height: 1600)

    /// Canvas zoom & pan (in view points) for user zoom and keyboard avoidance.
    var zoomScale: CGFloat = 1.0
    var panOffset: CGPoint = .zero

    init?(mtkView: MTKView) {
        guard let dev = MTLCreateSystemDefaultDevice(),
              let queue = dev.makeCommandQueue(),
              let lib = dev.makeDefaultLibrary(),
              let vfn = lib.makeFunction(name: "zhichiVertex"),
              let ffn = lib.makeFunction(name: "zhichiFragmentNV12") else {
            return nil
        }

        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = vfn
        desc.fragmentFunction = ffn
        desc.colorAttachments[0].pixelFormat = mtkView.colorPixelFormat

        guard let pipeline = try? dev.makeRenderPipelineState(descriptor: desc) else {
            return nil
        }

        self.device = dev
        self.commandQueue = queue
        self.pipelineState = pipeline
        super.init()

        mtkView.device = dev
        mtkView.framebufferOnly = true
        mtkView.isPaused = true
        mtkView.enableSetNeedsDisplay = true
        mtkView.clearColor = MTLClearColor(red: 0.05, green: 0.05, blue: 0.06, alpha: 1.0)
        mtkView.delegate = self

        var cache: CVMetalTextureCache?
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, dev, nil, &cache)
        self.textureCache = cache
    }

    func updateFrame(_ pixelBuffer: CVPixelBuffer, in mtkView: MTKView?) {
        lock.lock()
        latestPixelBuffer = pixelBuffer
        videoSize = CGSize(
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer)
        )
        lock.unlock()
        DispatchQueue.main.async {
            mtkView?.setNeedsDisplay()
        }
    }

    /// Effective scale factor (view points per remote physical pixel).
    func effectiveScale(for viewSize: CGSize) -> CGFloat {
        guard viewSize.width > 0, viewSize.height > 0,
              videoSize.width > 0, videoSize.height > 0 else { return 1.0 }
        let fit = min(viewSize.width / videoSize.width, viewSize.height / videoSize.height)
        return fit * zoomScale
    }

    /// Drawn origin of remote (0, 0) in view points.
    func drawnOrigin(for viewSize: CGSize, panOverride: CGPoint? = nil) -> CGPoint {
        let effScale = effectiveScale(for: viewSize)
        let drawnW = videoSize.width * effScale
        let drawnH = videoSize.height * effScale
        let p = panOverride ?? panOffset
        return CGPoint(
            x: (viewSize.width - drawnW) * 0.5 + p.x,
            y: (viewSize.height - drawnH) * 0.5 + p.y
        )
    }

    /// Maps a touch point in MTKView points to remote physical desktop pixel coordinates.
    func viewPointToRemote(_ pt: CGPoint, viewSize: CGSize) -> CGPoint? {
        guard viewSize.width > 0, viewSize.height > 0,
              videoSize.width > 0, videoSize.height > 0 else { return nil }
        let effScale = effectiveScale(for: viewSize)
        let origin = drawnOrigin(for: viewSize)

        let rx = (pt.x - origin.x) / effScale
        let ry = (pt.y - origin.y) / effScale
        guard rx >= 0, rx <= videoSize.width, ry >= 0, ry <= videoSize.height else { return nil }
        return CGPoint(x: rx, y: ry)
    }

    /// Maps a remote physical desktop coordinate to MTKView points.
    func remotePointToView(_ remote: CGPoint, viewSize: CGSize) -> CGPoint {
        let effScale = effectiveScale(for: viewSize)
        let origin = drawnOrigin(for: viewSize)
        return CGPoint(
            x: origin.x + remote.x * effScale,
            y: origin.y + remote.y * effScale
        )
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        view.setNeedsDisplay()
    }

    func draw(in view: MTKView) {
        lock.lock()
        let pb = latestPixelBuffer
        let vSize = videoSize
        lock.unlock()

        guard let pb,
              let cache = textureCache,
              let drawable = view.currentDrawable,
              let rpd = view.currentRenderPassDescriptor,
              let cmdBuf = commandQueue.makeCommandBuffer(),
              let enc = cmdBuf.makeRenderCommandEncoder(descriptor: rpd) else {
            return
        }

        let w = CVPixelBufferGetWidth(pb)
        let h = CVPixelBufferGetHeight(pb)
        var yCvTex: CVMetalTexture?
        var uvCvTex: CVMetalTexture?
        let s1 = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pb, nil, .r8Unorm, w, h, 0, &yCvTex
        )
        let s2 = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pb, nil, .rg8Unorm, w / 2, h / 2, 1, &uvCvTex
        )
        guard s1 == kCVReturnSuccess, s2 == kCVReturnSuccess,
              let yTex = yCvTex.flatMap({ CVMetalTextureGetTexture($0) }),
              let uvTex = uvCvTex.flatMap({ CVMetalTextureGetTexture($0) }) else {
            enc.endEncoding()
            return
        }

        let vw = max(1.0, view.bounds.width)
        let vh = max(1.0, view.bounds.height)
        let fit = min(vw / max(1.0, vSize.width), vh / max(1.0, vSize.height))
        let effScale = fit * zoomScale
        let sx = Float((vSize.width * effScale) / vw)
        let sy = Float((vSize.height * effScale) / vh)
        let ox = Float((panOffset.x * 2.0) / vw)
        let oy = Float((-panOffset.y * 2.0) / vh)
        var uniforms = RenderUniforms(scale: SIMD2<Float>(sx, sy), offset: SIMD2<Float>(ox, oy))

        enc.setRenderPipelineState(pipelineState)
        enc.setVertexBytes(&uniforms, length: MemoryLayout<RenderUniforms>.stride, index: 0)
        enc.setFragmentTexture(yTex, index: 0)
        enc.setFragmentTexture(uvTex, index: 1)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        enc.endEncoding()

        cmdBuf.present(drawable)
        cmdBuf.commit()
        CVMetalTextureCacheFlush(cache, 0)
    }
}
