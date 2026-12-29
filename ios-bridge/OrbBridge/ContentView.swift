import SwiftUI
import UserNotifications

struct ContentView: View {
    @StateObject private var bridge = BLECentralBridge()
    @State private var tab = 0
    @AppStorage("appearance") private var appearance = "System"
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        TabView(selection: $tab) {
            NavigationStack { WatchHome(tab: $tab) }
                .tabItem { Label("Watch", systemImage: "applewatch") }.tag(0)
            NavigationStack { ShareView() }
                .tabItem { Label("Share", systemImage: "wave.3.right.circle") }.tag(1)
            NavigationStack { BatteryView() }
                .tabItem { Label("Battery", systemImage: "battery.75percent") }.tag(2)
            NavigationStack { Preferences() }
                .tabItem { Label("Settings", systemImage: "gearshape") }.tag(3)
        }
        .environmentObject(bridge)
        .environmentObject(bridge.companion)
        .preferredColorScheme(appearance == "System" ? nil : appearance == "Light" ? .light : .dark)
        .tint(
            scheme == .dark
                ? Color(red: 0.41, green: 0.92, blue: 0.74) : Color(red: 0, green: 0.41, blue: 0.31))
    }
}

struct OrbFace: View {
    var level: Int?
    var card: ShareCard?
    var position = ""
    @Environment(\.accessibilityReduceMotion) private var reduced
    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 12).fill(
                LinearGradient(
                    colors: [.black, .init(white: 0.24), .black], startPoint: .leading, endPoint: .trailing)
            ).frame(width: 106)
            ForEach([-1, 1], id: \.self) { sign in
                Capsule().fill(sign < 0 ? Color.orange : Color.gray).frame(width: 12, height: 24).offset(
                    x: 99
                ).rotationEffect(.degrees(Double(sign) * 25))
            }
            Circle().fill(
                LinearGradient(
                    colors: [.gray, .white, .init(white: 0.2), .gray], startPoint: .topLeading,
                    endPoint: .bottomTrailing)
            ).frame(width: 212)
            Circle().fill(Color(white: 0.1)).frame(width: 204)
            ForEach(0..<60, id: \.self) { i in
                Rectangle().fill(.white.opacity(i % 5 == 0 ? 0.95 : 0.48)).frame(
                    width: i % 5 == 0 ? 2 : 1, height: i % 5 == 0 ? 7 : 4
                )
                .offset(y: -95).rotationEffect(.degrees(Double(i) * 6))
            }
            Circle().fill(.black).frame(width: 174)
            Circle().stroke(.white.opacity(0.14), lineWidth: 4).frame(width: 162)
            Circle().trim(from: 0, to: card == nil ? CGFloat(level ?? 0) / 100 : 1)
                .stroke(
                    level ?? 100 <= 10 ? Color.orange : Color.mint,
                    style: StrokeStyle(lineWidth: 4, lineCap: .round)
                )
                .frame(width: 162).rotationEffect(.degrees(-90)).animation(
                    reduced ? nil : .easeOut, value: level)
            if let card {
                VStack(spacing: 5) {
                    Text(position).font(.caption2)
                    Text("TAP TO SHARE").font(.caption2).foregroundStyle(.mint)
                    Text(card.name).font(.headline)
                    Text(card.url).font(.caption).foregroundStyle(.mint).truncationMode(.middle)
                }.lineLimit(1).minimumScaleFactor(0.75).frame(width: 136)
            } else {
                TimelineView(.everyMinute) { time in
                    VStack {
                        Text(time.date.formatted(.dateTime.weekday(.abbreviated).day()).uppercased()).font(
                            .caption.bold()
                        ).tracking(1).foregroundStyle(.mint)
                        Text(time.date, format: .dateTime.hour().minute()).font(
                            .system(size: 40, weight: .medium)
                        ).monospacedDigit().minimumScaleFactor(0.6).lineLimit(1)
                        Text(level.map { "\($0)%" } ?? "—").font(.callout)
                    }.frame(width: 136)
                }
            }
        }.foregroundStyle(.white).frame(width: 228, height: 246).dynamicTypeSize(
            ...DynamicTypeSize.large
        )
        .accessibilityHidden(true)
    }
}

private struct WatchHome: View {
    @EnvironmentObject var bridge: BLECentralBridge
    @EnvironmentObject var companion: Companion
    @Binding var tab: Int
    @State private var scanning = false

    var body: some View {
        List {
            VStack(spacing: 7) {
                OrbFace(level: companion.live?.level)
                Text(
                    bridge.pairedWatchName == nil
                        ? "Pair your watch"
                        : companion.nickname.isEmpty
                            ? bridge.pairedWatchName ?? "Orb Watch" : companion.nickname
                ).font(.title2.bold())
                Label(
                    bridge.status.isOnline ? "Connected via Bluetooth" : bridge.status.label,
                    systemImage: bridge.status.isOnline
                        ? "checkmark.circle.fill" : "antenna.radiowaves.left.and.right"
                )
                .font(.subheadline).foregroundStyle(
                    bridge.status.isOnline ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                if !bridge.status.isOnline, let date = companion.lastSeen {
                    Text("Last seen \(date,style:.relative) ago").font(.footnote).foregroundStyle(.secondary)
                }
            }.frame(maxWidth: .infinity).multilineTextAlignment(.center).listRowBackground(Color.clear)
            if case .bluetoothOff(let reason) = bridge.status {
                Section {
                    Text(
                        reason.contains("Permission")
                            ? "Allow Bluetooth access for OrbBridge in Settings."
                            : "Turn on Bluetooth in Settings and keep your watch nearby.")
                }
            } else if bridge.pairedWatchName == nil {
                Button("Find a watch") { scanning = true }
            } else {
                if !bridge.status.isOnline { Button("Reconnect") { bridge.reconnect() } }
                Section {
                    NavigationLink { WatchRemote() } label: {
                        Label("Watch settings",systemImage:"switch.2")
                    }
                    Button {
                        tab = 2
                    } label: {
                        LabeledContent {
                            Text(
                                companion.live.map {
                                    "\($0.level)%" + ($0.charging == true ? " · Charging" : "")
                                }
                                    ?? "Unavailable")
                        } label: {
                            Label("Battery", systemImage: "battery.75percent")
                        }
                    }
                    Button {
                        tab = 1
                    } label: {
                        LabeledContent {
                            Text(companion.pending ? "Unsynced changes" : companion.selectedName).lineLimit(1)
                        } label: {
                            Label("NFC Share", systemImage: "wave.3.right.circle")
                        }
                    }
                    NavigationLink {
                        AISettings()
                    } label: {
                        Label("AI Services", systemImage: "sparkles")
                    }
                }
                if let r = companion.live, r.level <= 7 && r.charging != true {
                    Text("Charge your watch to resume voice features.").foregroundStyle(.orange)
                }
                NavigationLink {
                    Diagnostics()
                } label: {
                    Label("Connection details", systemImage: "antenna.radiowaves.left.and.right")
                }
            }
        }.navigationTitle("My Watch").sheet(isPresented: $scanning) { Scanner() }
    }
}

private struct Scanner: View {
    @EnvironmentObject var bridge: BLECentralBridge
    @Environment(\.dismiss) private var dismiss
    var body: some View {
        NavigationStack {
            List {
                Section {
                    if bridge.discovered.isEmpty {
                        HStack {
                            ProgressView()
                            Text("Searching for Orb Watch…")
                        }
                    }
                    ForEach(bridge.discovered) { item in
                        Button {
                            bridge.pair(watchId: item.id)
                            dismiss()
                        } label: {
                            LabeledContent(item.name, value: "\(item.rssi) dBm")
                        }
                    }
                } footer: {
                    Text(
                        "Keep the watch awake with the BLE tether running. Enter the six-digit code shown on your watch when prompted."
                    )
                }
            }.navigationTitle("Pair Watch").toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
        }.onAppear { bridge.startScan() }.onDisappear { bridge.stopScan() }
    }
}

private struct Preferences: View {
    @EnvironmentObject var bridge: BLECentralBridge
    @EnvironmentObject var companion: Companion
    @AppStorage("appearance") var appearance = "System"
    @AppStorage("lowBattery") var alerts = false
    @State private var forget = false
    @State private var clear = false
    @State private var denied = false
    @State private var scanning = false
    var body: some View {
        Form {
            Section("Watch") {
                if bridge.pairedWatchName != nil {
                    NavigationLink("Watch settings") { WatchRemote() }
                    TextField(
                        "Watch nickname",
                        text: Binding(
                            get: { companion.nickname }, set: { companion.rename(String($0.prefix(40))) }))
                    Button("Reconnect") { bridge.reconnect() }
                } else {
                    Button("Pair watch") { scanning = true }
                }
                NavigationLink("Watch controls") {
                    List {
                        LabeledContent("Hold top button", value: "Assistant")
                        LabeledContent("Press bottom button", value: "Wake or sleep")
                        LabeledContent("Press bottom twice", value: "Last transcript")
                        LabeledContent("Rotate bezel", value: "Change face or scroll")
                    }.navigationTitle("Watch Controls")
                }
            }
            Section {
                NavigationLink {
                    AISettings()
                } label: {
                    Label("AI Services", systemImage: "sparkles")
                }
                NavigationLink {
                    OfflineLanguages()
                } label: {
                    LabeledContent("Offline Languages", value: "Future")
                }
            }
            Section("Preferences") {
                Picker("Appearance", selection: $appearance) {
                    ForEach(["System", "Light", "Dark"], id: \.self) { Text($0) }
                }
                Toggle("Low battery alerts", isOn: $alerts).onChange(of: alerts) { _, on in
                    if on {
                        Task {
                            if (try? await UNUserNotificationCenter.current().requestAuthorization(options: [
                                .alert, .sound,
                            ])) != true {
                                alerts = false
                                denied = true
                            }
                        }
                    }
                }
                if denied {
                    Text("Allow notifications in iPhone Settings to receive alerts.").font(.footnote)
                }
            }
            Section {
                NavigationLink("Diagnostics") { Diagnostics() }
                Button("Clear battery history", role: .destructive) { clear = true }
                    .confirmationDialog(
                        "Clear all battery readings for this watch?", isPresented: $clear,
                        titleVisibility: .visible
                    ) {
                        Button("Clear history", role: .destructive) { companion.clear() }
                    }
                if bridge.pairedWatchName != nil {
                    Button("Forget watch", role: .destructive) { forget = true }
                        .confirmationDialog(
                            "Forget this watch?", isPresented: $forget, titleVisibility: .visible
                        ) {
                            Button("Forget watch", role: .destructive) { bridge.forgetWatch() }
                        } message: {
                            Text(
                                "Copied keys remain on the watch. Remove them in AI Services first if needed. To pair again with a passcode, also forget the device in iPhone Bluetooth settings and reset the watch bond."
                            )
                        }
                }
            }
        }.navigationTitle("Settings").sheet(isPresented: $scanning) { Scanner() }
    }
}

private struct Diagnostics: View {
    @EnvironmentObject var bridge: BLECentralBridge
    @EnvironmentObject var companion: Companion
    @State private var query = ""
    @State private var copied = false
    var entries: [String] {
        bridge.logs.reversed().filter { query.isEmpty || $0.localizedCaseInsensitiveContains(query) }
    }
    var body: some View {
        List {
            Section {
                Text(bridge.status.label)
                if !companion.linkHint.isEmpty { Text(companion.linkHint).font(.footnote) }
                LabeledContent("Active streams", value: "\(bridge.stats.activeStreams)")
                LabeledContent(
                    "Received",
                    value: Int64(clamping: bridge.stats.rxBytes).formatted(.byteCount(style: .file)))
                LabeledContent(
                    "Sent", value: Int64(clamping: bridge.stats.txBytes).formatted(.byteCount(style: .file)))
            }
            Section("Bridge log") {
                Button(copied ? "Copied" : "Copy filtered log") {
                    UIPasteboard.general.string = entries.joined(separator: "\n")
                    copied = true
                }.disabled(entries.isEmpty)
                ForEach(Array(entries.enumerated()), id: \.offset) { entry in
                    Text(entry.element).font(.footnote.monospaced()).textSelection(.enabled)
                }
            }
        }.searchable(text: $query).navigationTitle("Diagnostics")
    }
}
