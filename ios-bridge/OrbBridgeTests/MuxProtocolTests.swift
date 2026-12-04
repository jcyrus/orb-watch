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

    func testAiMuxFramesRoundTripAndUtf8Truncation() throws {
        let frames: [MuxFrame] = [
            MuxFrame(kind: .aiWarm, streamId: 0),
            MuxFrame(kind: .aiStart, streamId: 5, payload: Data([0x01]) + Data("{\"mode\":\"live\"}".utf8)),
            MuxFrame(kind: .aiAudioUp, streamId: 5, payload: Data([1, 2, 3, 4])),
            MuxFrame(kind: .aiAudioUpEnd, streamId: 5),
            .aiAudioDown(streamId: 5, data: Data([9, 8, 7, 6])),
            .aiTranscript(streamId: 5, text: "Xin chào"),
            .aiEnd(streamId: 5, status: 1, error: String(repeating: "é", count: 700)),
        ]
        var wire = Data()
        for f in frames {
            XCTAssertTrue(f.kind.isAi)
            try wire.append(f.encode())
        }
        let decoder = MuxFrameDecoder()
        let decoded = try decoder.push(wire)
        XCTAssertEqual(decoded, frames)
        XCTAssertLessThanOrEqual(frames.last!.payload.count, MuxConstants.maxPayloadLen)
    }

    func testImaAdpcmGoldenVectorAndRoundTrip() {
        let samples: [Int16] = [0, 1000, 4000, 12000, 16000, 8000, -4000, -12000]
        var pcm = Data()
        for s in samples {
            var le = s.littleEndian
            withUnsafeBytes(of: &le) { pcm.append(contentsOf: $0) }
        }
        let enc = ImaAdpcmEncoder()
        let encoded = enc.encodeBlock(pcmS16LE: pcm)
        XCTAssertEqual([UInt8](encoded), [0x00, 0x00, 0x00, 0x01, 0x77, 0x77, 0xF7, 0x0F])

        let decoded = ImaAdpcmDecoder.decodeBlock(encoded)
        XCTAssertEqual(decoded.count, samples.count * 2)

        // Odd and even sine round-trip check
        for count in [1599, 1600] {
            var sinePcm = Data(capacity: count * 2)
            for i in 0..<count {
                let v = Int16(sin(Double(i) * 0.15) * 16000.0)
                var le = v.littleEndian
                withUnsafeBytes(of: &le) { sinePcm.append(contentsOf: $0) }
            }
            let block = ImaAdpcmEncoder().encodeBlock(pcmS16LE: sinePcm)
            let out = ImaAdpcmDecoder.decodeBlock(block)
            XCTAssertEqual(out.count, count * 2)
        }
    }

    func testPcm16kMonoToWavHeader() {
        let pcm = Data([0x01, 0x02, 0x03, 0x04])
        let wav = pcm16kMonoToWav(pcm)
        XCTAssertEqual(wav.count, 48)
        XCTAssertEqual(String(data: wav.subdata(in: 0..<4), encoding: .ascii), "RIFF")
        XCTAssertEqual(String(data: wav.subdata(in: 8..<12), encoding: .ascii), "WAVE")
        XCTAssertEqual(wav.subdata(in: 44..<48), pcm)
    }
}
