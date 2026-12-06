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
}
