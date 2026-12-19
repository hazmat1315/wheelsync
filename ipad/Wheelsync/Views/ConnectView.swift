import SwiftUI

/// Start screen: pick a desktop found on the network, or type its address.
struct ConnectView: View {
    @EnvironmentObject private var link: LinkController
    @State private var typed = ""
    @State private var typedIsInvalid = false

    private var isBusy: Bool {
        switch link.phase {
        case .idle, .stopped:
            return false
        default:
            return true
        }
    }

    private var stopMessage: String? {
        guard case .stopped(let reason) = link.phase else {
            return nil
        }
        switch reason {
        case .userDisconnected:
            return nil
        case .replaced:
            return "This iPad connected again from somewhere else, so this session was closed."
        case .incompatibleVersion(let detail):
            return "Update required. \(detail)"
        case .pairingLocked:
            return "Too many wrong PINs. The desktop shows a new PIN now: connect again to use it."
        }
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 22) {
                VStack(spacing: 4) {
                    Text("Wheelsync")
                        .font(.system(size: 40, weight: .black))
                    Text("Open Wheelsync on your computer, on the same Wi-Fi.")
                        .foregroundStyle(Theme.dimText)
                    Text("This iPad shows up there as \(link.deviceName)")
                        .font(.footnote)
                        .foregroundStyle(Theme.dimText)
                        .multilineTextAlignment(.center)
                }
                if let message = stopMessage {
                    Text(message)
                        .foregroundStyle(Theme.warning)
                        .multilineTextAlignment(.center)
                }
                if isBusy {
                    ConnectingCard()
                } else {
                    desktopList
                    manualEntry
                    nameEntry
                }
            }
            .frame(maxWidth: 520)
            .padding(30)
            .frame(maxWidth: .infinity)
        }
    }

    private var desktopList: some View {
        return VStack(spacing: 8) {
            ForEach(link.desktops) { desktop in
                desktopButton(desktop)
            }
            if link.desktops.isEmpty {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Looking for desktops")
                        .foregroundStyle(Theme.dimText)
                }
                .padding(.vertical, 12)
            }
            if let issue = link.browserIssue {
                Text(issue)
                    .font(.footnote)
                    .foregroundStyle(Theme.warning)
                    .multilineTextAlignment(.center)
            }
        }
    }

    private func desktopButton(_ desktop: DiscoveredDesktop) -> some View {
        return Button {
            link.connect(to: desktop)
        } label: {
            HStack {
                Image(systemName: "desktopcomputer")
                Text(desktop.name)
                    .font(.system(size: 18, weight: .semibold))
                Spacer()
                Text(desktop.isCompatible ? "Connect" : "Update required")
                    .foregroundStyle(desktop.isCompatible ? Theme.accent(.a) : Theme.warning)
            }
            .padding(16)
            .background(Theme.panel)
            .clipShape(RoundedRectangle(cornerRadius: 10))
        }
        .buttonStyle(.plain)
        .disabled(!desktop.isCompatible)
    }

    private var manualEntry: some View {
        return VStack(alignment: .leading, spacing: 8) {
            Text("Or type the address")
                .font(.footnote)
                .foregroundStyle(Theme.dimText)
            HStack {
                TextField("192.168.1.20:47290", text: $typed)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.URL)
                    .submitLabel(.go)
                    .onSubmit {
                        connectTyped()
                    }
                    .padding(10)
                    .background(Theme.track)
                    .clipShape(RoundedRectangle(cornerRadius: 8))
                Button("Connect", action: connectTyped)
                    .buttonStyle(.borderedProminent)
                    .disabled(typed.isEmpty)
            }
            if typedIsInvalid {
                Text("That doesn't look like an address. Use host or host:port.")
                    .font(.footnote)
                    .foregroundStyle(Theme.warning)
            }
            ForEach(link.typedAddresses, id: \.self) { address in
                Button(address) {
                    typed = address
                    connectTyped()
                }
                .font(.footnote)
            }
        }
    }

    private var nameEntry: some View {
        return VStack(alignment: .leading, spacing: 8) {
            Text("Name of this iPad")
                .font(.footnote)
                .foregroundStyle(Theme.dimText)
            TextField("iPad", text: customName)
                .autocorrectionDisabled()
                .submitLabel(.done)
                .padding(10)
                .background(Theme.track)
                .clipShape(RoundedRectangle(cornerRadius: 8))
                .accessibilityLabel("Name of this iPad")
        }
    }

    /// Saved on every keystroke, so an automatic reconnect can't lose it.
    private var customName: Binding<String> {
        return Binding(
            get: { link.customDeviceName },
            set: { link.setCustomDeviceName($0) })
    }

    private func connectTyped() {
        typedIsInvalid = !link.connect(typed: typed)
    }
}

struct ConnectingCard: View {
    @EnvironmentObject private var link: LinkController

    private var text: String {
        if case .waitingToReconnect = link.phase {
            return "Couldn't reach the desktop. Trying again."
        }
        return "Connecting"
    }

    var body: some View {
        VStack(spacing: 14) {
            ProgressView()
            Text(text)
            Button("Cancel") {
                link.disconnect()
            }
        }
        .padding(24)
        .frame(maxWidth: .infinity)
        .background(Theme.panel)
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }
}

/// Pairing: type the 6-digit PIN shown on the desktop.
struct PinView: View {
    @EnvironmentObject private var link: LinkController
    @State private var digits = ""

    private static let rows: [[String]] = [
        ["1", "2", "3"],
        ["4", "5", "6"],
        ["7", "8", "9"],
        ["", "0", "⌫"],
    ]

    private var isVerifying: Bool {
        return link.phase == .verifyingPin
    }

    private var message: String {
        if case .awaitingPin(let remaining) = link.phase, let left = remaining {
            let word = left == 1 ? "try" : "tries"
            return "Wrong PIN. \(left) \(word) left."
        }
        return "Type the PIN shown on \(link.serverName ?? "the desktop")."
    }

    var body: some View {
        VStack(spacing: 18) {
            Text("Pair with desktop")
                .font(.system(size: 24, weight: .bold))
            Text(message)
                .foregroundStyle(Theme.dimText)
            HStack(spacing: 10) {
                ForEach(0..<PairingPin.length, id: \.self) { index in
                    digitBox(index)
                }
            }
            VStack(spacing: 8) {
                ForEach(0..<PinView.rows.count, id: \.self) { row in
                    HStack(spacing: 8) {
                        ForEach(PinView.rows[row], id: \.self) { key in
                            keyButton(key)
                        }
                    }
                }
            }
            .disabled(isVerifying)
            Button("Cancel") {
                link.disconnect()
            }
        }
        .padding(28)
        .background(Theme.panel)
        .clipShape(RoundedRectangle(cornerRadius: 16))
    }

    private func digitBox(_ index: Int) -> some View {
        let characters = Array(digits)
        let text = index < characters.count ? String(characters[index]) : ""
        return Text(text)
            .font(.system(size: 26, weight: .bold).monospacedDigit())
            .frame(width: 42, height: 52)
            .background(Theme.track)
            .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private func keyButton(_ key: String) -> some View {
        return Button {
            press(key)
        } label: {
            Text(key)
                .font(.system(size: 24, weight: .medium))
                .frame(width: 84, height: 54)
                .background(key.isEmpty ? Color.clear : Theme.control)
                .clipShape(RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
        .disabled(key.isEmpty)
        .accessibilityLabel(key == "⌫" ? "Delete" : key)
    }

    private func press(_ key: String) {
        if key == "⌫" {
            digits = String(digits.dropLast())
            return
        }
        guard digits.count < PairingPin.length else {
            return
        }
        digits += key
        if digits.count == PairingPin.length {
            link.submitPin(digits)
            digits = ""
        }
    }
}
