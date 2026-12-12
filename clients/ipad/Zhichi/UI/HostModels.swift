import Foundation
import SwiftUI

enum RemoteDisplayMode: String, CaseIterable {
    case desktop = "桌面"
    case virtualPrimary = "虚拟主屏"
    case virtualDisplay = "扩展屏"
    case window = "单窗口"

    var isVirtualDisplay: Bool {
        self == .virtualPrimary || self == .virtualDisplay
    }
}

enum VirtualDisplayResolutionPreset: String, CaseIterable, Identifiable {
    case native = "原生"
    case fhd = "1080p"
    case wuxga = "1200p"
    case qhd = "2K"
    case wqxga = "1600p"
    case uhd = "4K"
    case custom = "自定义"

    var id: String { rawValue }

    var fixedSize: (Int, Int)? {
        switch self {
        case .native, .custom: return nil
        case .fhd: return (1920, 1080)
        case .wuxga: return (1920, 1200)
        case .qhd: return (2560, 1440)
        case .wqxga: return (2560, 1600)
        case .uhd: return (3840, 2160)
        }
    }
}

struct HostProfile: Identifiable, Codable, Equatable {
    var id: UUID = UUID()
    var name: String
    var host: String
    var port: UInt16 = 21980
    var secret: String
    var preferCodec: ZhichiProto.VideoCodec = .h265_444
    var targetFps: Int = 60
    var bitrateMbps: Int = 20
    var preferTcpVideo: Bool = false
    var prefer444: Bool = true
    static let displayRefreshRate = 60
    var displayFps = HostProfile.displayRefreshRate
    func streamFps(for mode: RemoteDisplayMode) -> Int {
        mode.isVirtualDisplay ? displayFps : targetFps
    }

    enum CodingKeys: String, CodingKey {
        case id, name, host, port, secret, preferCodec, targetFps, bitrateMbps, preferTcpVideo, prefer444, displayFps
    }

    init(
        id: UUID = UUID(),
        name: String,
        host: String,
        port: UInt16 = 21980,
        secret: String,
        preferCodec: ZhichiProto.VideoCodec = .h265_444,
        targetFps: Int = 60,
        bitrateMbps: Int = 20,
        preferTcpVideo: Bool = false,
        prefer444: Bool = true
    ) {
        self.id = id
        self.name = name
        self.host = host
        self.port = port
        self.secret = secret
        self.preferCodec = preferCodec
        self.targetFps = targetFps
        self.bitrateMbps = bitrateMbps
        self.preferTcpVideo = preferTcpVideo
        self.prefer444 = prefer444
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(UUID.self, forKey: .id) ?? UUID()
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        host = try c.decode(String.self, forKey: .host)
        port = try c.decodeIfPresent(UInt16.self, forKey: .port) ?? 21980
        secret = try c.decodeIfPresent(String.self, forKey: .secret) ?? ""
        preferCodec = try c.decodeIfPresent(ZhichiProto.VideoCodec.self, forKey: .preferCodec) ?? .h265_444
        targetFps = try c.decodeIfPresent(Int.self, forKey: .targetFps) ?? 60
        bitrateMbps = try c.decodeIfPresent(Int.self, forKey: .bitrateMbps) ?? 20
        preferTcpVideo = try c.decodeIfPresent(Bool.self, forKey: .preferTcpVideo) ?? false
        displayFps = try c.decodeIfPresent(Int.self, forKey: .displayFps) == 30 ? 30 : Self.displayRefreshRate
        prefer444 = try c.decodeIfPresent(Bool.self, forKey: .prefer444) ?? true
    }

    var effectiveCodec: ZhichiProto.VideoCodec {
        if prefer444 {
            return .h265_444
        }
        return preferCodec == .h265_444 ? .h265 : preferCodec
    }
}

final class HostStore: ObservableObject {
    @Published var hosts: [HostProfile] = []
    private let storageKey = "zhichi.hosts.v1"

    init() {
        load()
    }

    func load() {
        guard let data = UserDefaults.standard.data(forKey: storageKey),
              let decoded = try? JSONDecoder().decode([HostProfile].self, from: data) else {
            hosts = [
                HostProfile(
                    name: "Windows 11",
                    host: "10.126.126.1",
                    port: 21980,
                    secret: "zhichi-change-me"
                )
            ]
            return
        }
        hosts = decoded
    }

    func save() {
        if let data = try? JSONEncoder().encode(hosts) {
            UserDefaults.standard.set(data, forKey: storageKey)
        }
    }

    func upsert(_ profile: HostProfile) {
        if let idx = hosts.firstIndex(where: { $0.id == profile.id }) {
            hosts[idx] = profile
        } else {
            hosts.append(profile)
        }
        save()
    }

    func delete(_ id: UUID) {
        hosts.removeAll { $0.id == id }
        save()
    }

    func updateStreamSettings(
        id: UUID,
        mode: RemoteDisplayMode,
        fps: Int? = nil,
        bitrateMbps: Int? = nil,
        preferTcpVideo: Bool? = nil,
        prefer444: Bool? = nil
    ) {
        guard let idx = hosts.firstIndex(where: { $0.id == id }) else { return }
        if let fps {
            if mode.isVirtualDisplay {
                hosts[idx].displayFps = fps == 30 ? 30 : HostProfile.displayRefreshRate
            } else {
                hosts[idx].targetFps = fps
            }
        }
        if let bitrateMbps { hosts[idx].bitrateMbps = bitrateMbps }
        if let preferTcpVideo { hosts[idx].preferTcpVideo = preferTcpVideo }
        if let prefer444 {
            hosts[idx].prefer444 = prefer444
            hosts[idx].preferCodec = prefer444 ? .h265_444 : .h265
        }
        save()
    }
}
