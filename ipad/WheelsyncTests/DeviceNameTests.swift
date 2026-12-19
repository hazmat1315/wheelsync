import Foundation
import Testing

@testable import Wheelsync

struct DeviceNameTests {
    private static let clientID: [UInt8] = [0x3F, 0x9A] + [UInt8](repeating: 7, count: 14)

    private func compose(name: String, clientID: [UInt8] = DeviceNameTests.clientID) -> String {
        return DeviceName.compose(
            name: name, model: "iPad Air 11-inch M3", systemVersion: "26.1", clientID: clientID)
    }

    @Test func composesNameModelVersionAndShortID() {
        #expect(compose(name: "Henry's iPad") == "Henry's iPad (iPad Air 11-inch M3, iOS 26.1) #3F9A")
    }

    @Test func blankNamesFallBackToIPad() {
        #expect(compose(name: " \n") == "iPad (iPad Air 11-inch M3, iOS 26.1) #3F9A")
        #expect(compose(name: " Booth ").hasPrefix("Booth ("))
    }

    @Test func shortIDIsStableAndTellsInstallsApart() {
        let other = [UInt8](repeating: 0x0A, count: 16)
        #expect(compose(name: "iPad") == compose(name: "iPad"))
        #expect(compose(name: "iPad") != compose(name: "iPad", clientID: other))
        #expect(DeviceName.shortID(other) == "0A0A")
    }

    @Test func aMissingIDLeavesNoDanglingSuffix() {
        #expect(compose(name: "iPad", clientID: []) == "iPad (iPad Air 11-inch M3, iOS 26.1)")
    }

    @Test func modelsAreNamedOrKeepTheirIdentifier() {
        #expect(DeviceName.model(forIdentifier: "iPad16,3") == "iPad Pro 11-inch M4")
        #expect(DeviceName.model(forIdentifier: "iPad99,1") == "iPad99,1")
        #expect(DeviceName.model(forIdentifier: "") == "iPad")
        #expect(!DeviceName.hardwareIdentifier.isEmpty)
    }

    private func compose(custom: String) -> String {
        let device = DeviceName.Device(
            systemName: "iPad", model: "iPad Air 11-inch M3", systemVersion: "26.1")
        return DeviceName.compose(
            custom: custom, device: device, clientID: DeviceNameTests.clientID)
    }

    @Test func aCustomNameReplacesTheSystemName() {
        #expect(compose(custom: "Booth left") == "Booth left (iPad Air 11-inch M3, iOS 26.1) #3F9A")
        #expect(compose(custom: "") == "iPad (iPad Air 11-inch M3, iOS 26.1) #3F9A")
        #expect(compose(custom: " \n ") == compose(custom: ""))
    }

    @Test func customNamesAreTidiedAndCapped() {
        #expect(DeviceName.cleaned("  Booth \n  left ") == "Booth left")
        let long = String(repeating: "x", count: 500)
        #expect(DeviceName.cleaned(long).count == DeviceName.maximumLength)
    }

    /// The name in the Hello of a fresh connection.
    @MainActor
    private func helloName(_ rig: Rig) -> String? {
        rig.link.connect(to: Rig.desktop())
        rig.transport.serverOpens()
        guard case .hello(let hello)? = rig.transport.messages.first else {
            return nil
        }
        return hello.deviceName
    }

    @MainActor
    @Test func theDesktopIsToldTheNameShownOnTheConnectionScreen() {
        let rig = Rig()
        let name = helloName(rig)
        #expect(name == "Test iPad (iPad mini A17 Pro, iOS 26.1) #0101")
        #expect(name == rig.link.deviceName)
    }

    @MainActor
    @Test func aCustomNameIsStoredAndSentAtTheNextConnection() {
        let rig = Rig()
        _ = helloName(rig)
        rig.link.disconnect()
        rig.link.setCustomDeviceName("Booth")
        #expect(rig.store.customDeviceName == "Booth")
        let name = helloName(rig)
        #expect(name == "Booth (iPad mini A17 Pro, iOS 26.1) #0101")
        #expect(name == rig.link.deviceName)
    }

    @MainActor
    @Test func aStoredCustomNameIsUsedAfterALaunch() {
        let rig = Rig()
        rig.store.customDeviceName = "Booth"
        let name = helloName(rig)
        #expect(name == "Booth (iPad mini A17 Pro, iOS 26.1) #0101")
        #expect(rig.link.customDeviceName == "Booth")
    }

    @MainActor
    @Test func theCustomNameLivesInUserDefaults() throws {
        let suite = "DeviceNameTests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        let store = SystemPairingStore(defaults: defaults)
        #expect(store.customDeviceName.isEmpty)
        store.customDeviceName = "Booth"
        let reopened = SystemPairingStore(defaults: defaults)
        #expect(reopened.customDeviceName == "Booth")
        defaults.removePersistentDomain(forName: suite)
    }
}
