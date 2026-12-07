import Foundation
import SwiftUI

struct HostProfile: Identifiable, Codable, Equatable {
    var id: UUID = UUID()
    var name: String
    var host: String
    var port: UInt16 = 21980
    var secret: String
    var preferCodec: ZhichiProto.VideoCodec = .h265
    var targetFps: Int = 60
    var bitrateMbps: Int = 20
    var preferTcpVideo: Bool = false

    enum CodingKeys: String, CodingKey {
        case id, name, host, port, secret, preferCodec, targetFps, bitrateMbps, preferTcpVideo
    }

    init(
        id: UUID = UUID(),
        name: String,
        host: String,
        port: UInt16 = 21980,
        secret: String,
        preferCodec: ZhichiProto.VideoCodec = .h265,
        targetFps: Int = 60,
        bitrateMbps: Int = 20,
        preferTcpVideo: Bool = false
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
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(UUID.self, forKey: .id) ?? UUID()
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        host = try c.decode(String.self, forKey: .host)
        port = try c.decodeIfPresent(UInt16.self, forKey: .port) ?? 21980
        secret = try c.decodeIfPresent(String.self, forKey: .secret) ?? ""
        preferCodec = try c.decodeIfPresent(ZhichiProto.VideoCodec.self, forKey: .preferCodec) ?? .h265
        targetFps = try c.decodeIfPresent(Int.self, forKey: .targetFps) ?? 60
        bitrateMbps = try c.decodeIfPresent(Int.self, forKey: .bitrateMbps) ?? 20
        preferTcpVideo = try c.decodeIfPresent(Bool.self, forKey: .preferTcpVideo) ?? false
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

    func updateStreamSettings(id: UUID, fps: Int? = nil, bitrateMbps: Int? = nil, preferTcpVideo: Bool? = nil) {
        guard let idx = hosts.firstIndex(where: { $0.id == id }) else { return }
        if let fps { hosts[idx].targetFps = fps }
        if let bitrateMbps { hosts[idx].bitrateMbps = bitrateMbps }
        if let preferTcpVideo { hosts[idx].preferTcpVideo = preferTcpVideo }
        save()
    }
}
