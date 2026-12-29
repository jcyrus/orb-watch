import Combine
import Foundation
import Security
import UserNotifications

struct ShareCard: Codable, Equatable {
    var name = ""
    var url = ""

    static func destination(_ value: String) -> String? {
        var s = value.trimmingCharacters(in: .whitespacesAndNewlines)
        if !s.contains(":") {
            if s.contains("@") {
                s = "mailto:" + s
            } else if s.first == "+" || s.first?.isNumber == true {
                s = "tel:" + s
            } else {
                s = "https://" + s
            }
        }
        if s.hasPrefix("tel:") { s = s.replacingOccurrences(of: " ", with: "") }
        guard !s.contains(where: \.isWhitespace), s.utf8.count <= 1014 else { return nil }
        if s.range(
            of: #"^tel:\+?[0-9]{5,15}$|^mailto:[^@:\s]+@[^@:\s]+\.[^@:\s]+$"#, options: .regularExpression
        ) != nil {
            return s
        }
        guard s.hasPrefix("https://") || s.hasPrefix("http://"),
            let url = URL(string: s), let host = url.host(), host.contains("."), url.user == nil,
            url.absoluteString.utf8.count <= 1014
        else { return nil }
        return url.absoluteString
    }
}

struct Deck: Codable, Equatable {
    var cards: [ShareCard] = []
    var selected = 0
    var current: ShareCard? { cards.indices.contains(selected) ? cards[selected] : nil }
    mutating func move(_ index: Int, by delta: Int) {
        let to = index + delta
        guard cards.indices.contains(to) else { return }
        cards.swapAt(index, to)
        if selected == index { selected = to } else if selected == to { selected = index }
    }
    mutating func remove(_ index: Int) {
        guard cards.count > 1 else { return }
        cards.remove(at: index)
        if selected > index || selected == cards.count { selected -= 1 }
    }
}

struct Reading: Codable, Identifiable {
    var date: Date
    var level: Int
    var charging: Bool?
    var id: Date { date }

    static func drain(_ readings: [Reading]) -> Double? {
        var hours = 0.0
        var points = 0
        for (a, b) in zip(readings, readings.dropFirst()) {
            let gap = b.date.timeIntervalSince(a.date)
            guard gap > 0, gap < 660, a.charging == false, b.charging == false, a.level >= b.level else {
                continue
            }
            hours += gap / 3600
            points += a.level - b.level
        }
        return hours >= 1 && points >= 2 ? Double(points) / hours : nil
    }
}

enum Credential: String, CaseIterable, Identifiable {
    case shared, translate, assistant
    var id: String { rawValue }
    var title: String { self == .shared ? "Shared Gemini key" : rawValue.capitalized }
    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "dev.orbwatch.bridge.gemini", kSecAttrAccount as String: rawValue,
        ]
    }
    var value: String? {
        var q = query
        q[kSecReturnData as String] = true
        var data: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &data) == errSecSuccess, let bytes = data as? Data
        else { return nil }
        return String(data: bytes, encoding: .utf8)
    }
    var effective: String? { value ?? Credential.shared.value }

    func store(_ key: String?) -> Bool {
        guard let key else {
            let result = SecItemDelete(query as CFDictionary)
            return result == errSecSuccess || result == errSecItemNotFound
        }
        let changes: [String: Any] = [
            kSecValueData as String: Data(key.utf8),
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let result = SecItemUpdate(query as CFDictionary, changes as CFDictionary)
        if result == errSecItemNotFound {
            return SecItemAdd(query.merging(changes) { _, v in v } as CFDictionary, nil) == errSecSuccess
        }
        return result == errSecSuccess
    }
}

struct WatchNetwork: Codable, Hashable, Identifiable {
    let name: String
    let security: String
    let savedID: UInt32?
    var id: Self { self }
    enum CodingKeys: String, CodingKey {
        case name, security
        case savedID = "id"
    }
}

struct WatchSettings: Codable {
    let wrist, dock, volume, timeout, aod, pair: Int
    let saver, idle, deep, sleep, gps, nfc, haptics, bluetooth, bonded, voice: Bool
    let pairs: [String]
    let provider, aiVoice, model, gpsStatus, nfcStatus, tier: String
    let docked: Bool
    let voltage, uptime, sleeps: Int
    let current: Int?
    let wifi, ssh, alwaysSSH, sshConnected, update: Bool
    let ssid, ip, progress: String?
    let percent: Int?
    let remaining: Int
}

struct SettingsRequest: Encodable {
    var op: String
    var base: Deck?
    var deck: Deck?
    var translate: String?
    var assistant: String?
    var action: String?
    var value: Int?
    var confirmed: Bool?
    var network: WatchNetwork?
    var password: String?

    func frames(_ id: UInt16) throws -> [MuxFrame] {
        let data = try JSONEncoder().encode(self)
        guard data.count <= 65536 else { throw MuxProtocolError.payloadTooLarge(data.count) }
        return stride(from: 0, to: data.count, by: 900).map { start in
            let end = min(start + 900, data.count)
            let header: [UInt8] = [UInt8(start / 900), end == data.count ? 1 : 0]
            return MuxFrame(kind: .settings, streamId: id, payload: Data(header) + data[start..<end])
        }
    }
}

private struct SettingsReply: Decodable {
    let error: String?
    let deck: Deck?
    let copied: Bool?
    let watch: WatchSettings?
    let networks: [WatchNetwork]?
    let disconnecting: Bool?
}

private struct WatchData: Codable {
    var draft = Deck()
    var base: Deck?
    var dirty = false
    var readings: [Reading] = []
    var nickname = ""
    var lastSeen: Date?
    var warned = false
    var settings: WatchSettings?
    var refreshed: Date?
}

// Owned by the bridge. Access on the main queue, including restoration callbacks.
final class Companion: ObservableObject {
    @Published private var data = WatchData()
    @Published private(set) var live: Reading?
    @Published private(set) var trusted = false
    @Published private(set) var busy = false
    @Published private(set) var copied: Bool?
    @Published var message = ""
    @Published var linkHint = "Connect your watch to sync."
    @Published var conflict = false
    @Published private(set) var supportsRemote = false
    @Published private(set) var networks = [WatchNetwork]()
    @Published private(set) var remoteError = ""
    @Published private(set) var fresh = false
    var settings: WatchSettings? { data.settings }
    var refreshed: Date? { data.refreshed }
    func remote(
        _ action: String = "read", value: Int? = nil, confirmed: Bool = false, network: WatchNetwork? = nil,
        password: String? = nil
    ) {
        guard trusted, supportsRemote, !busy, fresh || action == "read" else { return }
        remoteError = ""
        if action == "scan" || action == "wifi" { networks = [] }
        send(
            SettingsRequest(
                op: "remote", action: action, value: value, confirmed: confirmed, network: network,
                password: password), operation: "remote")
    }
    private func fail(_ reason: String) {
        if operation == "remote" {
            remoteError = reason
            fresh = false
        } else {
            message = reason
        }
    }
    private var conflictingDeck: Deck?
    private var device = ""
    private var requestID: UInt16 = .random(in: 1...65000)
    private var buffer = Data()
    private var part = 0
    private var operation = ""
    private let directory: URL
    init(directory: URL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]) {
        self.directory = directory
    }
    private var file: URL {
        directory.appendingPathComponent("watch-\(device).json")
    }
    var readings: [Reading] { data.readings }
    var lastSeen: Date? { data.lastSeen }
    var deck: Deck { data.draft }
    var pending: Bool { data.dirty }
    var nickname: String { data.nickname }
    var selectedName: String { data.base?.current?.name ?? "No sync yet" }
    var transmit: (([MuxFrame], String) -> Void)?

    func select(_ id: String) {
        guard device != id else { return }
        disconnect()
        conflict = false
        conflictingDeck = nil
        message = ""
        device = id
        data = (try? JSONDecoder().decode(WatchData.self, from: Data(contentsOf: file))) ?? WatchData()
        data.readings.removeAll { $0.date < Date().addingTimeInterval(-30 * 86400) }
    }
    func disconnect() {
        remoteError = ""
        if busy { fail("Connection lost. Check the watch and retry.") }
        fresh = false
        networks = []
        supportsRemote = false
        busy = false
        live = nil
        trusted = false
        copied = nil
        linkHint = "Connect your watch to sync."
    }
    private func save() {
        guard !device.isEmpty else { return }
        do {
            try FileManager.default.createDirectory(
                at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(data).write(
                to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        } catch { message = "Couldn’t save local watch data." }
    }
    func rename(_ text: String) {
        data.nickname = text.trimmingCharacters(in: .whitespacesAndNewlines)
        save()
    }
    func clear() {
        data.readings.removeAll()
        save()
    }

    func receivePong(_ bytes: Data, id: String, verified: Bool) {
        guard !device.isEmpty, device == id, bytes.count >= 9 else { return }
        let modern = bytes.count >= 12 && bytes[9] == 1
        let secure = verified && modern && bytes[11] == 1
        supportsRemote = secure && bytes.count >= 13 && bytes[12] == 1
        if !supportsRemote { fresh = false }
        if secure && !trusted {
            trusted = true
            request("get")
        }
        trusted = secure
        linkHint =
            !modern
            ? "Update the watch and BLE tether for sync."
            : secure ? "" : "Pair again with the watch passcode to enable sync."
        let now = Date()
        data.lastSeen = now
        guard bytes[8] <= 100 else {
            live = nil
            return
        }
        let r = Reading(
            date: now, level: Int(bytes[8]), charging: modern && bytes[10] < 2 ? bytes[10] == 1 : nil)
        live = r
        if r.level > 10 || r.charging == true { data.warned = false }
        if r.level <= 10 && r.charging != true && !data.warned
            && UserDefaults.standard.bool(forKey: "lowBattery")
        {
            let note = UNMutableNotificationContent()
            note.title = "Low watch battery"
            note.body = "\(r.level)% remaining. Voice features pause at 7% off the charger."
            UNUserNotificationCenter.current().add(
                UNNotificationRequest(identifier: "orb.low", content: note, trigger: nil),
                withCompletionHandler: nil)
            data.warned = true
        }
        if let last = data.readings.last, now.timeIntervalSince(last.date) < 300, last.date < now,
            last.level == r.level, last.charging == r.charging
        {
            return
        }
        data.readings.removeAll { now.timeIntervalSince($0.date) > 30 * 86400 || $0.date >= now }
        data.readings.append(r)
        save()
    }
    func edit(_ update: (inout Deck) -> Void) {
        guard !busy else { return }
        update(&data.draft)
        data.dirty = data.draft != data.base
        message = ""
        save()
    }
    func request(_ op: String) {
        guard trusted, !busy else { return }
        var req = SettingsRequest(op: op == "reload" ? "get" : op)
        if op == "set" || op == "replace" {
            req.op = "set"
            req.base = op == "replace" ? conflictingDeck : data.base
            req.deck = data.draft
        } else if op == "copy" {
            req.translate = Credential.translate.effective
            req.assistant = Credential.assistant.effective
            guard req.translate != nil || req.assistant != nil else {
                message = "Add a key first."
                return
            }
        }
        send(req, operation: op)
    }
    private func send(_ req: SettingsRequest, operation op: String) {
        requestID &+= 1
        let id = requestID
        guard let frames = try? req.frames(id) else {
            message = "Deck too large. Shorten the links."
            return
        }
        buffer.removeAll()
        part = 0
        busy = true
        if op != "remote" { message = "" }
        operation = op
        transmit?(frames, device)
        DispatchQueue.main.asyncAfter(deadline: .now() + (op == "remote" ? 40 : 12)) { [weak self] in
            guard let self, self.busy, self.requestID == id else { return }
            self.busy = false
            self.fail("No confirmation. Refresh and retry.")
        }
    }
    func receive(_ frame: MuxFrame) {
        guard busy, frame.streamId == requestID, frame.payload.count >= 2,
            Int(frame.payload[0]) == part, buffer.count + frame.payload.count <= 65538
        else { return }
        buffer.append(frame.payload.dropFirst(2))
        part += 1
        guard frame.payload[1] == 1 else { return }
        busy = false
        guard let reply = try? JSONDecoder().decode(SettingsReply.self, from: buffer) else {
            fail("Invalid watch response.")
            return
        }
        if operation == "remote" {
            if let error = reply.error {
                fail(error)
                return
            }
            if reply.disconnecting == true {
                fail("Command accepted. Bluetooth will disconnect.")
                return
            }
            guard let state = reply.watch else {
                fail("Update the watch software first.")
                return
            }
            data.settings = state
            data.refreshed = Date()
            fresh = true
            if let found = reply.networks { networks = found }
            if !state.wifi { networks = [] }
            save()
            return
        }
        if let error = reply.error {
            message = error
            conflictingDeck = reply.deck
            conflict = reply.deck != nil
            return
        }
        copied = reply.copied
        if operation == "copy" || operation == "remove" {
            message = operation == "copy" ? "Watch keys updated." : "Copied keys removed."
            return
        }
        if pending && operation == "get" && reply.deck != deck {
            conflictingDeck = reply.deck
            conflict = reply.deck != data.base
            if conflict { message = "Watch cards changed. Choose which deck to keep." }
            return
        }
        conflict = false
        conflictingDeck = nil
        data.base = reply.deck
        data.draft = reply.deck ?? Deck()
        data.dirty = false
        message = "Cards synced."
        save()
    }
}
