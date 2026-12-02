import XCTest
@testable import OrbBridge

final class MuxProtocolTests: XCTestCase {
    func testEncodeDecodeAndPartialChunks() throws {
        let f1 = MuxFrame.tcpOpenAck(streamId: 7, status: 0, initialWindow: 32_768)
        let f2 = MuxFrame.tcpData(streamId: 7, data: Data("GET / HTTP/1.1\r\n".utf8))
        let f3 = MuxFrame.tcpWindow(streamId: 7, bytesConsumed: 8_192)
        let f4 = MuxFrame.dnsResp(streamId: 12, wire: Data([0x12, 0x34, 0x81, 0x80]))
        let f5 = MuxFrame.ping(seq: 99, batteryPct: 84)

        var wire = Data()
        for f in [f1, f2, f3, f4, f5] {
            try wire.append(f.encode())
        }

        let decoder = MuxFrameDecoder()
        var decoded: [MuxFrame] = []
        for idx in wire.indices {
            let chunk = wire.subdata(in: idx..<(idx + 1))
            try decoded.append(contentsOf: decoder.push(chunk))
        }

        XCTAssertEqual(decoded, [f1, f2, f3, f4, f5])
    }

    func testEndpointV4LittleEndianPortParsing() throws {
        // [ip_ver=4, 142.250.72.10, port=443 LE (0xBB, 0x01), extra...]
        let payload = Data([4, 142, 250, 72, 10, 0xBB, 0x01, 0xDE, 0xAD])
        let (ep, rest) = try EndpointV4.parse(from: payload)
        XCTAssertEqual(ep.hostString, "142.250.72.10")
        XCTAssertEqual(ep.port, 443)
        XCTAssertEqual(ep.octets, [142, 250, 72, 10])
        XCTAssertEqual(rest, Data([0xDE, 0xAD]))
    }

    func testRejectsOversizeAndUnknownKind() {
        let tooBig = MuxFrame(kind: .tcpData, streamId: 1, payload: Data(repeating: 0, count: 1025))
        XCTAssertThrowsError(try tooBig.encode())

        let decoder = MuxFrameDecoder()
        XCTAssertThrowsError(try decoder.push(Data([0xFE, 0x01, 0x00, 0x00, 0x00])))
    }
}
