import Charts
import SwiftUI

struct BatteryView: View {
    @EnvironmentObject var companion: Companion
    @State private var days = 1
    @State private var inspected: Date?

    var body: some View {
        TimelineView(.periodic(from: .now, by: 60)) { context in
            let start = context.date.addingTimeInterval(-Double(days) * 86400)
            let samples = companion.readings.filter { $0.date >= start }
            let latest = companion.live ?? companion.readings.last
            List {
                Section {
                    if let latest {
                        Text("\(latest.level)%").font(.largeTitle.bold()).monospacedDigit()
                        Text(latest.date, format: .dateTime.month().day().hour().minute()).font(.callout)
                        Text(
                            companion.live == nil || context.date.timeIntervalSince(latest.date) > 90
                                ? "Last known reading"
                                : latest.charging.map { $0 ? "Charging or full" : "On battery" }
                                    ?? "Charging status unavailable"
                        )
                        .font(.callout).foregroundStyle(.secondary)
                    }
                    Picker("Range", selection: $days) {
                        Text("24 Hours").tag(1)
                        Text("7 Days").tag(7)
                    }.pickerStyle(.segmented).onChange(of: days) { inspected = nil }
                    if samples.count > 1 {
                        graph(samples, start: start, end: context.date)
                    } else {
                        ContentUnavailableView(
                            "Collecting readings", systemImage: "chart.xyaxis.line",
                            description: Text("Keep the watch connected to build a battery history."))
                    }
                }
                if let low = samples.map(\.level).min(), let high = samples.map(\.level).max() {
                    Section {
                        LabeledContent("Observed range", value: "\(low)–\(high)%")
                        if let rate = Reading.drain(samples) {
                            LabeledContent("Average drain", value: String(format: "%.1f points/h", rate))
                            if let live = companion.live, live.charging == false,
                                context.date.timeIntervalSince(live.date) < 90
                            {
                                let hours = Double(max(0, live.level - 4)) / rate
                                LabeledContent(
                                    "Until 4%", value: hours < 1 ? "Under 1 hour" : "About \(Int(hours)) h")
                            }
                        }
                        if let charge = samples.last(where: { $0.charging == true }) {
                            LabeledContent(
                                "Last charging reading",
                                value: charge.date.formatted(date: .abbreviated, time: .shortened))
                        }
                        if let overnight = overnightDrain(companion.readings, now: context.date) {
                            LabeledContent("Last night, 00–06", value: "\(overnight) points")
                        }
                    } footer: {
                        Text(
                            "Blue marks show charging. Gaps indicate missing readings. Estimates require at least an hour of discharge and a two-point drop. History stays on this iPhone for 30 days."
                        )
                    }
                }
                Section("Off the charger") {
                    LabeledContent("Low battery warning", value: "10%")
                    LabeledContent("Voice features pause", value: "7%")
                    LabeledContent("Shutdown", value: "4%")
                    Text("Low voltage can cause earlier shutdown.").font(.footnote)
                }
            }
        }.navigationTitle("Battery")
    }

    func overnightDrain(_ values: [Reading], now: Date) -> Int? {
        let cal = Calendar.current
        let day = cal.startOfDay(for: now)
        let start =
            cal.component(.hour, from: now) < 6 ? cal.date(byAdding: .day, value: -1, to: day)! : day
        let end = cal.date(bySettingHour: 6, minute: 0, second: 0, of: start)!
        let night = values.filter { $0.date >= start && $0.date <= end }
        guard let a = night.first, let b = night.last, a.date.timeIntervalSince(start) < 660,
            end.timeIntervalSince(b.date) < 660,
            night.allSatisfy({ $0.charging == false }),
            zip(night, night.dropFirst()).allSatisfy({ $1.date.timeIntervalSince($0.date) < 660 })
        else { return nil }
        return max(0, a.level - b.level)
    }

    struct Point: Identifiable {
        var sample: Reading
        var segment: Int
        var id: Date { sample.date }
    }
    func graph(_ samples: [Reading], start: Date, end: Date) -> some View {
        var segment = 0
        let points = samples.enumerated().map { i, r in
            if i > 0 && r.date.timeIntervalSince(samples[i - 1].date) > 660 { segment += 1 }
            return Point(sample: r, segment: segment)
        }
        let chosen = inspected.flatMap { d in
            samples.min { abs($0.date.timeIntervalSince(d)) < abs($1.date.timeIntervalSince(d)) }
        }
        return VStack(alignment: .leading) {
            if let r = chosen {
                Text("\(r.date.formatted(date:.abbreviated,time:.shortened)) · \(r.level)%").font(.footnote)
            }
            Chart {
                ForEach(points) { p in
                    LineMark(
                        x: .value("Time", p.sample.date), y: .value("Percent", p.sample.level),
                        series: .value("Session", p.segment)
                    ).foregroundStyle(.tint)
                    PointMark(x: .value("Time", p.sample.date), y: .value("Percent", p.sample.level))
                        .symbolSize(p.sample.charging == true ? 24 : 4).foregroundStyle(
                            p.sample.charging == true ? Color.blue : Color.accentColor)
                }
                if let r = chosen { RuleMark(x: .value("Selected", r.date)).foregroundStyle(.secondary) }
            }.chartXScale(domain: start...end).chartYScale(domain: 0...100).chartXSelection(
                value: $inspected
            ).frame(height: 185)
        }
    }
}
