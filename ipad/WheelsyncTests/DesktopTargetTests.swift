import Foundation
import Testing

@testable import Wheelsync

struct DesktopTargetTests {
    @Test func parsesTypedAddresses() {
        let expected: [String: DesktopAddress] = [
            "192.168.1.20": .hostPort(host: "192.168.1.20", port: 47290),
            " 192.168.1.20:5000 ": .hostPort(host: "192.168.1.20", port: 5000),
            "ws://studio.local:47290/": .hostPort(host: "studio.local", port: 47290),
            "[fe80::1]:81": .hostPort(host: "fe80::1", port: 81),
            "[fe80::1]": .hostPort(host: "fe80::1", port: 47290),
            "fe80::1": .hostPort(host: "fe80::1", port: 47290),
        ]
        for (text, address) in expected {
            #expect(DesktopAddress.parse(text) == address, "\(text)")
        }
    }

    @Test func refusesNonsense() {
        for text in ["", "  ", "host:", "host:0", "host:70000", "host:abc", ":80", "a b", "[::1"] {
            #expect(DesktopAddress.parse(text) == nil, "\(text)")
        }
    }

    @Test func displayedAddressesParseBackToTheSameThing() {
        for text in ["10.0.0.2:1234", "[fe80::1]:81", "studio.local"] {
            let address = DesktopAddress.parse(text)
            #expect(address.flatMap { DesktopAddress.parse($0.display) } == address)
        }
    }

    @Test func readsTheTXTRecord() {
        let id = String(repeating: "3F", count: 16)
        let desktop = DiscoveredDesktop(
            instanceName: "instance", type: "_wheelsync._tcp", domain: "local.",
            txt: ["pv": "1", "pmin": "1", "app": "0.1.0", "name": "Studio Mac", "id": id])
        #expect(desktop.name == "Studio Mac")
        #expect(desktop.serverID == id.lowercased())
        #expect(desktop.isCompatible)
        #expect(
            desktop.address
                == .bonjour(name: "instance", type: "_wheelsync._tcp", domain: "local."))
    }

    @Test func survivesAMissingTXTRecord() {
        let desktop = DiscoveredDesktop(
            instanceName: "Studio", type: "_wheelsync._tcp", domain: "local.", txt: [:])
        #expect(desktop.name == "Studio")
        #expect(desktop.id == "Studio")
        #expect(desktop.serverID == nil)
        #expect(desktop.isCompatible)
    }

    @Test func detectsIncompatibleVersions() {
        #expect(DiscoveredDesktop.versionsOverlap(pv: "1", pmin: "1"))
        #expect(DiscoveredDesktop.versionsOverlap(pv: "3", pmin: "1"))
        #expect(!DiscoveredDesktop.versionsOverlap(pv: "3", pmin: "2"))
        #expect(!DiscoveredDesktop.versionsOverlap(pv: "0", pmin: "0"))
    }

    @Test func hexRoundTrips() {
        let bytes: [UInt8] = [0, 1, 0x7F, 0xAB, 0xFF]
        #expect(Hex.string(bytes) == "00017fabff")
        #expect(Hex.bytes("00017FabFF") == bytes)
        #expect(Hex.bytes("abc") == nil)
        #expect(Hex.bytes("zz") == nil)
    }
}
