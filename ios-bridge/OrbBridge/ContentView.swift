import SwiftUI

struct ContentView: View {
    @StateObject private var bridge = BLECentralBridge()
    @State private var showScanner = false

    var body: some View {
        NavigationStack {
            List {
                Section("Tether Status") {
                    HStack(spacing: 12) {
                        Circle()
                            .fill(bridge.status.isOnline ? Color.blue : Color.orange)
                            .frame(width: 12, height: 12)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(bridge.status.label)
                                .font(.headline)
                            if let name = bridge.pairedWatchName {
                                Text("Watch: \(name)")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }

                    HStack {
                        StatTile(title: "Streams", value: "\(bridge.stats.activeStreams)")
                        StatTile(
                            title: "Watch Batt",
                            value: bridge.stats.watchBatteryPct.map { "\($0)%" } ?? "--"
                        )
                        StatTile(title: "RX", value: formatBytes(bridge.stats.rxBytes))
                        StatTile(title: "TX", value: formatBytes(bridge.stats.txBytes))
                    }
                    .padding(.vertical, 4)
                }

                Section("Controls") {
                    if bridge.pairedWatchName == nil {
                        Button("Pair orb-watch") {
                            bridge.startScan()
                            showScanner = true
                        }
                    } else {
                        Button("Reconnect Now") {
                            bridge.reconnect()
                        }
                        Button("Scan / Re-Pair Watch") {
                            bridge.startScan()
                            showScanner = true
                        }
                        Button("Forget Watch", role: .destructive) {
                            bridge.forgetWatch()
                        }
                    }
                }

                Section("Bridge Log") {
                    if bridge.logs.isEmpty {
                        Text("No events yet")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(Array(bridge.logs.reversed().enumerated()), id: \.offset) { _, entry in
                            Text(entry)
                                .font(.system(.caption2, design: .monospaced))
                                .textSelection(.enabled)
                        }
                    }
                }
            }
            .navigationTitle("OrbBridge")
            .sheet(isPresented: $showScanner) {
                NavigationStack {
                    List(bridge.discovered) { item in
                        Button {
                            bridge.pair(watchId: item.id)
                            showScanner = false
                        } label: {
                            HStack {
                                VStack(alignment: .leading) {
                                    Text(item.name).font(.headline)
                                    Text(item.id.uuidString).font(.caption2).foregroundStyle(.secondary)
                                }
                                Spacer()
                                Text("\(item.rssi) dBm")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                    .overlay {
                        if bridge.discovered.isEmpty {
                            ContentUnavailableView(
                                "Searching for orb-watch",
                                systemImage: "dot.radiowaves.left.and.right",
                                description: Text("Ensure orb-ble-tether is running on the SM-R800.")
                            )
                        }
                    }
                    .navigationTitle("Select Watch")
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Cancel") {
                                bridge.stopScan()
                                showScanner = false
                            }
                        }
                    }
                }
            }
        }
        .preferredColorScheme(.dark)
    }

    private func formatBytes(_ n: UInt64) -> String {
        if n < 1024 { return "\(n) B" }
        if n < 1024 * 1024 { return String(format: "%.1f KB", Double(n) / 1024.0) }
        return String(format: "%.2f MB", Double(n) / (1024.0 * 1024.0))
    }
}

private struct StatTile: View {
    let title: String
    let value: String

    var body: some View {
        VStack(spacing: 2) {
            Text(value)
                .font(.subheadline.monospacedDigit().weight(.semibold))
            Text(title)
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity)
    }
}
