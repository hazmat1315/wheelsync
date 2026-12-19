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

    @MainActor
    @Test func theDesktopIsToldTheNameShownOnTheConnectionScreen() {
        let rig = Rig()
        rig.link.connect(to: Rig.desktop())
        rig.transport.serverOpens()
        guard case .hello(let hello)? = rig.transport.messages.first else {
            Issue.record("expected Hello first")
            return
        }
        #expect(hello.deviceName == rig.link.deviceName)
        #expect(rig.link.deviceName == "Test iPad")
    }
}
