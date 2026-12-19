import SwiftUI
import UIKit

@main
struct WheelsyncApp: App {
    @StateObject private var link = WheelsyncApp.makeController()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(link)
                .preferredColorScheme(.dark)
                .statusBarHidden(true)
                .persistentSystemOverlays(.hidden)
                .defersSystemGestures(on: .all)
                .onAppear {
                    if !WheelsyncApp.isHostingTests {
                        link.start()
                    }
                }
                .onChange(of: scenePhase) { _, newPhase in
                    scenePhaseChanged(newPhase)
                }
                .onChange(of: link.isLive) { _, isLive in
                    // A DJ doesn't touch the screen during a long blend.
                    UIApplication.shared.isIdleTimerDisabled = isLive
                }
        }
    }

    private func scenePhaseChanged(_ newPhase: ScenePhase) {
        switch newPhase {
        case .background:
            link.suspend()
        case .active:
            link.resume()
        default:
            break
        }
    }

    /// Unit tests run inside the app; keep discovery off the network there.
    private static var isHostingTests: Bool {
        return ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
    }

    private static func makeController() -> LinkController {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "0"
        let store = SystemPairingStore()
        let device = UIDevice.current
        let deviceName = DeviceName.compose(
            name: device.name,
            model: DeviceName.model(forIdentifier: DeviceName.hardwareIdentifier),
            systemVersion: device.systemVersion, clientID: store.clientID)
        return LinkController(
            store: store,
            browser: DesktopBrowser(),
            cueOutput: CuePlayer(),
            deviceName: deviceName,
            appVersion: version,
            makeTransport: { address in
                WebSocketTransport(address: address)
            })
    }
}
