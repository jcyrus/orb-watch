import CoreBluetooth
import Foundation

public enum BridgeStatus: Equatable {
    case bluetoothOff(String)
    case notPaired
    case scanning
    case waitingForWatch
    case connectedWakingL2CAP
    case connectedL2CAPReady

    var label: String {
        switch self {
        case .bluetoothOff(let msg): return msg
        case .notPaired: return "Not Paired"
        case .scanning: return "Scanning for orb-watch..."
        case .waitingForWatch: return "Waiting for Watch"
        case .connectedWakingL2CAP: return "Connected · Opening L2CAP"
        case .connectedL2CAPReady: return "Connected · L2CAP Ready"
        }
    }

    var isOnline: Bool {
        self == .connectedL2CAPReady
    }
}

public struct DiscoveredWatch: Identifiable, Equatable {
    public let id: UUID
    public let name: String
    public let rssi: Int
}

final class BLECentralBridge: NSObject, ObservableObject {
    let companion = Companion()
    private var verified = false
    private var readEncryptedPSM = false
    @Published var status: BridgeStatus = .notPaired
    @Published var stats: MuxStats = MuxStats()
    @Published var pairedWatchName: String?
    @Published var discovered: [DiscoveredWatch] = []
    @Published var logs: [String] = []
    @Published var isScanning = false

    private let pairedIdKey = "dev.orbwatch.bridge.pairedPeripheralUUID"
    private let pairedNameKey = "dev.orbwatch.bridge.pairedPeripheralName"
    private let serviceUUID = CBUUID(string: MuxConstants.serviceUUIDString)
    private let psmCharUUID = CBUUID(string: MuxConstants.psmCharUUIDString)
    private let wakeCharUUID = CBUUID(string: MuxConstants.controlWakeCharUUIDString)
    private let timeSyncCharUUID = CBUUID(string: MuxConstants.timeSyncCharUUIDString)

    private let bleQueue = DispatchQueue(label: "dev.orbwatch.ble")
    private var centralManager: CBCentralManager!
    private var targetPeripheral: CBPeripheral?
    private var discoveredPeripherals: [UUID: CBPeripheral] = [:]

    private var psmChar: CBCharacteristic?
    private var wakeChar: CBCharacteristic?
    private var timeSyncChar: CBCharacteristic?
    private var psm: UInt16 = MuxConstants.defaultSpsm

    private var l2capChannel: CBL2CAPChannel?
    private var streamPump: L2CAPStreamPump?
    private let decoder = MuxFrameDecoder()
    private var router: MuxRouter!
    private var aiRelay: AiRelay!
    private var pingTimer: DispatchSourceTimer?
    private var pingSeq: UInt64 = 0
    private var l2capRetryCount = 0
    private var reconnectScanWorkItem: DispatchWorkItem?
    private var isFallbackScanning = false

    override init() {
        super.init()
        pairedWatchName = UserDefaults.standard.string(forKey: pairedNameKey)
        companion.select(UserDefaults.standard.string(forKey: pairedIdKey) ?? "")
        companion.transmit = { [weak self] frames, id in
            self?.bleQueue.async { [weak self] in
                guard let self, self.verified, self.targetPeripheral?.identifier.uuidString == id,
                      let pump = self.streamPump else { return }
                for frame in frames {
                    if let encoded = try? frame.encode() {
                        pump.enqueueWrite(encoded, highPriority: false)
                        self.router.noteTxBytes(encoded.count)
                    }
                }
            }
        }
        router = MuxRouter(
            sendFrame: { [weak self] frame in
                self?.sendMuxFrame(frame, highPriority: false)
            },
            onStats: { [weak self] newStats in
                DispatchQueue.main.async {
                    self?.stats = newStats
                }
            },
            log: { [weak self] msg in
                self?.appendLog(msg)
            }
        )
        aiRelay = AiRelay(
            sendFrame: { [weak self] frame in
                self?.sendMuxFrame(frame, highPriority: true)
            },
            log: { [weak self] msg in
                self?.appendLog(msg)
            }
        )
        centralManager = CBCentralManager(
            delegate: self,
            queue: bleQueue,
            options: [
                CBCentralManagerOptionRestoreIdentifierKey: "dev.orbwatch.bridge.central",
                CBCentralManagerOptionShowPowerAlertKey: true,
            ]
        )
    }

    func startScan() {
        bleQueue.async { [weak self] in
            guard let self else { return }
            guard self.centralManager.state == .poweredOn else {
                self.appendLog("Bluetooth not powered on yet")
                return
            }
            self.discoveredPeripherals.removeAll()
            DispatchQueue.main.async {
                self.discovered.removeAll()
                self.isScanning = true
                self.status = .scanning
            }
            self.centralManager.scanForPeripherals(
                withServices: [self.serviceUUID],
                options: [CBCentralManagerScanOptionAllowDuplicatesKey: false]
            )
            self.appendLog("Scanning for service \(self.serviceUUID.uuidString)")
        }
    }

    func stopScan() {
        bleQueue.async { [weak self] in
            guard let self else { return }
            self.cancelReconnectFallback()
            self.centralManager.stopScan()
            DispatchQueue.main.async {
                self.isScanning = false
                if self.targetPeripheral == nil {
                    self.status = .notPaired
                }
            }
        }
    }

    func pair(watchId: UUID) {
        bleQueue.async { [weak self] in
            guard let self, let peripheral = self.discoveredPeripherals[watchId] else { return }
            self.cancelReconnectFallback()
            self.centralManager.stopScan()
            DispatchQueue.main.async { self.isScanning = false }
            let name = peripheral.name ?? "orb-watch"
            UserDefaults.standard.set(watchId.uuidString, forKey: self.pairedIdKey)
            UserDefaults.standard.set(name, forKey: self.pairedNameKey)
            DispatchQueue.main.async {
                self.pairedWatchName = name
                self.companion.select(watchId.uuidString)
            }
            self.connectPeripheral(peripheral)
        }
    }

    func reconnect() {
        bleQueue.async { [weak self] in
            guard let self else { return }
            guard self.centralManager.state == .poweredOn else {
                self.appendLog("Bluetooth not powered on yet")
                return
            }
            self.cancelReconnectFallback()
            if let p = self.targetPeripheral {
                if p.state == .connected {
                    self.closeL2CAP()
                    self.l2capRetryCount = 0
                    self.appendLog("Re-discovering GATT services on connected watch")
                    DispatchQueue.main.async { self.status = .connectedWakingL2CAP }
                    p.delegate = self
                    p.discoverServices([self.serviceUUID])
                } else {
                    self.appendLog("Resetting pending BLE connect -> \(p.name ?? p.identifier.uuidString)")
                    self.centralManager.cancelPeripheralConnection(p)
                    self.connectPeripheral(p)
                    self.startReconnectScanFallback()
                }
            } else {
                self.restorePairedOrWait()
                if self.targetPeripheral?.state != .connected,
                          UserDefaults.standard.string(forKey: self.pairedIdKey) != nil
                {
                    self.startReconnectScanFallback()
                }
            }
        }
    }

    func forgetWatch() {
        bleQueue.async { [weak self] in
            guard let self else { return }
            self.cancelReconnectFallback()
            self.centralManager.stopScan()
            self.closeL2CAP()
            if let p = self.targetPeripheral {
                self.centralManager.cancelPeripheralConnection(p)
            }
            self.targetPeripheral = nil
            UserDefaults.standard.removeObject(forKey: self.pairedIdKey)
            UserDefaults.standard.removeObject(forKey: self.pairedNameKey)
            DispatchQueue.main.async {
                self.pairedWatchName = nil
                self.companion.select("")
                self.status = .notPaired
                self.isScanning = false
            }
            self.appendLog("Forgot paired watch")
        }
    }

    private func cancelReconnectFallback() {
        reconnectScanWorkItem?.cancel()
        reconnectScanWorkItem = nil
        if isFallbackScanning {
            isFallbackScanning = false
            centralManager.stopScan()
            DispatchQueue.main.async { self.isScanning = false }
        }
    }

    private func startReconnectScanFallback() {
        reconnectScanWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            guard self.centralManager.state == .poweredOn,
                  self.targetPeripheral?.state != .connected
            else { return }
            self.isFallbackScanning = true
            self.appendLog("Fallback scan for orb-watch...")
            DispatchQueue.main.async { self.isScanning = true }
            self.centralManager.scanForPeripherals(
                withServices: [self.serviceUUID],
                options: [CBCentralManagerScanOptionAllowDuplicatesKey: false]
            )
            self.bleQueue.asyncAfter(deadline: .now() + 6.0) { [weak self] in
                guard let self, self.isFallbackScanning else { return }
                self.isFallbackScanning = false
                self.centralManager.stopScan()
                DispatchQueue.main.async { self.isScanning = false }
                self.appendLog("Fallback scan finished (still waiting)")
            }
        }
        reconnectScanWorkItem = work
        bleQueue.asyncAfter(deadline: .now() + 4.0, execute: work)
    }

    private func restorePairedOrWait() {
        guard centralManager.state == .poweredOn else { return }
        if let p = targetPeripheral {
            if p.state == .connected {
                p.delegate = self
                p.discoverServices([serviceUUID])
            } else {
                connectPeripheral(p)
            }
            return
        }
        if let connected = centralManager.retrieveConnectedPeripherals(withServices: [serviceUUID]).first(where: {
            $0.identifier.uuidString == UserDefaults.standard.string(forKey: pairedIdKey)
        }) {
            connectPeripheral(connected)
            return
        }
        guard let saved = UserDefaults.standard.string(forKey: pairedIdKey),
              let uuid = UUID(uuidString: saved),
              let restored = centralManager.retrievePeripherals(withIdentifiers: [uuid]).first
        else {
            DispatchQueue.main.async { self.status = .notPaired }
            return
        }
        connectPeripheral(restored)
    }

    private func connectPeripheral(_ peripheral: CBPeripheral) {
        targetPeripheral = peripheral
        peripheral.delegate = self
        DispatchQueue.main.async { self.status = .waitingForWatch }
        appendLog("Pending connect -> \(peripheral.name ?? peripheral.identifier.uuidString)")
        centralManager.connect(
            peripheral,
            options: [
                CBConnectPeripheralOptionNotifyOnConnectionKey: true,
                CBConnectPeripheralOptionNotifyOnDisconnectionKey: false,
            ]
        )
    }

    private func sendMuxFrame(_ frame: MuxFrame, highPriority: Bool = false) {
        do {
            let encoded = try frame.encode()
            bleQueue.async { [weak self] in
                guard let self else { return }
                if let pump = self.streamPump {
                    pump.enqueueWrite(encoded, highPriority: highPriority)
                    self.router.noteTxBytes(encoded.count)
                } else {
                    self.appendLog("L2CAP closed; cannot send \(frame.kind)")
                }
            }
        } catch {
            appendLog("Encode mux frame error: \(error)")
        }
    }

    private func openL2CAPIfReady() {
        guard let peripheral = targetPeripheral,
              peripheral.state == .connected,
              l2capChannel == nil
        else { return }
        DispatchQueue.main.async { self.status = .connectedWakingL2CAP }
        appendLog("Opening L2CAP CoC SPSM 0x\(String(psm, radix: 16))")
        peripheral.openL2CAPChannel(CBL2CAPPSM(psm))
    }

    private func closeL2CAP() {
        verified = false
        DispatchQueue.main.async { self.companion.disconnect() }
        pingTimer?.cancel()
        pingTimer = nil
        streamPump?.stop()
        streamPump = nil
        l2capChannel = nil
        decoder.reset()
        router.shouldPauseDownlink = nil
        router.resetAll()
        aiRelay.resetAll()
    }

    private func startKeepaliveTimer() {
        pingTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: bleQueue)
        timer.schedule(deadline: .now(), repeating: 20)
        timer.setEventHandler { [weak self] in
            guard let self, self.streamPump != nil else { return }
            self.pingSeq &+= 1
            var ping = MuxFrame.ping(seq: self.pingSeq, batteryPct: 0)
            ping.payload.append(contentsOf: "ORB1".utf8)
            self.sendMuxFrame(ping)
        }
        timer.resume()
        pingTimer = timer
    }

    private func writeTimeSync(to peripheral: CBPeripheral, char: CBCharacteristic) {
        let nowMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
        let tzOffset = Int32(TimeZone.current.secondsFromGMT())
        var data = Data(capacity: 12)
        var msLE = nowMs.littleEndian
        var tzLE = tzOffset.littleEndian
        withUnsafeBytes(of: &msLE) { data.append(contentsOf: $0) }
        withUnsafeBytes(of: &tzLE) { data.append(contentsOf: $0) }
        peripheral.writeValue(data, for: char, type: .withResponse)
        appendLog("Synced wall clock to watch")
    }

    private func appendLog(_ line: String) {
        let formatter = DateFormatter()
        formatter.dateFormat = "HH:mm:ss"
        let stamped = "[\(formatter.string(from: Date()))] \(line)"
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.logs.append(stamped)
            if self.logs.count > 200 {
                self.logs.removeFirst(self.logs.count - 200)
            }
        }
    }
}

extension BLECentralBridge: CBCentralManagerDelegate {
    func centralManager(_ central: CBCentralManager, willRestoreState dict: [String: Any]) {
        appendLog("Restored CBCentralManager state in background")
        if let peripherals = dict[CBCentralManagerRestoredStatePeripheralsKey] as? [CBPeripheral],
           let first = peripherals.first(where: {
               $0.identifier.uuidString == UserDefaults.standard.string(forKey: pairedIdKey)
           })
        {
            targetPeripheral = first
            first.delegate = self
        }
    }

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch central.state {
        case .poweredOn:
            appendLog("Bluetooth powered on")
            restorePairedOrWait()
        case .poweredOff:
            closeL2CAP()
            DispatchQueue.main.async { self.status = .bluetoothOff("Bluetooth is Off") }
        case .unauthorized:
            DispatchQueue.main.async { self.status = .bluetoothOff("Bluetooth Permission Denied") }
        case .unsupported:
            DispatchQueue.main.async { self.status = .bluetoothOff("BLE Unsupported") }
        default:
            DispatchQueue.main.async { self.status = .bluetoothOff("Bluetooth Unavailable") }
        }
    }

    func centralManager(
        _ central: CBCentralManager,
        didDiscover peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi RSSI: NSNumber
    ) {
        let name = (advertisementData[CBAdvertisementDataLocalNameKey] as? String)
            ?? peripheral.name
            ?? "orb-watch"
        discoveredPeripherals[peripheral.identifier] = peripheral
        let item = DiscoveredWatch(id: peripheral.identifier, name: name, rssi: RSSI.intValue)
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if let idx = self.discovered.firstIndex(where: { $0.id == item.id }) {
                self.discovered[idx] = item
            } else {
                self.discovered.append(item)
            }
        }
        if isFallbackScanning {
            let savedId = UserDefaults.standard.string(forKey: pairedIdKey)
            if peripheral.identifier.uuidString == savedId {
                cancelReconnectFallback()
                UserDefaults.standard.set(peripheral.identifier.uuidString, forKey: pairedIdKey)
                appendLog("Fallback scan matched \(name)")
                connectPeripheral(peripheral)
            }
        }
    }

    func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        guard peripheral === targetPeripheral else { return }
        cancelReconnectFallback()
        l2capRetryCount = 0
        appendLog("Connected to \(peripheral.name ?? "orb-watch")")
        DispatchQueue.main.async { self.status = .connectedWakingL2CAP }
        readEncryptedPSM = false
        psmChar = nil
        wakeChar = nil
        timeSyncChar = nil
        peripheral.discoverServices([serviceUUID])
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        guard peripheral === targetPeripheral else { return }
        appendLog("Connect failed: \(error?.localizedDescription ?? "unknown")")
        closeL2CAP()
        if UserDefaults.standard.string(forKey: pairedIdKey) != nil {
            connectPeripheral(peripheral)
        }
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        guard peripheral === targetPeripheral else { return }
        appendLog("Disconnected: \(error?.localizedDescription ?? "clean")")
        closeL2CAP()
        if UserDefaults.standard.string(forKey: pairedIdKey) != nil {
            connectPeripheral(peripheral)
        } else {
            DispatchQueue.main.async { self.status = .notPaired }
        }
    }
}

extension BLECentralBridge: CBPeripheralDelegate {
    func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        if let error {
            appendLog("Discover services error: \(error.localizedDescription)")
            return
        }
        guard let svc = peripheral.services?.first(where: { $0.uuid == serviceUUID }) else {
            appendLog("Orb tether GATT service missing")
            return
        }
        peripheral.discoverCharacteristics([psmCharUUID, wakeCharUUID, timeSyncCharUUID], for: svc)
    }

    func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        if let error {
            appendLog("Discover chars error: \(error.localizedDescription)")
            return
        }
        for c in service.characteristics ?? [] {
            switch c.uuid {
            case psmCharUUID:
                psmChar = c
                peripheral.readValue(for: c)
            case wakeCharUUID:
                wakeChar = c
                peripheral.setNotifyValue(true, for: c)
            case timeSyncCharUUID:
                timeSyncChar = c
                writeTimeSync(to: peripheral, char: c)
            default:
                break
            }
        }
        if psmChar == nil {
            openL2CAPIfReady()
        }
    }

    func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        guard peripheral === targetPeripheral else { return }
        if let error {
            appendLog("Char update error (\(characteristic.uuid)): \(error.localizedDescription)")
            if characteristic.uuid == psmCharUUID {
                psm = MuxConstants.defaultSpsm
                bleQueue.asyncAfter(deadline: .now() + 1.0) { [weak self] in
                    self?.openL2CAPIfReady()
                }
            }
            return
        }
        guard let value = characteristic.value else { return }
        if characteristic.uuid == psmCharUUID, value.count >= 2 {
            readEncryptedPSM = true
            psm = UInt16(value[0]) | (UInt16(value[1]) << 8)
            appendLog("Read L2CAP SPSM = 0x\(String(psm, radix: 16))")
            openL2CAPIfReady()
        } else if characteristic.uuid == wakeCharUUID, value.first == 0x01 {
            appendLog("Received GATT WAKE from watch")
            openL2CAPIfReady()
        }
    }

    func peripheral(_ peripheral: CBPeripheral, didOpen channel: CBL2CAPChannel?, error: Error?) {
        if let error {
            appendLog("openL2CAPChannel failed: \(error.localizedDescription)")
            if peripheral.state == .connected {
                if l2capRetryCount < 3 {
                    l2capRetryCount += 1
                    appendLog("Retrying L2CAP open (\(l2capRetryCount)/3)...")
                    bleQueue.asyncAfter(deadline: .now() + 1.5) { [weak self] in
                        self?.openL2CAPIfReady()
                    }
                } else {
                    appendLog("L2CAP open failed 3x; cycling BLE connection")
                    l2capRetryCount = 0
                    centralManager.cancelPeripheralConnection(peripheral)
                }
            }
            return
        }
        guard let channel, peripheral === targetPeripheral,
              peripheral.identifier.uuidString == UserDefaults.standard.string(forKey: pairedIdKey) else { return }
        l2capRetryCount = 0
        l2capChannel = channel
        decoder.reset()
        let pump = L2CAPStreamPump(
            channel: channel,
            onBytes: { [weak self] data in
                guard let self else { return }
                self.bleQueue.async { [self] in
                    guard self.l2capChannel === channel else { return }
                    self.router.noteRxBytes(data.count)
                    do {
                        let frames = try self.decoder.push(data)
                        for frame in frames {
                            if frame.kind == .pong {
                                let id = peripheral.identifier.uuidString
                                self.verified = self.readEncryptedPSM && frame.payload.count >= 12
                                    && frame.payload[9] == 1 && frame.payload[11] == 1
                                let verified = self.verified
                                DispatchQueue.main.async { self.companion.receivePong(frame.payload, id: id, verified: verified) }
                            }
                            if frame.kind == .settingsReply && self.verified {
                                DispatchQueue.main.async { self.companion.receive(frame) }
                            } else if frame.kind.isAi {
                                self.aiRelay.handleIncomingFrame(frame, trusted: self.verified)
                            } else {
                                self.router.handleIncomingFrame(frame)
                            }
                        }
                    } catch {
                        self.appendLog("Mux decode error: \(error)")
                    }
                }
            },
            onWriteDrain: { [weak self] in
                self?.router.resumeBlockedTcpReceives()
            },
            onClosed: { [weak self] reason in
                guard let self else { return }
                self.bleQueue.async { [self] in
                    guard self.l2capChannel === channel else { return }
                    self.appendLog("L2CAP stream closed: \(reason)")
                    self.closeL2CAP()
                    if self.targetPeripheral?.state == .connected {
                        DispatchQueue.main.async { self.status = .connectedWakingL2CAP }
                        self.appendLog("Scheduling L2CAP reopen...")
                        self.bleQueue.asyncAfter(deadline: .now() + 1.0) { [weak self] in
                            self?.openL2CAPIfReady()
                        }
                    }
                }
            }
        )
        streamPump = pump
        router.shouldPauseDownlink = { [weak pump] in
            (pump?.normalQueuedBytes ?? 0) > 32_768
        }
        pump.start()
        startKeepaliveTimer()
        DispatchQueue.main.async { self.status = .connectedL2CAPReady }
        appendLog("L2CAP CoC stream ready (PSM 0x\(String(channel.psm, radix: 16)))")
    }
}

/// Dedicated background `Thread` + `RunLoop` pumping `CBL2CAPChannel` Input/Output streams.
private final class L2CAPStreamPump: NSObject, StreamDelegate {
    private let channel: CBL2CAPChannel
    private let onBytes: (Data) -> Void
    private let onWriteDrain: () -> Void
    private let onClosed: (String) -> Void

    private var thread: Thread?
    private var runLoop: RunLoop?
    private var stopped = false
    private let writeLock = NSLock()
    private var priorityBuffer = Data()
    private var priorityOffset = 0
    private var normalBuffer = Data()
    private var normalOffset = 0
    private var wasBackpressured = false

    var normalQueuedBytes: Int {
        writeLock.lock()
        let remaining = normalBuffer.count - normalOffset
        writeLock.unlock()
        return remaining
    }

    init(
        channel: CBL2CAPChannel,
        onBytes: @escaping (Data) -> Void,
        onWriteDrain: @escaping () -> Void,
        onClosed: @escaping (String) -> Void
    ) {
        self.channel = channel
        self.onBytes = onBytes
        self.onWriteDrain = onWriteDrain
        self.onClosed = onClosed
    }

    func start() {
        let t = Thread { [weak self] in
            self?.run()
        }
        t.name = "dev.orbwatch.l2cap"
        t.qualityOfService = .userInitiated
        thread = t
        t.start()
    }

    func stop() {
        stopped = true
        if let rl = runLoop {
            CFRunLoopPerformBlock(rl.getCFRunLoop(), CFRunLoopMode.defaultMode.rawValue) { [weak self] in
                guard let self else { return }
                self.channel.inputStream.close()
                self.channel.outputStream.close()
                CFRunLoopStop(CFRunLoopGetCurrent())
            }
            CFRunLoopWakeUp(rl.getCFRunLoop())
        }
    }

    func enqueueWrite(_ data: Data, highPriority: Bool = false) {
        writeLock.lock()
        if highPriority {
            priorityBuffer.append(data)
        } else {
            normalBuffer.append(data)
            if (normalBuffer.count - normalOffset) > 32_768 {
                wasBackpressured = true
            }
        }
        writeLock.unlock()

        if let rl = runLoop {
            CFRunLoopPerformBlock(rl.getCFRunLoop(), CFRunLoopMode.defaultMode.rawValue) { [weak self] in
                self?.flushWrites()
            }
            CFRunLoopWakeUp(rl.getCFRunLoop())
        }
    }

    private func run() {
        let rl = RunLoop.current
        runLoop = rl
        channel.inputStream.delegate = self
        channel.outputStream.delegate = self
        channel.inputStream.schedule(in: rl, forMode: .default)
        channel.outputStream.schedule(in: rl, forMode: .default)
        channel.inputStream.open()
        channel.outputStream.open()

        while !stopped && rl.run(mode: .default, before: .distantFuture) {}
        channel.inputStream.remove(from: rl, forMode: .default)
        channel.outputStream.remove(from: rl, forMode: .default)
    }

    func stream(_ aStream: Stream, handle eventCode: Stream.Event) {
        switch eventCode {
        case .hasBytesAvailable:
            var buf = [UInt8](repeating: 0, count: 2048)
            while channel.inputStream.hasBytesAvailable {
                let n = channel.inputStream.read(&buf, maxLength: buf.count)
                if n > 0 {
                    onBytes(Data(buf[0..<n]))
                } else {
                    break
                }
            }
        case .hasSpaceAvailable:
            flushWrites()
        case .endEncountered:
            if !stopped {
                stopped = true
                onClosed("EOF")
            }
        case .errorOccurred:
            if !stopped {
                stopped = true
                onClosed(aStream.streamError?.localizedDescription ?? "stream error")
            }
        default:
            break
        }
    }

    private func writeNextChunk(from buffer: inout Data, offset: inout Int) -> Bool {
        let remaining = buffer.count - offset
        guard remaining > 0 else { return false }
        let maxLen = min(remaining, 980)
        let written = buffer.withUnsafeBytes { raw -> Int in
            guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return 0 }
            return channel.outputStream.write(base.advanced(by: offset), maxLength: maxLen)
        }
        if written > 0 {
            offset += written
            if offset >= buffer.count {
                buffer.removeAll(keepingCapacity: true)
                offset = 0
            } else if offset >= 16_384 {
                buffer.removeFirst(offset)
                offset = 0
            }
            return true
        }
        return false
    }

    private func flushWrites() {
        guard channel.outputStream.hasSpaceAvailable else { return }
        var shouldNotifyDrain = false
        writeLock.lock()
        while channel.outputStream.hasSpaceAvailable {
            if priorityOffset < priorityBuffer.count {
                if !writeNextChunk(from: &priorityBuffer, offset: &priorityOffset) { break }
            } else if normalOffset < normalBuffer.count {
                if !writeNextChunk(from: &normalBuffer, offset: &normalOffset) { break }
            } else {
                break
            }
        }
        if wasBackpressured && (normalBuffer.count - normalOffset) < 16_384 {
            wasBackpressured = false
            shouldNotifyDrain = true
        }
        writeLock.unlock()

        if shouldNotifyDrain {
            onWriteDrain()
        }
    }
}
