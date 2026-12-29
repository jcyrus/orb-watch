import SwiftUI

struct WatchRemote: View {
    @EnvironmentObject private var model: Companion
    @Environment(\.scenePhase) private var scene
    @State private var confirmation: Command?
    @State private var network: WatchNetwork?
    @State private var password = ""
    @State private var copied = false
    @State private var scanned = false
    private var ready: Bool { model.supportsRemote && model.fresh && !model.busy }

    private struct Command: Identifiable {
        let id: String
        let title: String
        let detail: String
        var value: Int = 1
    }

    var body: some View {
        List {
            Section {
                if !model.supportsRemote {
                    Label(
                        model.trusted
                            ? "Update the watch app and Bluetooth tether to enable remote settings."
                            : model.linkHint, systemImage: "antenna.radiowaves.left.and.right.slash")
                }
                if !model.remoteError.isEmpty { Text(model.remoteError).foregroundStyle(.orange) }
                HStack {
                    if model.busy { ProgressView().controlSize(.small) }
                    if let date = model.refreshed {
                        Text(
                            model.fresh
                                ? "Updated \(date,style:.time)"
                                : "Cached · \(date.formatted(date:.abbreviated,time:.shortened))")
                    } else {
                        Text(model.busy ? "Reading watch…" : "No saved settings")
                    }
                    Spacer()
                    Button("Refresh") { model.remote() }.disabled(!model.supportsRemote || model.busy)
                }.font(.subheadline)
            }
            if let s = model.settings {
                connectivity(s)
                maintenance(s)
                display(s)
                hardware(s)
                language(s)
                info(s)
                disconnectActions(s)
            }
        }
        .navigationTitle("Watch Settings").navigationBarTitleDisplayMode(.inline)
        .refreshable { model.remote() }
        .task(id: model.supportsRemote && scene == .active) {
            guard model.supportsRemote, scene == .active else { return }
            while model.busy && !Task.isCancelled { try? await Task.sleep(for: .milliseconds(200)) }
            guard !Task.isCancelled else { return }
            model.remote()
        }
        .task(id: model.settings?.update == true && model.fresh && scene == .active) {
            guard model.settings?.update == true, model.fresh, scene == .active else { return }
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(6)) } catch { return }
                if ready && confirmation == nil && network == nil { model.remote() }
            }
        }
        .onChange(of: model.settings?.ip) { copied = false }
        .alert(item: $confirmation) { cmd in
            let action = { model.remote(cmd.id, value: cmd.value, confirmed: true) }
            return Alert(
                title: Text(cmd.title), message: Text(cmd.detail),
                primaryButton: cmd.id == "update"
                    ? .default(Text("Continue"), action: action)
                    : .destructive(Text("Continue"), action: action), secondaryButton: .cancel())
        }
        .sheet(item: $network, onDismiss: { password = "" }) { n in
            NavigationStack {
                Form {
                    Text(n.name)
                    if n.security == "Password" {
                        SecureField("Wi-Fi password", text: $password).privacySensitive()
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                        Text("Use 8–63 bytes. The watch saves the network after connecting.").font(.footnote)
                    } else if n.security == "Open" {
                        Text("This network is open.")
                    }
                    Button("Join on watch") {
                        model.remote("join", network: n, password: n.security == "Password" ? password : nil)
                        password = ""
                        network = nil
                        scanned = false
                    }.disabled(!ready || (n.security == "Password" && !(8...63).contains(password.utf8.count)))
                }.navigationTitle("Join Wi-Fi").navigationBarTitleDisplayMode(.inline).toolbar {
                    ToolbarItem(placement: .cancellationAction) { Button("Cancel") { network = nil } }
                }
            }
        }
    }

    private func toggle(_ title: String, _ key: String, _ value: Bool) -> some View {
        Toggle(title, isOn: Binding(get: { value }, set: { model.remote(key, value: $0 ? 1 : 0) })).disabled(
            !ready)
    }

    @ViewBuilder private func connectivity(_ s: WatchSettings) -> some View {
        Section("Connectivity") {
            toggle("Wi-Fi", "wifi", s.wifi).disabled(s.update || s.sshConnected)
            if !s.wifi && s.update { Text("Update mode temporarily enables Wi-Fi.").font(.footnote) }
            LabeledContent("Network", value: s.ssid ?? "Not connected")
            if let ip = s.ip {
                Button {
                    UIPasteboard.general.string = ip
                    copied = true
                } label: {
                    LabeledContent("IP address") {
                        Label(ip, systemImage: copied ? "checkmark" : "doc.on.doc").monospacedDigit()
                    }
                }.accessibilityHint("Copy IP address")
            } else {
                LabeledContent("IP address", value: "Unavailable")
            }
            LabeledContent("Bluetooth", value: s.bluetooth ? (s.bonded ? "Paired" : "Enabled") : "Off")
            Button {
                scanned = true
                model.remote("scan")
            } label: {
                Label("Find networks", systemImage: "wifi")
            }
            .disabled(!ready || !s.wifi || s.update || s.sshConnected)
            if scanned && !model.busy && model.networks.isEmpty && model.remoteError.isEmpty {
                Text("No networks found.").font(.footnote)
            }
            if scanned {
                ForEach(model.networks, id: \.self) { n in
                    Button {
                        network = n
                    } label: {
                        LabeledContent(n.name, value: n.security)
                    }
                    .disabled(
                        !ready || s.update || s.sshConnected || n.security == "Unsupported"
                            || n.security == "Connected")
                }
            }
        }
    }

    private func maintenance(_ s: WatchSettings) -> some View {
        Section {
            Toggle(
                "Ready for Update",
                isOn: Binding(
                    get: { s.update },
                    set: { on in
                        confirmation = Command(
                            id: "update", title: on ? "Enable update mode?" : "Stop update mode?",
                            detail: on
                                ? "The watch will turn on Wi-Fi and temporarily allow SSH connections with authorized keys. Use a trusted network."
                                : "The watch will restore its previous Wi-Fi and SSH settings.",
                            value: on ? 1 : 0)
                    })
            ).disabled(!ready || s.sshConnected)
            LabeledContent(
                "SSH",
                value: s.sshConnected
                    ? "Session active" : s.ssh ? (s.alwaysSSH ? "Always on" : "Running") : "Off")
            if s.update {
                if model.fresh && s.ssh && s.ip != nil && s.ssid != nil {
                    Label("Ready for deployment", systemImage: "checkmark.circle.fill").foregroundStyle(.tint)
                } else if model.fresh {
                    Text("Waiting for Wi-Fi, IP address and SSH…")
                }
                if let date = model.refreshed, !s.sshConnected, model.fresh {
                    let end = date.addingTimeInterval(TimeInterval(s.remaining))
                    if end > Date() {
                        LabeledContent("Time remaining") {
                            Text(timerInterval: date...end, countsDown: true).monospacedDigit()
                                .multilineTextAlignment(.trailing)
                        }
                    }
                }
                if let progress = s.progress {
                    Text(progress)
                    if let percent = s.percent { ProgressView(value: Double(percent), total: 100) }
                }
            }
        } header: {
            Text("Maintenance")
        } footer: {
            if s.update {
                Text(
                    "Status refreshes while this screen is visible. An active SSH session extends the update window."
                )
            }
        }
    }

    private func display(_ s: WatchSettings) -> some View {
        Section("Display & sound") {
            RemoteLevel(title: "Wrist brightness", value: s.wrist, range: 5...255) {
                model.remote("wrist", value: $0)
            }
            RemoteLevel(title: "Dock brightness", value: s.dock, range: 5...255) {
                model.remote("dock", value: $0)
            }
            RemoteLevel(title: "Speaker volume", value: s.volume, range: 0...150, unit: "%") {
                model.remote("volume", value: $0)
            }
            Picker(
                "Screen timeout",
                selection: Binding(get: { s.timeout }, set: { model.remote("timeout", value: $0) })
            ) {
                ForEach(Set([5, 10, 15, 30, s.timeout]).sorted(), id: \.self) { Text("\($0) seconds").tag($0) }
            }
            Picker("Always-On", selection: Binding(get: { s.aod }, set: { model.remote("aod", value: $0) })) {
                Text("Off").tag(0)
                Text("Doze").tag(1)
                Text("HLPM").tag(2)
            }
            toggle("Haptics", "haptics", s.haptics)
        }.disabled(!ready)
    }

    private func hardware(_ s: WatchSettings) -> some View {
        Section("Hardware & power") {
            Toggle(
                "Power Saver",
                isOn: Binding(
                    get: { s.saver },
                    set: { on in
                        confirmation = Command(
                            id: "saver", title: on ? "Enable Power Saver?" : "Restore previous settings?",
                            detail: on
                                ? "Wi-Fi, GPS, NFC and Bluetooth will turn off. You’ll need the watch in hand to reconnect."
                                : "Restore the watch’s previous radio and display settings.", value: on ? 1 : 0)
                    })
            ).disabled(!ready || s.update || s.sshConnected)
            toggle("Auto-Idle", "idle", s.idle)
            toggle("Deep Idle", "deep", s.deep)
            toggle("Deep Sleep (RAM)", "sleep", s.sleep)
            toggle("GPS & Sensors", "gps", s.gps)
            toggle("NFC", "nfc", s.nfc)
        }
    }

    private func language(_ s: WatchSettings) -> some View {
        Section("AI & translation") {
            if s.pairs.indices.contains(s.pair) {
                Picker(
                    "Languages", selection: Binding(get: { s.pair }, set: { model.remote("pair", value: $0) })
                ) {
                    ForEach(s.pairs.indices, id: \.self) { i in Text(s.pairs[i]).tag(i) }
                }.disabled(!ready)
            }
            toggle("Speak translation", "voice", s.voice)
            LabeledContent("Provider", value: s.provider)
            LabeledContent("Voice", value: s.aiVoice)
            LabeledContent("Model", value: s.model)
            NavigationLink("API keys") { AISettings() }
        }
    }

    private func info(_ s: WatchSettings) -> some View {
        Section("Hardware information") {
            LabeledContent("Charger", value: s.docked ? "Docked" : "Off dock")
            LabeledContent("Battery voltage", value: s.voltage > 0 ? "\(s.voltage) mV" : "Unavailable")
            LabeledContent("Current", value: s.current.map { "\($0) mA" } ?? "Unavailable")
            LabeledContent("Idle state", value: s.tier)
            LabeledContent("RAM sleeps", value: "\(s.sleeps)")
            LabeledContent("Uptime", value: "\(s.uptime/3600)h \(s.uptime/60%60)m")
            LabeledContent("NFC", value: s.nfcStatus)
            LabeledContent("GPS", value: s.gpsStatus)
        }
    }
    private func disconnectActions(_ s: WatchSettings) -> some View {
        Section {
            Button("Turn off Bluetooth", role: .destructive) {
                confirmation = Command(
                    id: "bluetoothOff", title: "Disconnect the watch?",
                    detail: "Remote control will stop. Turn Bluetooth back on using the watch.")
            }
            Button("Re-pair iPhone", role: .destructive) {
                confirmation = Command(
                    id: "repair", title: "Clear the watch bond?",
                    detail:
                        "This disconnects the phone. Forget the old pairing in Bluetooth settings and use the code displayed on the watch."
                )
            }
            Button("Power off watch", role: .destructive) {
                confirmation = Command(
                    id: "powerOff", title: "Power off the watch?",
                    detail: "You’ll need the watch in hand to turn it on again.")
            }
        } footer: {
            Text("These actions end remote access. Keep the watch within reach.")
        }
        .disabled(!ready || s.update || s.sshConnected)
    }
}

private struct RemoteLevel: View {
    let title: String
    let value: Int
    let range: ClosedRange<Double>
    var unit = ""
    let commit: (Int) -> Void
    @State private var draft: Double?
    var body: some View {
        VStack {
            LabeledContent(title, value: "\(Int(draft ?? Double(value)))\(unit)")
            Slider(value: Binding(get: { draft ?? Double(value) }, set: { draft = $0 }), in: range, step: 5) {
                editing in
                if !editing, let draft {
                    commit(Int(draft))
                    self.draft = nil
                }
            }.accessibilityLabel(title)
        }
    }
}
