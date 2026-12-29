import Foundation

public enum MuxConstants {
    public static let frameHeaderLen = 5
    public static let maxPayloadLen = 1024
    public static let initialTcpWindow: UInt32 = 32_768
    public static let windowReplenishThreshold: UInt32 = 8_192

    public static let serviceUUIDString = "6E400001-5B9C-4F18-9A12-0FB7A1C30000"
    public static let psmCharUUIDString = "6E400002-5B9C-4F18-9A12-0FB7A1C30000"
    public static let controlWakeCharUUIDString = "6E400003-5B9C-4F18-9A12-0FB7A1C30000"
    public static let timeSyncCharUUIDString = "6E400004-5B9C-4F18-9A12-0FB7A1C30000"
    public static let defaultSpsm: UInt16 = 0x0081
}

public enum FrameKind: UInt8, Sendable {
    case tcpOpen = 0x01
    case tcpOpenAck = 0x02
    case tcpData = 0x03
    case tcpWindow = 0x04
    case tcpFin = 0x05
    case tcpRst = 0x06
    case udpSend = 0x10
    case udpRecv = 0x11
    case dnsQuery = 0x12
    case dnsResp = 0x13
    case ping = 0x20
    case pong = 0x21
    case settings = 0x22
    case settingsReply = 0x23
    case aiWarm = 0x30
    case aiStart = 0x31
    case aiAudioUp = 0x32
    case aiAudioUpEnd = 0x33
    case aiAudioDown = 0x34
    case aiTranscript = 0x35
    case aiEnd = 0x36

    public var isAi: Bool {
        rawValue >= 0x30 && rawValue <= 0x36
    }
}

public enum MuxProtocolError: Error, Equatable {
    case unknownFrameKind(UInt8)
    case payloadTooLarge(Int)
    case invalidPayloadLength(Int)
    case unsupportedIPVersion(UInt8)
}

public struct MuxFrame: Equatable, Sendable {
    public var kind: FrameKind
    public var streamId: UInt16
    public var payload: Data

    public init(kind: FrameKind, streamId: UInt16, payload: Data = Data()) {
        self.kind = kind
        self.streamId = streamId
        self.payload = payload
    }

    public func encode() throws -> Data {
        guard payload.count <= MuxConstants.maxPayloadLen else {
            throw MuxProtocolError.payloadTooLarge(payload.count)
        }
        var out = Data(capacity: MuxConstants.frameHeaderLen + payload.count)
        out.append(kind.rawValue)
        var sid = streamId.littleEndian
        withUnsafeBytes(of: &sid) { out.append(contentsOf: $0) }
        var plen = UInt16(payload.count).littleEndian
        withUnsafeBytes(of: &plen) { out.append(contentsOf: $0) }
        out.append(payload)
        return out
    }

    public static func tcpOpenAck(streamId: UInt16, status: UInt8, initialWindow: UInt32) -> MuxFrame {
        var payload = Data(capacity: 5)
        payload.append(status)
        var win = initialWindow.littleEndian
        withUnsafeBytes(of: &win) { payload.append(contentsOf: $0) }
        return MuxFrame(kind: .tcpOpenAck, streamId: streamId, payload: payload)
    }

    public static func tcpData(streamId: UInt16, data: Data) -> MuxFrame {
        MuxFrame(kind: .tcpData, streamId: streamId, payload: data)
    }

    public static func tcpWindow(streamId: UInt16, bytesConsumed: UInt32) -> MuxFrame {
        var payload = Data(capacity: 4)
        var val = bytesConsumed.littleEndian
        withUnsafeBytes(of: &val) { payload.append(contentsOf: $0) }
        return MuxFrame(kind: .tcpWindow, streamId: streamId, payload: payload)
    }

    public static func tcpFin(streamId: UInt16) -> MuxFrame {
        MuxFrame(kind: .tcpFin, streamId: streamId)
    }

    public static func tcpRst(streamId: UInt16) -> MuxFrame {
        MuxFrame(kind: .tcpRst, streamId: streamId)
    }

    public static func udpRecv(streamId: UInt16, ipv4Octets: [UInt8], port: UInt16, data: Data) -> MuxFrame {
        var payload = Data(capacity: 7 + data.count)
        payload.append(4)
        payload.append(contentsOf: ipv4Octets.prefix(4))
        var p = port.littleEndian
        withUnsafeBytes(of: &p) { payload.append(contentsOf: $0) }
        payload.append(data)
        return MuxFrame(kind: .udpRecv, streamId: streamId, payload: payload)
    }

    public static func dnsResp(streamId: UInt16, wire: Data) -> MuxFrame {
        MuxFrame(kind: .dnsResp, streamId: streamId, payload: wire)
    }

    public static func ping(seq: UInt64, batteryPct: UInt8) -> MuxFrame {
        var payload = Data(capacity: 9)
        var s = seq.littleEndian
        withUnsafeBytes(of: &s) { payload.append(contentsOf: $0) }
        payload.append(batteryPct)
        return MuxFrame(kind: .ping, streamId: 0, payload: payload)
    }

    public static func aiAudioDown(streamId: UInt16, data: Data) -> MuxFrame {
        MuxFrame(kind: .aiAudioDown, streamId: streamId, payload: data)
    }

    public static func aiTranscript(streamId: UInt16, text: String) -> MuxFrame {
        let utf8 = Data(text.utf8.prefix(MuxConstants.maxPayloadLen))
        return MuxFrame(kind: .aiTranscript, streamId: streamId, payload: utf8)
    }

    public static func aiEnd(streamId: UInt16, status: UInt8, error: String = "") -> MuxFrame {
        var payload = Data(capacity: 1 + min(error.utf8.count, MuxConstants.maxPayloadLen - 1))
        payload.append(status)
        if !error.isEmpty {
            let maxBytes = MuxConstants.maxPayloadLen - 1
            var endIdx = error.endIndex
            while error[..<endIdx].utf8.count > maxBytes && endIdx > error.startIndex {
                endIdx = error.index(before: endIdx)
            }
            payload.append(contentsOf: error[..<endIdx].utf8)
        }
        return MuxFrame(kind: .aiEnd, streamId: streamId, payload: payload)
    }
}

public struct EndpointV4: Equatable, Sendable {
    public let octets: [UInt8]
    public let hostString: String
    public let port: UInt16

    public static func parse(from payload: Data, offset: Int = 0) throws -> (EndpointV4, Data) {
        guard payload.count >= offset + 7 else {
            throw MuxProtocolError.invalidPayloadLength(payload.count)
        }
        let idx = payload.startIndex + offset
        let ipVer = payload[idx]
        guard ipVer == 4 else {
            throw MuxProtocolError.unsupportedIPVersion(ipVer)
        }
        let b0 = payload[idx + 1]
        let b1 = payload[idx + 2]
        let b2 = payload[idx + 3]
        let b3 = payload[idx + 4]
        let port = UInt16(payload[idx + 5]) | (UInt16(payload[idx + 6]) << 8)
        let host = "\(b0).\(b1).\(b2).\(b3)"
        let rest = payload.subdata(in: (idx + 7)..<payload.endIndex)
        return (EndpointV4(octets: [b0, b1, b2, b3], hostString: host, port: port), rest)
    }
}

public final class MuxFrameDecoder {
    private var buffer = Data()

    public init() {}

    public func push(_ chunk: Data) throws -> [MuxFrame] {
        buffer.append(chunk)
        var out: [MuxFrame] = []
        var offset = buffer.startIndex

        while buffer.endIndex - offset >= MuxConstants.frameHeaderLen {
            let kindRaw = buffer[offset]
            guard let kind = FrameKind(rawValue: kindRaw) else {
                buffer.removeAll()
                throw MuxProtocolError.unknownFrameKind(kindRaw)
            }
            let sid = UInt16(buffer[offset + 1]) | (UInt16(buffer[offset + 2]) << 8)
            let plen = Int(UInt16(buffer[offset + 3]) | (UInt16(buffer[offset + 4]) << 8))
            guard plen <= MuxConstants.maxPayloadLen else {
                buffer.removeAll()
                throw MuxProtocolError.payloadTooLarge(plen)
            }
            guard buffer.endIndex - offset >= MuxConstants.frameHeaderLen + plen else {
                break
            }
            let payloadStart = offset + MuxConstants.frameHeaderLen
            let payloadEnd = payloadStart + plen
            let payload = buffer.subdata(in: payloadStart..<payloadEnd)
            out.append(MuxFrame(kind: kind, streamId: sid, payload: payload))
            offset = payloadEnd
        }

        if offset > buffer.startIndex {
            buffer.removeSubrange(buffer.startIndex..<offset)
        }
        return out
    }

    public func reset() {
        buffer.removeAll()
    }
}
