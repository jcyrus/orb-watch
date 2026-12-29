import Foundation
import Network

public struct MuxStats: Sendable {
    public var activeStreams: Int = 0
    public var rxBytes: UInt64 = 0
    public var txBytes: UInt64 = 0
    public var watchBatteryPct: UInt8?
}

final class MuxRouter {
    private let queue = DispatchQueue(label: "dev.orbwatch.mux")
    private let sendFrame: (MuxFrame) -> Void
    private let onStats: (MuxStats) -> Void
    private let log: (String) -> Void

    private final class TcpStream {
        let id: UInt16
        let connection: NWConnection
        var isReady = false
        var localWriteClosed = false
        var pendingToWatch = Data()
        var peerCredit: UInt32 = MuxConstants.initialTcpWindow
        var localConsumedPending: UInt32 = 0
        var recvLoopRunning = false

        init(id: UInt16, connection: NWConnection) {
            self.id = id
            self.connection = connection
        }
    }

    private final class UdpFlow {
        let id: UInt16
        let host: String
        let octets: [UInt8]
        let port: UInt16
        let connection: NWConnection
        var lastUsed: Date = Date()

        init(id: UInt16, host: String, octets: [UInt8], port: UInt16, connection: NWConnection) {
            self.id = id
            self.host = host
            self.octets = octets
            self.port = port
            self.connection = connection
        }
    }

    private var tcpStreams: [UInt16: TcpStream] = [:]
    private var udpFlows: [UInt16: UdpFlow] = [:]
    private var stats = MuxStats()
    private var statsWorkItem: DispatchWorkItem?
    private var lastReportedStreams: Int = -1

    var shouldPauseDownlink: (() -> Bool)?

    init(
        sendFrame: @escaping (MuxFrame) -> Void,
        onStats: @escaping (MuxStats) -> Void,
        log: @escaping (String) -> Void
    ) {
        self.sendFrame = sendFrame
        self.onStats = onStats
        self.log = log
    }

    func handleIncomingFrame(_ frame: MuxFrame) {
        queue.async { [weak self] in
            self?.processFrame(frame)
        }
    }

    func noteRxBytes(_ count: Int) {
        queue.async { [weak self] in
            guard let self else { return }
            self.stats.rxBytes &+= UInt64(count)
            self.emitStats()
        }
    }

    func noteTxBytes(_ count: Int) {
        queue.async { [weak self] in
            guard let self else { return }
            self.stats.txBytes &+= UInt64(count)
            self.emitStats()
        }
    }

    func resetAll() {
        queue.async { [weak self] in
            guard let self else { return }
            self.statsWorkItem?.cancel()
            self.statsWorkItem = nil
            for stream in self.tcpStreams.values {
                stream.connection.cancel()
            }
            for flow in self.udpFlows.values {
                flow.connection.cancel()
            }
            self.tcpStreams.removeAll()
            self.udpFlows.removeAll()
            self.stats.activeStreams = 0
            self.emitStats(immediate: true)
        }
    }

    func resumeBlockedTcpReceives() {
        queue.async { [weak self] in
            guard let self else { return }
            for stream in self.tcpStreams.values where stream.isReady && !stream.recvLoopRunning {
                if stream.pendingToWatch.count < Int(MuxConstants.initialTcpWindow / 2)
                    && !(self.shouldPauseDownlink?() ?? false)
                {
                    self.startTcpReceive(stream)
                }
            }
        }
    }

    private func emitStats(immediate: Bool = false) {
        stats.activeStreams = tcpStreams.count
        let streamCountChanged = stats.activeStreams != lastReportedStreams
        if immediate || streamCountChanged {
            statsWorkItem?.cancel()
            statsWorkItem = nil
            lastReportedStreams = stats.activeStreams
            onStats(stats)
            return
        }
        guard statsWorkItem == nil else { return }
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.statsWorkItem = nil
            self.lastReportedStreams = self.stats.activeStreams
            self.onStats(self.stats)
        }
        statsWorkItem = work
        queue.asyncAfter(deadline: .now() + 0.25, execute: work)
    }

    private func processFrame(_ frame: MuxFrame) {
        switch frame.kind {
        case .tcpOpen:
            openTcpStream(streamId: frame.streamId, payload: frame.payload)
        case .tcpData:
            writeTcpData(streamId: frame.streamId, data: frame.payload)
        case .tcpWindow:
            if frame.payload.count == 4 {
                let delta = UInt32(frame.payload[0])
                    | (UInt32(frame.payload[1]) << 8)
                    | (UInt32(frame.payload[2]) << 16)
                    | (UInt32(frame.payload[3]) << 24)
                if let stream = tcpStreams[frame.streamId] {
                    stream.peerCredit &+= delta
                    drainToWatch(stream)
                }
            }
        case .tcpFin:
            if let stream = tcpStreams[frame.streamId] {
                stream.localWriteClosed = true
                stream.connection.send(content: nil, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed({ _ in }))
            }
        case .tcpRst:
            if let stream = tcpStreams.removeValue(forKey: frame.streamId) {
                stream.connection.cancel()
                emitStats()
            }
        case .udpSend:
            handleUdpSend(streamId: frame.streamId, payload: frame.payload)
        case .dnsQuery:
            handleDnsQuery(streamId: frame.streamId, wire: frame.payload)
        case .pong:
            if frame.payload.count >= 9 {
                stats.watchBatteryPct = frame.payload[8] <= 100 ? frame.payload[8] : nil
                emitStats()
            }
        case .ping:
            let bat = stats.watchBatteryPct ?? 100
            let seq = frame.payload.prefix(8)
            var reply = Data(seq)
            while reply.count < 8 { reply.append(0) }
            reply.append(bat)
            sendFrame(MuxFrame(kind: .pong, streamId: 0, payload: reply))
        default:
            break
        }
    }

    private func openTcpStream(streamId: UInt16, payload: Data) {
        guard let (ep, _) = try? EndpointV4.parse(from: payload),
              let nwPort = NWEndpoint.Port(rawValue: ep.port)
        else {
            sendFrame(.tcpOpenAck(streamId: streamId, status: 2, initialWindow: 0))
            return
        }

        let params = NWParameters.tcp
        if let tcpOpts = params.defaultProtocolStack.transportProtocol as? NWProtocolTCP.Options {
            tcpOpts.noDelay = true
        }
        let conn = NWConnection(host: NWEndpoint.Host(ep.hostString), port: nwPort, using: params)
        let stream = TcpStream(id: streamId, connection: conn)
        tcpStreams[streamId] = stream
        emitStats()

        conn.stateUpdateHandler = { [weak self] state in
            self?.queue.async {
                guard let self, let current = self.tcpStreams[streamId], current === stream else { return }
                switch state {
                case .ready:
                    if !stream.isReady {
                        stream.isReady = true
                        self.sendFrame(.tcpOpenAck(streamId: streamId, status: 0, initialWindow: MuxConstants.initialTcpWindow))
                        self.startTcpReceive(stream)
                    }
                case .failed(let err):
                    self.log("TCP \(streamId) (\(ep.hostString):\(ep.port)) failed: \(err.localizedDescription)")
                    if !stream.isReady {
                        self.sendFrame(.tcpOpenAck(streamId: streamId, status: 1, initialWindow: 0))
                    } else {
                        self.sendFrame(.tcpRst(streamId: streamId))
                    }
                    self.tcpStreams.removeValue(forKey: streamId)
                    conn.cancel()
                    self.emitStats()
                case .cancelled:
                    self.tcpStreams.removeValue(forKey: streamId)
                    self.emitStats()
                default:
                    break
                }
            }
        }
        conn.start(queue: queue)
    }

    private func startTcpReceive(_ stream: TcpStream) {
        guard !stream.recvLoopRunning else { return }
        stream.recvLoopRunning = true
        scheduleTcpReceive(stream)
    }

    private func scheduleTcpReceive(_ stream: TcpStream) {
        stream.connection.receive(minimumIncompleteLength: 1, maximumLength: 4096) { [weak self] data, _, isComplete, error in
            guard let self else { return }
            self.queue.async {
                guard let current = self.tcpStreams[stream.id], current === stream else { return }
                if let data, !data.isEmpty {
                    stream.pendingToWatch.append(data)
                    self.drainToWatch(stream)
                }
                if error != nil {
                    self.sendFrame(.tcpRst(streamId: stream.id))
                    self.tcpStreams.removeValue(forKey: stream.id)
                    stream.connection.cancel()
                    self.emitStats()
                    return
                }
                if isComplete {
                    self.drainToWatch(stream)
                    self.sendFrame(.tcpFin(streamId: stream.id))
                    stream.recvLoopRunning = false
                    if stream.localWriteClosed {
                        self.tcpStreams.removeValue(forKey: stream.id)
                        stream.connection.cancel()
                        self.emitStats()
                    }
                    return
                }
                // Apply backpressure on NWConnection if watch receive window or L2CAP write queue is full
                if stream.pendingToWatch.count < Int(MuxConstants.initialTcpWindow)
                    && !(self.shouldPauseDownlink?() ?? false)
                {
                    self.scheduleTcpReceive(stream)
                } else {
                    stream.recvLoopRunning = false
                }
            }
        }
    }

    private func drainToWatch(_ stream: TcpStream) {
        while !stream.pendingToWatch.isEmpty && stream.peerCredit > 0 {
            let chunkLen = min(stream.pendingToWatch.count, 960, Int(stream.peerCredit))
            let chunk = stream.pendingToWatch.prefix(chunkLen)
            stream.pendingToWatch.removeFirst(chunkLen)
            stream.peerCredit -= UInt32(chunkLen)
            sendFrame(.tcpData(streamId: stream.id, data: Data(chunk)))
        }
        if stream.isReady && !stream.recvLoopRunning
            && stream.pendingToWatch.count < Int(MuxConstants.initialTcpWindow / 2)
            && !(shouldPauseDownlink?() ?? false)
        {
            startTcpReceive(stream)
        }
    }

    private func writeTcpData(streamId: UInt16, data: Data) {
        guard let stream = tcpStreams[streamId] else { return }
        stream.connection.send(content: data, completion: .contentProcessed({ [weak self] err in
            guard let self else { return }
            self.queue.async {
                guard let current = self.tcpStreams[streamId], current === stream else { return }
                if err != nil {
                    self.sendFrame(.tcpRst(streamId: streamId))
                    self.tcpStreams.removeValue(forKey: streamId)
                    stream.connection.cancel()
                    self.emitStats()
                    return
                }
                stream.localConsumedPending &+= UInt32(data.count)
                if stream.localConsumedPending >= MuxConstants.windowReplenishThreshold {
                    let ack = stream.localConsumedPending
                    stream.localConsumedPending = 0
                    self.sendFrame(.tcpWindow(streamId: streamId, bytesConsumed: ack))
                }
            }
        }))
    }

    private func handleUdpSend(streamId: UInt16, payload: Data) {
        guard let (ep, datagram) = try? EndpointV4.parse(from: payload),
              let nwPort = NWEndpoint.Port(rawValue: ep.port)
        else { return }

        pruneUdpFlows()
        let flow: UdpFlow
        if let existing = udpFlows[streamId], existing.host == ep.hostString && existing.port == ep.port {
            existing.lastUsed = Date()
            flow = existing
        } else {
            udpFlows[streamId]?.connection.cancel()
            let conn = NWConnection(host: NWEndpoint.Host(ep.hostString), port: nwPort, using: .udp)
            let created = UdpFlow(id: streamId, host: ep.hostString, octets: ep.octets, port: ep.port, connection: conn)
            udpFlows[streamId] = created
            conn.start(queue: queue)
            receiveUdpLoop(created)
            flow = created
        }
        flow.connection.send(content: datagram, completion: .contentProcessed({ _ in }))
    }

    private func receiveUdpLoop(_ flow: UdpFlow) {
        flow.connection.receiveMessage { [weak self] data, _, _, error in
            guard let self else { return }
            self.queue.async {
                guard let current = self.udpFlows[flow.id], current === flow else { return }
                if let data, !data.isEmpty, data.count + 7 <= MuxConstants.maxPayloadLen {
                    flow.lastUsed = Date()
                    self.sendFrame(.udpRecv(streamId: flow.id, ipv4Octets: flow.octets, port: flow.port, data: data))
                }
                if error == nil {
                    self.receiveUdpLoop(flow)
                } else {
                    self.udpFlows.removeValue(forKey: flow.id)
                    flow.connection.cancel()
                }
            }
        }
    }

    private func pruneUdpFlows() {
        let cutoff = Date().addingTimeInterval(-60)
        for (id, flow) in udpFlows where flow.lastUsed < cutoff {
            flow.connection.cancel()
            udpFlows.removeValue(forKey: id)
        }
    }

    private func handleDnsQuery(streamId: UInt16, wire: Data) {
        forwardDns(wire: wire, resolver: "1.1.1.1") { [weak self] resp in
            if let resp {
                self?.sendFrame(.dnsResp(streamId: streamId, wire: resp))
                return
            }
            self?.forwardDns(wire: wire, resolver: "8.8.8.8") { fallback in
                if let fallback {
                    self?.sendFrame(.dnsResp(streamId: streamId, wire: fallback))
                }
            }
        }
    }

    private func forwardDns(wire: Data, resolver: String, completion: @escaping (Data?) -> Void) {
        let conn = NWConnection(host: NWEndpoint.Host(resolver), port: 53, using: .udp)
        var finished = false
        let finish: (Data?) -> Void = { data in
            guard !finished else { return }
            finished = true
            conn.cancel()
            completion(data)
        }

        queue.asyncAfter(deadline: .now() + 2.5) {
            finish(nil)
        }
        conn.stateUpdateHandler = { [weak self] state in
            guard let self else { return }
            if case .ready = state {
                conn.send(content: wire, completion: .contentProcessed({ _ in }))
                conn.receiveMessage { data, _, _, _ in
                    self.queue.async {
                        if let data, data.count <= MuxConstants.maxPayloadLen {
                            finish(data)
                        } else {
                            finish(nil)
                        }
                    }
                }
            } else if case .failed = state {
                self.queue.async { finish(nil) }
            }
        }
        conn.start(queue: queue)
    }
}
