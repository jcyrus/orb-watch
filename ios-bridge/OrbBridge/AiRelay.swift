import Foundation
#if canImport(UIKit)
import UIKit
#endif

private struct AiStartConfig: Decodable {
    let mode: String
    var api_key: String
    let feature: String?
    let model: String
    let voice: String?
    let system_prompt: String
    let temperature: Double?
}

/// Terminates Gemini Live WebSocket and Gemini REST turns on iOS while exchanging compressed
/// 4-bit IMA-ADPCM + UTF-8 transcript frames with `orb-watch` over L2CAP CoC.
final class AiRelay {
    private static let geminiLiveWS = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
    private static let geminiRestBase = "https://generativelanguage.googleapis.com/v1beta"
    private static let downAdpcmBlockBytes = 2880 // 60 ms @ 24 kHz mono S16_LE -> 724 B ADPCM
    private static let maxChunkTextBytes = 960

    private let queue = DispatchQueue(label: "dev.orbwatch.ai")
    private let session: URLSession
    private let sendFrame: (MuxFrame) -> Void
    private let log: (String) -> Void

    private var startFragments: [UInt16: Data] = [:]
    private var sessions: [UInt16: SessionState] = [:]
    private var noThinkingModels: Set<String> = []
    #if canImport(UIKit)
    private var bgTaskId: UIBackgroundTaskIdentifier = .invalid
    #endif

    private final class SessionState {
        let id: UInt16
        let cfg: AiStartConfig
        var wsTask: URLSessionWebSocketTask?
        var httpTask: URLSessionDataTask?
        var idleWorkItem: DispatchWorkItem?
        var setupComplete = false
        var activityStarted = false
        var upEnded = false
        var closed = false
        var pendingUpPcm = Data()
        var restPcmBuffer = Data()
        var downPcmRemainder = Data()
        let downEncoder = ImaAdpcmEncoder()

        init(id: UInt16, cfg: AiStartConfig) {
            self.id = id
            self.cfg = cfg
        }
    }

    init(sendFrame: @escaping (MuxFrame) -> Void, log: @escaping (String) -> Void) {
        self.sendFrame = sendFrame
        self.log = log
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 20
        config.waitsForConnectivity = false
        self.session = URLSession(configuration: config)
    }

    func handleIncomingFrame(_ frame: MuxFrame, trusted: Bool = false) {
        queue.async { [weak self] in
            self?.processFrame(frame, trusted: trusted)
        }
    }

    func resetAll() {
        queue.async { [weak self] in
            guard let self else { return }
            self.startFragments.removeAll()
            for (_, s) in self.sessions {
                self.teardownSession(s)
            }
            self.sessions.removeAll()
            self.endBackgroundAssertionIfIdle()
        }
    }

    private func processFrame(_ frame: MuxFrame, trusted: Bool) {
        switch frame.kind {
        case .aiWarm:
            // Touch session so DNS/TCP/TLS stack is warm before PTT audio arrives.
            _ = session.configuration
        case .aiStart:
            guard !frame.payload.isEmpty else { return }
            let idx = frame.payload.startIndex
            let flags = frame.payload[idx]
            let isFinal = (flags & 0x01) != 0
            let jsonSlice = frame.payload.subdata(in: (idx + 1)..<frame.payload.endIndex)
            var acc = startFragments[frame.streamId] ?? Data()
            acc.append(jsonSlice)
            if !isFinal {
                startFragments[frame.streamId] = acc
                return
            }
            startFragments.removeValue(forKey: frame.streamId)
            do {
                var cfg = try JSONDecoder().decode(AiStartConfig.self, from: acc)
                if trusted {
                    let slot = Credential(rawValue: cfg.feature ?? "") ?? (cfg.mode == "rest_text" ? .translate : .shared)
                    cfg.api_key = slot.effective ?? cfg.api_key
                }
                guard !cfg.api_key.isEmpty, !cfg.api_key.hasPrefix("REPLACE_") else {
                    sendFrame(.aiEnd(streamId: frame.streamId, status: 1, error: "Set API key in OrbBridge and pair with passcode"))
                    return
                }
                startSession(streamId: frame.streamId, cfg: cfg)
            } catch {
                log("AI relay invalid AiStart JSON: \(error.localizedDescription)")
                sendFrame(.aiEnd(streamId: frame.streamId, status: 1, error: "Invalid AI config"))
            }
        case .aiAudioUp:
            guard let s = sessions[frame.streamId], !s.closed else { return }
            let pcm = ImaAdpcmDecoder.decodeBlock(frame.payload)
            guard !pcm.isEmpty else { return }
            if s.cfg.mode == "rest_text" {
                s.restPcmBuffer.append(pcm)
            } else {
                if s.setupComplete {
                    sendLivePcmChunk(s, pcm: pcm)
                } else {
                    s.pendingUpPcm.append(pcm)
                }
            }
        case .aiAudioUpEnd:
            guard let s = sessions[frame.streamId], !s.closed else { return }
            s.upEnded = true
            if s.cfg.mode == "rest_text" {
                executeRestTextTurn(s)
            } else if s.setupComplete {
                finishLiveUploadIfReady(s)
            }
        case .aiEnd:
            if let s = sessions.removeValue(forKey: frame.streamId) {
                teardownSession(s)
            }
            startFragments.removeValue(forKey: frame.streamId)
            endBackgroundAssertionIfIdle()
        default:
            break
        }
    }

    private func startSession(streamId: UInt16, cfg: AiStartConfig) {
        if let prev = sessions.removeValue(forKey: streamId) {
            teardownSession(prev)
        }
        let s = SessionState(id: streamId, cfg: cfg)
        sessions[streamId] = s
        beginBackgroundAssertionIfNeeded()

        if cfg.mode == "rest_text" {
            // Audio streams into `restPcmBuffer` until `.aiAudioUpEnd`
            return
        }

        var comps = URLComponents(string: Self.geminiLiveWS)
        comps?.queryItems = [URLQueryItem(name: "key", value: cfg.api_key)]
        guard let url = comps?.url else {
            failSession(s, message: "Invalid Gemini Live URL")
            return
        }

        let ws = session.webSocketTask(with: url)
        s.wsTask = ws
        ws.resume()
        resetIdleWatchdog(s)

        var genConfig: [String: Any] = [
            "responseModalities": ["AUDIO"],
            "speechConfig": [
                "voiceConfig": [
                    "prebuiltVoiceConfig": [
                        "voiceName": cfg.voice ?? "Aoede",
                    ],
                ],
            ],
        ]
        if let temp = cfg.temperature {
            genConfig["temperature"] = temp
        }
        let setupObj: [String: Any] = [
            "setup": [
                "model": cfg.model,
                "generationConfig": genConfig,
                "realtimeInputConfig": [
                    "automaticActivityDetection": ["disabled": true],
                ],
                "outputAudioTranscription": [:] as [String: Any],
                "systemInstruction": [
                    "parts": [["text": cfg.system_prompt]],
                ],
            ],
        ]
        sendJson(ws, object: setupObj) { [weak self, weak s] err in
            guard let self, let s else { return }
            self.queue.async {
                if let err, !s.closed {
                    self.failSession(s, message: err.localizedDescription)
                }
            }
        }
        receiveNextWsMessage(s)
    }

    private func receiveNextWsMessage(_ s: SessionState) {
        guard !s.closed, let ws = s.wsTask else { return }
        ws.receive { [weak self, weak s] result in
            guard let self, let s else { return }
            self.queue.async {
                guard !s.closed, self.sessions[s.id] === s else { return }
                self.resetIdleWatchdog(s)
                switch result {
                case .failure(let err):
                    self.failSession(s, message: err.localizedDescription)
                case .success(let message):
                    let rawData: Data?
                    switch message {
                    case .string(let text):
                        rawData = text.data(using: .utf8)
                    case .data(let data):
                        rawData = data
                    @unknown default:
                        rawData = nil
                    }
                    if let rawData,
                       let json = try? JSONSerialization.jsonObject(with: rawData) as? [String: Any]
                    {
                        self.handleLiveServerJson(s, json: json)
                    }
                    if !s.closed {
                        self.receiveNextWsMessage(s)
                    }
                }
            }
        }
    }

    private func handleLiveServerJson(_ s: SessionState, json: [String: Any]) {
        if let errObj = json["error"] as? [String: Any] {
            let msg = (errObj["message"] as? String) ?? "Gemini Live API error"
            failSession(s, message: String(msg.prefix(60)))
            return
        }

        if json["setupComplete"] != nil {
            s.setupComplete = true
            if !s.pendingUpPcm.isEmpty {
                let buffered = s.pendingUpPcm
                s.pendingUpPcm.removeAll(keepingCapacity: false)
                sendLivePcmChunk(s, pcm: buffered)
            }
            if s.upEnded {
                finishLiveUploadIfReady(s)
            }
            return
        }

        guard let sc = json["serverContent"] as? [String: Any] else { return }

        if let transcription = sc["outputTranscription"] as? [String: Any],
           let text = transcription["text"] as? String,
           !text.isEmpty
        {
            emitTranscriptChunks(streamId: s.id, text: text)
        }

        if let modelTurn = sc["modelTurn"] as? [String: Any],
           let parts = modelTurn["parts"] as? [[String: Any]]
        {
            for part in parts {
                if let inlineData = part["inlineData"] as? [String: Any],
                   let b64 = inlineData["data"] as? String,
                   let pcm = Data(base64Encoded: b64)
                {
                    s.downPcmRemainder.append(pcm)
                    while s.downPcmRemainder.count >= Self.downAdpcmBlockBytes {
                        let chunk = s.downPcmRemainder.prefix(Self.downAdpcmBlockBytes)
                        s.downPcmRemainder.removeFirst(Self.downAdpcmBlockBytes)
                        let adpcm = s.downEncoder.encodeBlock(pcmS16LE: Data(chunk))
                        if !adpcm.isEmpty {
                            sendFrame(.aiAudioDown(streamId: s.id, data: adpcm))
                        }
                    }
                }
            }
        }

        if let done = sc["turnComplete"] as? Bool, done {
            if s.downPcmRemainder.count >= 2 {
                let usable = s.downPcmRemainder.count & ~1
                let tail = s.downPcmRemainder.prefix(usable)
                let adpcm = s.downEncoder.encodeBlock(pcmS16LE: Data(tail))
                if !adpcm.isEmpty {
                    sendFrame(.aiAudioDown(streamId: s.id, data: adpcm))
                }
            }
            s.downPcmRemainder.removeAll(keepingCapacity: false)
            completeSession(s)
        }
    }

    private func sendLivePcmChunk(_ s: SessionState, pcm: Data) {
        guard !s.closed, let ws = s.wsTask, !pcm.isEmpty else { return }
        if !s.activityStarted {
            s.activityStarted = true
            sendJson(ws, object: ["realtimeInput": ["activityStart": [:] as [String: Any]]])
        }
        let payload: [String: Any] = [
            "realtimeInput": [
                "audio": [
                    "mimeType": "audio/pcm;rate=16000",
                    "data": pcm.base64EncodedString(),
                ],
            ],
        ]
        sendJson(ws, object: payload)
    }

    private func finishLiveUploadIfReady(_ s: SessionState) {
        guard !s.closed, let ws = s.wsTask else { return }
        if !s.activityStarted {
            // Avoid Gemini 1007 when user did a quick 0-byte tap
            completeSession(s)
            return
        }
        sendJson(ws, object: ["realtimeInput": ["activityEnd": [:] as [String: Any]]])
    }

    private func executeRestTextTurn(_ s: SessionState) {
        guard !s.closed else { return }
        if s.restPcmBuffer.isEmpty {
            completeSession(s)
            return
        }
        let wav = pcm16kMonoToWav(s.restPcmBuffer)
        s.restPcmBuffer.removeAll(keepingCapacity: false)
        let b64Wav = wav.base64EncodedString()
        let modelPath = normalizeModelResource(s.cfg.model)
        let includeThinking = !noThinkingModels.contains(modelPath)
        postRestTranslate(s, modelPath: modelPath, b64Wav: b64Wav, includeThinking: includeThinking)
    }

    private func postRestTranslate(_ s: SessionState, modelPath: String, b64Wav: String, includeThinking: Bool) {
        guard !s.closed else { return }
        var comps = URLComponents(string: "\(Self.geminiRestBase)/\(modelPath):generateContent")
        comps?.queryItems = [URLQueryItem(name: "key", value: s.cfg.api_key)]
        guard let url = comps?.url else {
            failSession(s, message: "Invalid Gemini REST URL")
            return
        }

        var genCfg: [String: Any] = ["maxOutputTokens": 256]
        if includeThinking {
            genCfg["thinkingConfig"] = ["thinkingBudget": 0]
        }
        if let temp = s.cfg.temperature {
            genCfg["temperature"] = temp
        }
        let bodyObj: [String: Any] = [
            "systemInstruction": ["parts": [["text": s.cfg.system_prompt]]],
            "contents": [[
                "role": "user",
                "parts": [[
                    "inlineData": [
                        "mimeType": "audio/wav",
                        "data": b64Wav,
                    ],
                ]],
            ]],
            "generationConfig": genCfg,
        ]
        guard let bodyData = try? JSONSerialization.data(withJSONObject: bodyObj) else {
            failSession(s, message: "REST JSON encode error")
            return
        }

        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = bodyData

        let task = session.dataTask(with: req) { [weak self, weak s] data, resp, err in
            guard let self, let s else { return }
            self.queue.async {
                guard !s.closed, self.sessions[s.id] === s else { return }
                if let err {
                    self.failSession(s, message: err.localizedDescription)
                    return
                }
                let statusCode = (resp as? HTTPURLResponse)?.statusCode ?? 0
                let rawText = data.flatMap { String(data: $0, encoding: .utf8) } ?? ""
                if statusCode == 400 && includeThinking && rawText.lowercased().contains("thinking") {
                    self.noThinkingModels.insert(modelPath)
                    self.postRestTranslate(s, modelPath: modelPath, b64Wav: b64Wav, includeThinking: false)
                    return
                }
                guard (200..<300).contains(statusCode) else {
                    let msg = self.shortRestError(rawText, statusCode: statusCode)
                    self.failSession(s, message: msg)
                    return
                }
                if let data,
                   let v = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
                {
                    let translated = self.extractRestText(v)
                    if !translated.isEmpty {
                        self.emitTranscriptChunks(streamId: s.id, text: translated)
                    }
                }
                self.completeSession(s)
            }
        }
        s.httpTask = task
        task.resume()
    }

    private func emitTranscriptChunks(streamId: UInt16, text: String) {
        var idx = text.startIndex
        while idx < text.endIndex {
            var end = text.endIndex
            while text[idx..<end].utf8.count > Self.maxChunkTextBytes && end > idx {
                end = text.index(before: end)
            }
            if end == idx { break }
            let slice = String(text[idx..<end])
            sendFrame(.aiTranscript(streamId: streamId, text: slice))
            idx = end
        }
    }

    private func sendJson(_ ws: URLSessionWebSocketTask, object: [String: Any], completion: ((Error?) -> Void)? = nil) {
        guard let data = try? JSONSerialization.data(withJSONObject: object),
              let text = String(data: data, encoding: .utf8)
        else {
            completion?(nil)
            return
        }
        ws.send(.string(text)) { err in
            completion?(err)
        }
    }

    private func resetIdleWatchdog(_ s: SessionState) {
        s.idleWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self, weak s] in
            guard let self, let s, !s.closed, self.sessions[s.id] === s else { return }
            self.failSession(s, message: "Gemini Live timed out after 20s")
        }
        s.idleWorkItem = work
        queue.asyncAfter(deadline: .now() + 20.0, execute: work)
    }

    private func completeSession(_ s: SessionState) {
        guard !s.closed else { return }
        sessions.removeValue(forKey: s.id)
        teardownSession(s)
        sendFrame(.aiEnd(streamId: s.id, status: 0))
        endBackgroundAssertionIfIdle()
    }

    private func failSession(_ s: SessionState, message: String) {
        guard !s.closed else { return }
        let safe = message.replacingOccurrences(of: s.cfg.api_key, with: "[redacted]")
        log("AI session \(s.id) failed")
        sessions.removeValue(forKey: s.id)
        teardownSession(s)
        sendFrame(.aiEnd(streamId: s.id, status: 1, error: safe))
        endBackgroundAssertionIfIdle()
    }

    private func beginBackgroundAssertionIfNeeded() {
        #if canImport(UIKit)
        DispatchQueue.main.async { [weak self] in
            guard let self, self.bgTaskId == .invalid else { return }
            self.bgTaskId = UIApplication.shared.beginBackgroundTask(withName: "OrbBridge.AiTurn") { [weak self] in
                self?.endBackgroundAssertion()
            }
        }
        #endif
    }

    private func endBackgroundAssertionIfIdle() {
        guard sessions.isEmpty else { return }
        endBackgroundAssertion()
    }

    private func endBackgroundAssertion() {
        #if canImport(UIKit)
        DispatchQueue.main.async { [weak self] in
            guard let self, self.bgTaskId != .invalid else { return }
            let id = self.bgTaskId
            self.bgTaskId = .invalid
            UIApplication.shared.endBackgroundTask(id)
        }
        #endif
    }

    private func teardownSession(_ s: SessionState) {
        s.closed = true
        s.idleWorkItem?.cancel()
        s.idleWorkItem = nil
        s.wsTask?.cancel(with: .normalClosure, reason: nil)
        s.wsTask = nil
        s.httpTask?.cancel()
        s.httpTask = nil
    }

    private func normalizeModelResource(_ model: String) -> String {
        let trimmed = model.trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        return trimmed.hasPrefix("models/") ? trimmed : "models/\(trimmed)"
    }

    private func extractRestText(_ v: [String: Any]) -> String {
        guard let candidates = v["candidates"] as? [[String: Any]],
              let first = candidates.first,
              let content = first["content"] as? [String: Any],
              let parts = content["parts"] as? [[String: Any]]
        else { return "" }
        let joined = parts.compactMap { $0["text"] as? String }.joined()
        return joined.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func shortRestError(_ raw: String, statusCode: Int) -> String {
        if let data = raw.data(using: .utf8),
           let v = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let err = v["error"] as? [String: Any],
           let msg = err["message"] as? String
        {
            return "Gemini REST \(statusCode): \(String(msg.prefix(60)))"
        }
        return "Gemini REST \(statusCode)"
    }
}
