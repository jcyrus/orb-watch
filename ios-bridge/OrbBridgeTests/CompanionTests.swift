import XCTest

@testable import OrbBridge

final class CompanionTests: XCTestCase {
    func testDestinations() {
        XCTAssertEqual(ShareCard.destination("person@example.net"), "mailto:person@example.net")
        XCTAssertEqual(ShareCard.destination("+84 12345678"), "tel:+8412345678")
        XCTAssertEqual(ShareCard.destination("example.net"), "https://example.net")
        XCTAssertNil(ShareCard.destination("javascript:example()"))
        XCTAssertNil(ShareCard.destination("https://example.net/" + String(repeating: "a", count: 1024)))
    }

    func testDeckSelection() {
        var deck = Deck(cards: [ShareCard(name: "a"), ShareCard(name: "b")])
        deck.move(0, by: 1)
        XCTAssertEqual(deck.current?.name, "a")
        deck.remove(0)
        deck.remove(0)
        XCTAssertEqual(deck.current?.name, "a")
    }

    func testFragmentation() throws {
        let deck = Deck(
            cards: Array(repeating: ShareCard(name: "Hà Nội", url: "https://example.net"), count: 30))
        let frames = try SettingsRequest(op: "set", base: deck, deck: deck).frames(8)
        XCTAssertGreaterThan(frames.count, 1)
        var bytes = Data()
        for (i, frame) in frames.enumerated() {
            XCTAssertLessThan(try frame.encode().count, 980)
            XCTAssertEqual(frame.payload[0], UInt8(i))
            XCTAssertEqual(frame.payload[1], i + 1 == frames.count ? 1 : 0)
            bytes.append(frame.payload.dropFirst(2))
        }
        let obj = try JSONSerialization.jsonObject(with: bytes) as? [String: Any]
        XCTAssertEqual(obj?["op"] as? String, "set")
    }

    func testDrainSkipsGapsAndCharging() {
        let start = Date()
        var samples = (0...12).map { i in
            Reading(date: start.addingTimeInterval(Double(i) * 300), level: 95 - i, charging: false)
        }
        samples.append(Reading(date: start.addingTimeInterval(7200), level: 10, charging: false))
        samples.append(Reading(date: start.addingTimeInterval(7500), level: 70, charging: true))
        XCTAssertEqual(Reading.drain(samples) ?? 0, 12, accuracy: 0.001)
        XCTAssertNil(Reading.drain(Array(samples.suffix(2))))
    }
}

extension CompanionTests {
    func testOfflineConflictAndAcknowledgement() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = Companion(directory: directory)
        model.select("a")
        var sent = [MuxFrame]()
        model.transmit = {
            sent = $0
            XCTAssertEqual($1, "a")
        }
        var pong = Data(repeating: 0, count: 8)
        pong.append(contentsOf: [80, 1, 0, 1])
        model.receivePong(pong, id: "a", verified: false)
        XCTAssertTrue(sent.isEmpty)
        model.receivePong(pong, id: "a", verified: true)
        let card = ShareCard(name: "Phone", url: "tel:12345678")
        let deck = Deck(cards: [card])
        func reply(_ deck: Deck) throws {
            let body = try JSONEncoder().encode(["deck": deck])
            model.receive(
                MuxFrame(
                    kind: .settingsReply, streamId: try XCTUnwrap(sent.first?.streamId),
                    payload: Data([0, 1]) + body))
        }
        try reply(deck)
        model.disconnect()
        model.edit { $0.cards.append(card) }
        let local = model.deck
        model.select("b")
        XCTAssertTrue(model.deck.cards.isEmpty)
        model.select("a")
        XCTAssertEqual(model.deck, local)
        model.receivePong(pong, id: "a", verified: true)
        let changed = Deck(cards: [ShareCard(name: "Changed", url: "tel:11111111")])
        try reply(changed)
        XCTAssertTrue(model.conflict)
        XCTAssertTrue(model.pending)
        model.request("replace")
        let req = try JSONSerialization.jsonObject(with: Data(sent[0].payload.dropFirst(2))) as? [String: Any]
        XCTAssertEqual(req?["op"] as? String, "set")
        XCTAssertTrue(model.pending)
        try reply(local)
        XCTAssertFalse(model.pending)
        XCTAssertFalse(model.conflict)
        XCTAssertEqual(model.deck, local)
    }

    func testUnknownReadingAndLegacyPong() {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = Companion(directory: directory)
        model.select("a")
        var pong = Data(repeating: 0, count: 9)
        pong[8] = 255
        model.receivePong(pong, id: "a", verified: false)
        XCTAssertNil(model.live)
        XCTAssertTrue(model.readings.isEmpty)
        pong[8] = 60
        model.receivePong(pong, id: "a", verified: false)
        XCTAssertEqual(model.live?.level, 60)
        XCTAssertNil(model.live?.charging)
        XCTAssertFalse(model.trusted)
    }
}

extension CompanionTests {
    func testRemoteSettingsRequireCapabilityAndFreshState() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let model = Companion(directory: dir)
        model.select("remote")
        var sent = [MuxFrame]()
        model.transmit = { frames, _ in sent = frames }
        func respond(_ body: String) throws {
            let id = try XCTUnwrap(sent.first?.streamId)
            model.receive(
                MuxFrame(kind: .settingsReply, streamId: id, payload: Data([0, 1]) + Data(body.utf8)))
            sent = []
        }
        var pong = Data(repeating: 0, count: 8)
        pong.append(contentsOf: [67, 1, 1, 1])
        model.receivePong(pong, id: "remote", verified: true)
        try respond(#"{"copied":false}"#)
        model.remote()
        XCTAssertTrue(sent.isEmpty)
        pong.append(1)
        model.receivePong(pong, id: "remote", verified: true)
        model.remote("update", value: 1, confirmed: true)
        XCTAssertTrue(sent.isEmpty)
        model.remote()
        try respond(
            #"""
            {"watch":{"wrist":70,"dock":85,"volume":80,"timeout":10,"aod":0,"pair":0,
            "saver":false,"idle":true,"deep":false,"sleep":false,"gps":true,"nfc":true,
            "haptics":true,"bluetooth":true,"bonded":true,"voice":true,"pairs":["EN / VI"],
            "provider":"gemini","aiVoice":"Aoede","model":"example","gpsStatus":"On","nfcStatus":"On",
            "tier":"Active","docked":true,"voltage":4100,"uptime":123,"sleeps":0,"wifi":true,
            "ssh":false,"alwaysSSH":false,"sshConnected":false,"update":false,"remaining":0,
            "ssid":"Home","ip":"192.0.2.8"},"networks":[{"name":"Home","security":"Connected","id":0}]}
            """#)
        XCTAssertEqual(model.settings?.ip, "192.0.2.8")
        XCTAssertEqual(model.networks.first?.savedID, 0)
        model.remote("update", value: 1, confirmed: true)
        let req =
            try JSONSerialization.jsonObject(with: Data(try XCTUnwrap(sent.first).payload.dropFirst(2)))
            as? [String: Any]
        XCTAssertEqual(req?["action"] as? String, "update")
        XCTAssertEqual(req?["confirmed"] as? Bool, true)
        try respond(#"{"error":"Busy"}"#)
        XCTAssertEqual(model.remoteError, "Busy")
        XCTAssertFalse(model.fresh)
        model.disconnect()
        model.remote("wifi", value: 0)
        XCTAssertTrue(sent.isEmpty)
        let restored = Companion(directory: dir)
        restored.select("remote")
        XCTAssertEqual(restored.settings?.ssid, "Home")
        XCTAssertFalse(restored.fresh)
        XCTAssertTrue(restored.networks.isEmpty)
    }
}
