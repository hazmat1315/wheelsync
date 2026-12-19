import Foundation
import Network

/// Finds desktops on the LAN (faked in tests).
@MainActor
protocol DesktopBrowsing: AnyObject {
    var onChange: (([DiscoveredDesktop]) -> Void)? { get set }
    /// A message for the user when browsing can't work (usually the Local Network permission), or nil.
    var onIssue: ((String?) -> Void)? { get set }
    func start()
    func stop()
}

/// mDNS browser for `_wheelsync._tcp` (PROTOCOL.md §2).
@MainActor
final class DesktopBrowser: DesktopBrowsing {
    var onChange: (([DiscoveredDesktop]) -> Void)?
    var onIssue: ((String?) -> Void)?

    private var browser: NWBrowser?

    func start() {
        guard browser == nil else {
            return
        }
        let descriptor = NWBrowser.Descriptor.bonjourWithTXTRecord(
            type: LinkProtocol.serviceType, domain: nil)
        let newBrowser = NWBrowser(for: descriptor, using: .tcp)
        newBrowser.browseResultsChangedHandler = { [weak self] results, _ in
            let desktops = DesktopBrowser.desktops(from: results)
            MainActor.assumeIsolated {
                self?.onChange?(desktops)
            }
        }
        newBrowser.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                self?.stateChanged(state)
            }
        }
        newBrowser.start(queue: .main)
        browser = newBrowser
    }

    func stop() {
        browser?.stateUpdateHandler = nil
        browser?.browseResultsChangedHandler = nil
        browser?.cancel()
        browser = nil
    }

    private func stateChanged(_ state: NWBrowser.State) {
        switch state {
        case .ready:
            onIssue?(nil)
        case .waiting:
            onIssue?(
                "Can't search the network. Check Wi-Fi, and allow Wheelsync under "
                    + "Settings > Privacy & Security > Local Network.")
        case .failed:
            // The system can drop a browser (e.g. after sleep). Start a fresh one shortly.
            stop()
            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in
                MainActor.assumeIsolated {
                    self?.start()
                }
            }
        default:
            break
        }
    }

    nonisolated private static func desktops(
        from results: Set<NWBrowser.Result>
    ) -> [DiscoveredDesktop] {
        var found: [DiscoveredDesktop] = []
        for result in results {
            guard case .service(let name, let type, let domain, _) = result.endpoint else {
                continue
            }
            var txt: [String: String] = [:]
            if case .bonjour(let record) = result.metadata {
                txt = record.dictionary
            }
            let desktop = DiscoveredDesktop(
                instanceName: name, type: type, domain: domain, txt: txt)
            // The same desktop shows up once per network interface.
            if !found.contains(where: { $0.id == desktop.id }) {
                found.append(desktop)
            }
        }
        return found.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }
}
