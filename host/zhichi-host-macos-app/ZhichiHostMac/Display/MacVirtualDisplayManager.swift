import CoreGraphics
import Foundation

enum VirtualDisplayPreset: String, CaseIterable, Identifiable {
    case off
    case p2560x1600
    case p2560x1440
    case p3072x1920
    case p3840x2160
    case ipadAir
    case custom

    var id: String { rawValue }

    var label: String {
        switch self {
        case .off: return "关闭"
        case .p2560x1600: return "2560×1600"
        case .p2560x1440: return "2560×1440"
        case .p3072x1920: return "3072×1920"
        case .p3840x2160: return "3840×2160"
        case .ipadAir: return "2360×1640"
        case .custom: return "自定义"
        }
    }

    var dimensions: (Int, Int)? {
        switch self {
        case .off, .custom: return nil
        case .p2560x1600: return (2560, 1600)
        case .p2560x1440: return (2560, 1440)
        case .p3072x1920: return (3072, 1920)
        case .p3840x2160: return (3840, 2160)
        case .ipadAir: return (2360, 1640)
        }
    }
}

/// Manages an optional native Apple Silicon CGVirtualDisplay for headless / HiDPI streaming.
final class MacVirtualDisplayManager {
    private var handle: ZhichiVirtualDisplayHandle?

    var activeDisplayID: CGDirectDisplayID? {
        guard let handle, handle.displayID != kCGNullDirectDisplay else { return nil }
        return handle.displayID
    }

    var activePixelSize: (UInt16, UInt16)? {
        guard let handle, handle.displayID != kCGNullDirectDisplay else { return nil }
        return (UInt16(handle.pixelWidth), UInt16(handle.pixelHeight))
    }

    func apply(preset: VirtualDisplayPreset, customWidth: Int, customHeight: Int, hiDPI: Bool, refreshRate: Double = 120.0) throws -> CGDirectDisplayID? {
        guard preset != .off else {
            disable()
            return nil
        }

        let raw = preset.dimensions ?? (customWidth, customHeight)
        let w = Self.clampDimension(raw.0, minVal: 1280, maxVal: 3840)
        let h = Self.clampDimension(raw.1, minVal: 720, maxVal: 2400)
        let rate = max(60.0, min(120.0, refreshRate))

        if let existing = handle, existing.displayID != kCGNullDirectDisplay {
            if Int(existing.pixelWidth) == w && Int(existing.pixelHeight) == h && existing.hiDPI == hiDPI && abs(existing.refreshRate - rate) < 1.0 {
                return existing.displayID
            }
            do {
                try existing.applyPixelWidth(UInt(w), pixelHeight: UInt(h), refreshRate: rate, hiDPI: hiDPI)
                return existing.displayID
            } catch {
                disable()
            }
        }

        let created = try ZhichiVirtualDisplayHandle(
            name: "Zhichi Virtual Display",
            pixelWidth: UInt(w),
            pixelHeight: UInt(h),
            refreshRate: rate,
            hiDPI: hiDPI
        )
        handle = created
        return created.displayID
    }

    func disable() {
        handle?.invalidate()
        handle = nil
    }

    deinit {
        disable()
    }

    private static func clampDimension(_ val: Int, minVal: Int, maxVal: Int) -> Int {
        let clamped = max(minVal, min(maxVal, val))
        // Ensure multiple of 4 so both pixel size and 2x HiDPI logical size are even.
        return clamped & ~3
    }
}
