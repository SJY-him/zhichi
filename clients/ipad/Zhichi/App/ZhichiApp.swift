import SwiftUI

@main
struct ZhichiApp: App {
    @StateObject private var store = HostStore()
    @State private var activeHost: HostProfile?

    var body: some Scene {
        WindowGroup {
            if let host = activeHost {
                RemoteSessionView(profile: host) {
                    activeHost = nil
                }
            } else {
                HostListView(store: store) { selected in
                    activeHost = selected
                }
            }
        }
    }
}
