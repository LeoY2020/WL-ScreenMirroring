import Foundation

enum SessionError: Error, CustomStringConvertible {
    case timeout(String)
    case refused(String)
    case protocolViolation(String)
    case crypto(String)

    var description: String {
        switch self {
        case .timeout(let message): return message
        case .refused(let message): return message
        case .protocolViolation(let message): return message
        case .crypto(let message): return message
        }
    }
}

struct HandshakeConfig {
    var role: Role
    var capabilities: Capabilities
    var deviceName: String
    var preferredTransport: TransportMode
    var timeout: TimeInterval
    /// 之前配对过的对端，无需再次询问用户。
    var trustedPeerIds: [[UInt8]]

    static func sender(
        deviceName: String,
        capabilities: Capabilities,
        transport: TransportMode,
        timeout: TimeInterval = 3
    ) -> HandshakeConfig {
        HandshakeConfig(
            role: .sender,
            capabilities: capabilities,
            deviceName: deviceName,
            preferredTransport: transport,
            timeout: timeout,
            trustedPeerIds: []
        )
    }

    static func receiver(
        deviceName: String,
        capabilities: Capabilities,
        transport: TransportMode = .auto,
        timeout: TimeInterval = 15,
        trustedPeerIds: [[UInt8]] = []
    ) -> HandshakeConfig {
        HandshakeConfig(
            role: .receiver,
            capabilities: capabilities,
            deviceName: deviceName,
            preferredTransport: transport,
            timeout: timeout,
            trustedPeerIds: trustedPeerIds
        )
    }
}

struct PeerInfo {
    var name: String
    var peerId: [UInt8]
    var capabilities: Capabilities
    var endpoint: Endpoint
    /// 六位配对码，两端需一致。
    var sas: String
    var transport: TransportMode
}

struct HandshakeResult {
    var io: PacketIO
    var keys: TrafficKeys
    var peer: PeerInfo
    var sessionId: UInt32
}

/// 握手状态机，时序与 Rust `wl-net/handshake.rs` 完全一致。
enum Handshake {
    static func perform(
        io: PacketIO,
        identity: Identity,
        config: HandshakeConfig,
        initialPeer: Endpoint,
        confirm: (PeerInfo) -> Bool
    ) throws -> HandshakeResult {
        switch config.role {
        case .sender:
            return try runSender(io: io, identity: identity, config: config, initialPeer: initialPeer)
        case .receiver:
            return try runReceiver(io: io, identity: identity, config: config, confirm: confirm)
        }
    }

    private static func runSender(
        io: PacketIO,
        identity: Identity,
        config: HandshakeConfig,
        initialPeer: Endpoint
    ) throws -> HandshakeResult {
        io.setPeer(initialPeer)
        let salt = randomBytes(4)
        let hello = Hello(
            minVersion: wlProtocolVersion,
            maxVersion: wlProtocolVersion,
            role: Role.sender.rawValue,
            publicKey: identity.publicKeyBytes,
            salt: salt,
            peerId: identity.peerId,
            caps: config.capabilities.rawValue,
            deviceName: config.deviceName,
            preferredTransport: config.preferredTransport.rawValue
        )
        let helloBytes = hello.encode()
        let helloHeader = PacketHeader(type: .hello, seq: io.nextSeq(), tsMs: io.nowMs)

        let deadline = Date().addingTimeInterval(config.timeout)
        var lastHello = Date.distantPast
        var ackResult: (ack: HelloAck, bytes: [UInt8])?

        while Date() < deadline, ackResult == nil {
            if Date().timeIntervalSince(lastHello) >= 0.25 {
                try? io.sendRaw(header: helloHeader, payload: helloBytes)
                lastHello = Date()
            }
            while let packet = io.recv() {
                guard let type = packet.header.packetType else { continue }
                if type == .helloAck {
                    let ack = try HelloAck.decode(packet.payload)
                    io.setPeer(packet.from)
                    ackResult = (ack, packet.payload)
                    break
                }
                if type == .refuse {
                    throw SessionError.refused("对方拒绝连接：\(String(decoding: packet.payload, as: UTF8.self))")
                }
            }
            usleep(2_000)
        }

        guard let (ack, ackBytes) = ackResult else {
            throw SessionError.timeout("等待显示端响应超时")
        }
        guard ack.version == wlProtocolVersion else {
            throw SessionError.protocolViolation("协议版本不一致：对端 \(ack.version).x")
        }

        let transcript = transcriptHash([helloBytes, ackBytes])
        let keys = try TrafficKeys.derive(
            identity: identity,
            peerPublic: ack.publicKey,
            transcript: transcript,
            initiator: true,
            localSalt: salt,
            peerSalt: ack.salt
        )
        let peer = PeerInfo(
            name: ack.deviceName,
            peerId: ack.peerId,
            capabilities: Capabilities(rawValue: ack.caps),
            endpoint: io.peer ?? initialPeer,
            sas: keys.sas,
            transport: TransportMode(rawValue: ack.transport) ?? .auto
        )

        let tag = confirmTag(confirmKey: keys.confirmKey, transcript: transcript)
        var confirmHeader = PacketHeader(type: .confirm, seq: io.nextSeq(), tsMs: io.nowMs)
        confirmHeader.aux = 1

        let confirmDeadline = Date().addingTimeInterval(config.timeout)
        var authenticated = false
        var lastConfirm = Date.distantPast

        while Date() < confirmDeadline {
            if !authenticated, Date().timeIntervalSince(lastConfirm) >= 0.25 {
                try? io.sendRaw(header: confirmHeader, payload: tag)
                lastConfirm = Date()
            }
            while let packet = io.recv() {
                guard let type = packet.header.packetType else { continue }
                switch type {
                case .confirm:
                    guard packet.payload.count == 32 else {
                        throw SessionError.protocolViolation("Confirm 负载长度错误")
                    }
                    guard constantTimeEquals(packet.payload, tag) else {
                        throw SessionError.crypto("对端身份校验失败（配对码不匹配）")
                    }
                    if !authenticated {
                        authenticated = true
                        // 会话 id 由投屏端决定，确认对端持有同一密钥后再公布。
                        let sessionId = randomSessionId()
                        var established = PacketHeader(type: .established, seq: io.nextSeq(), tsMs: io.nowMs)
                        established.session = sessionId
                        try io.sendRaw(header: established, payload: [])
                        return HandshakeResult(io: io, keys: keys, peer: peer, sessionId: sessionId)
                    }
                case .refuse:
                    throw SessionError.refused("对方拒绝配对")
                default:
                    break
                }
            }
            usleep(2_000)
        }
        throw SessionError.timeout("配对超时")
    }

    private static func runReceiver(
        io: PacketIO,
        identity: Identity,
        config: HandshakeConfig,
        confirm: (PeerInfo) -> Bool
    ) throws -> HandshakeResult {
        let deadline = Date().addingTimeInterval(config.timeout)
        var helloResult: (hello: Hello, bytes: [UInt8], from: Endpoint)?

        while Date() < deadline, helloResult == nil {
            while let packet = io.recv() {
                guard packet.header.packetType == .hello else { continue }
                let hello = try Hello.decode(packet.payload)
                if hello.maxVersion < wlProtocolVersion || hello.minVersion > wlProtocolVersion {
                    var refuse = PacketHeader(type: .refuse, seq: io.nextSeq(), tsMs: io.nowMs)
                    refuse.session = 0
                    try? io.sendTo(packet.from, header: refuse, payload: Array("协议版本不兼容".utf8))
                    continue
                }
                io.setPeer(packet.from)
                helloResult = (hello, packet.payload, packet.from)
                break
            }
            usleep(2_000)
        }
        guard let (hello, helloBytes, from) = helloResult else {
            throw SessionError.timeout("等待投屏端连接超时")
        }

        let salt = randomBytes(4)
        let helloCaps = Capabilities(rawValue: hello.caps)
        var ack = HelloAck(
            version: wlProtocolVersion,
            role: Role.receiver.rawValue,
            publicKey: identity.publicKeyBytes,
            salt: salt,
            peerId: identity.peerId,
            caps: config.capabilities.intersection(helloCaps).rawValue,
            deviceName: config.deviceName,
            transport: hello.preferredTransport
        )
        if ack.caps & Capabilities.hardwareH264.rawValue == 0 {
            // H.264 是基线能力：对方声称有硬件编码时照样接受。
            ack.caps |= hello.caps & Capabilities.hardwareH264.rawValue
        }
        let ackBytes = ack.encode()

        let transcript = transcriptHash([helloBytes, ackBytes])
        let keys = try TrafficKeys.derive(
            identity: identity,
            peerPublic: hello.publicKey,
            transcript: transcript,
            initiator: false,
            localSalt: salt,
            peerSalt: hello.salt
        )
        let peer = PeerInfo(
            name: hello.deviceName,
            peerId: hello.peerId,
            capabilities: helloCaps,
            endpoint: from,
            sas: keys.sas,
            transport: TransportMode(rawValue: hello.preferredTransport) ?? .auto
        )

        let trusted = config.trustedPeerIds.contains { $0 == hello.peerId }
        guard trusted || confirm(peer) else {
            var refuse = PacketHeader(type: .refuse, seq: io.nextSeq(), tsMs: io.nowMs)
            refuse.session = 0
            try? io.sendTo(from, header: refuse, payload: Array("用户拒绝了配对".utf8))
            throw SessionError.refused("用户拒绝了来自 \(peer.name) 的连接")
        }

        let ackHeader = PacketHeader(type: .helloAck, seq: io.nextSeq(), tsMs: io.nowMs)
        let expectedTag = confirmTag(confirmKey: keys.confirmKey, transcript: transcript)
        let sessionDeadline = Date().addingTimeInterval(config.timeout)
        var lastAck = Date.distantPast
        var peerConfirmSeen = false

        while Date() < sessionDeadline {
            if Date().timeIntervalSince(lastAck) >= 0.25 {
                try? io.sendRaw(header: ackHeader, payload: ackBytes)
                lastAck = Date()
            }
            while let packet = io.recv() {
                guard let type = packet.header.packetType else { continue }
                if type == .confirm {
                    guard constantTimeEquals(packet.payload, expectedTag) else {
                        var refuse = PacketHeader(type: .refuse, seq: io.nextSeq(), tsMs: io.nowMs)
                        refuse.session = 0
                        try? io.sendTo(from, header: refuse, payload: Array("身份校验失败".utf8))
                        throw SessionError.crypto("投屏端身份校验失败")
                    }
                    peerConfirmSeen = true
                    // 回送自己的标签，让投屏端也能校验我们。
                    var echo = PacketHeader(type: .confirm, seq: io.nextSeq(), tsMs: io.nowMs)
                    echo.aux = 1
                    try? io.sendRaw(header: echo, payload: expectedTag)
                } else if type == .established, peerConfirmSeen {
                    // 会话 id 由投屏端给出，采纳后回送一次，避免它的重传丢失。
                    let sessionId = packet.header.session
                    var established = PacketHeader(type: .established, seq: io.nextSeq(), tsMs: io.nowMs)
                    established.session = sessionId
                    try? io.sendRaw(header: established, payload: [])
                    return HandshakeResult(io: io, keys: keys, peer: peer, sessionId: sessionId)
                }
            }
            usleep(2_000)
        }
        throw SessionError.timeout("配对超时")
    }
}

// MARK: - 可靠通道（累积确认 + 重传）

private struct PendingMessage {
    var payload: [UInt8]
    var lastSent: Date
    var tries: Int
}

final class ReliableSender {
    private var nextId: UInt32 = 1
    private var pending: [UInt32: PendingMessage] = [:]
    private let retryAfter: TimeInterval
    private let maxTries: Int

    init(retryAfter: TimeInterval, maxTries: Int) {
        self.retryAfter = retryAfter
        self.maxTries = max(1, maxTries)
    }

    /// 入队一条消息并返回消息 id。
    func push(_ payload: [UInt8], now: Date) -> UInt32 {
        let id = nextId
        nextId = nextId &+ 1
        if nextId == 0 { nextId = 1 }
        pending[id] = PendingMessage(payload: payload, lastSent: now, tries: 1)
        return id
    }

    /// 到期待发的消息（首帧发送由调用方完成，这里只返回重传）。
    func takeDue(_ now: Date) -> [(id: UInt32, payload: [UInt8])] {
        var result: [(id: UInt32, payload: [UInt8])] = []
        var expired: [UInt32] = []
        for id in pending.keys.sorted() {
            guard var message = pending[id] else { continue }
            guard now.timeIntervalSince(message.lastSent) >= retryAfter else { continue }
            if message.tries >= maxTries {
                expired.append(id)
                continue
            }
            message.tries += 1
            message.lastSent = now
            pending[id] = message
            result.append((id, message.payload))
        }
        for id in expired {
            pending.removeValue(forKey: id)
        }
        return result
    }

    /// 累积确认：清掉 <= id 的全部未确认消息。
    func ack(_ id: UInt32) {
        for key in Array(pending.keys) where key <= id {
            pending.removeValue(forKey: key)
        }
    }

    var pendingCount: Int { pending.count }
}

final class ReliableReceiver {
    private var nextExpected: UInt32 = 1
    private var buffer: [UInt32: [UInt8]] = [:]

    /// 插入一条消息，返回现在可以按序交付的全部消息。
    func insert(_ id: UInt32, _ payload: [UInt8]) -> [[UInt8]] {
        guard id >= nextExpected else { return [] }
        if buffer[id] == nil { buffer[id] = payload }
        var delivered: [[UInt8]] = []
        while let next = buffer.removeValue(forKey: nextExpected) {
            delivered.append(next)
            nextExpected = nextExpected &+ 1
            if nextExpected == 0 { nextExpected = 1 }
        }
        return delivered
    }

    /// 已连续收到的最大 id（0 表示还没收到）。
    var ack: UInt32 { nextExpected == 0 ? 0 : nextExpected - 1 }

    var bufferedCount: Int { buffer.count }
}

// MARK: - 会话

struct VideoFrame {
    var frameId: UInt32
    var keyframe: Bool
    var codec: UInt8
    var data: [UInt8]
}

enum SessionEvent {
    case control(ControlMessage)
    case video(VideoFrame)
    case audio(VideoFrame)
    case input(InputEvent)
    case feedback(Feedback)
    case closed(String)
}

struct SessionStatistics {
    var rttMs: UInt16 = 0
    var recvKbps: UInt32 = 0
    var lossPermille: UInt16 = 0
    var framesSent: UInt32 = 0
    var framesReceived: UInt32 = 0
    var framesDropped: UInt32 = 0
    var bytesSent: UInt64 = 0
    var bytesReceived: UInt64 = 0
}

struct SessionConfig {
    /// 每个 FEC 组的数据块数。
    var groupSize: UInt16 = MediaWire.defaultGroupSize
    var reliableRetryMs: TimeInterval = 0.060
    var maxReliableTries: Int = 12
    /// 保留多少个已发送帧用于 NACK 重传。
    var frameCache: Int = 24
    /// 目标视频码率（kbit/s）。
    var targetKbps: UInt32 = 8_000
}

/// 已建立会话：在一条 UDP 套接字上跑加密的媒体/控制通道。
final class WLSession: @unchecked Sendable {
    private let io: PacketIO
    private let cipher: TransportCipher
    private let sessionId: UInt32
    private var config: SessionConfig
    private let lock = NSRecursiveLock()

    private let controlTx: ReliableSender
    private let controlRx = ReliableReceiver()
    private let inputTx: ReliableSender
    private let inputRx = ReliableReceiver()

    private var nextFrameId: UInt32 = 1
    private var sentChunks: [UInt32: [MediaChunk]] = [:]
    private var assemblers: [UInt32: FrameAssembler] = [:]
    private var newestFrameId: UInt32 = 0

    private var lastNackAt = Date()
    private var lastPingAt = Date()
    private var lastStatsAt = Date()
    private var stats = SessionStatistics()
    private var lastFeedback = Feedback()
    private var windowBytes: UInt64 = 0
    private var windowExpected: UInt32 = 0
    private var windowReceived: UInt32 = 0

    private(set) var closedReason: String?
    private(set) var lastSendError: String?

    init(io: PacketIO, keys: TrafficKeys, sessionId: UInt32, config: SessionConfig = SessionConfig()) {
        self.io = io
        cipher = TransportCipher(send: keys.send, recv: keys.recv)
        self.sessionId = sessionId
        self.config = config
        controlTx = ReliableSender(retryAfter: config.reliableRetryMs, maxTries: config.maxReliableTries)
        inputTx = ReliableSender(retryAfter: config.reliableRetryMs, maxTries: config.maxReliableTries)
    }

    var sessionIdentifier: UInt32 { sessionId }
    var statistics: SessionStatistics { lock.withExclusiveLock { stats } }
    var feedback: Feedback { lock.withExclusiveLock { lastFeedback } }
    var localPort: UInt16 { io.localPort }

    func setTargetKbps(_ kbps: UInt32) {
        lock.withExclusiveLock { config.targetKbps = kbps }
    }

    // MARK: 发送

    func send(control message: ControlMessage) {
        let payload = message.encode()
        lock.withExclusiveLock {
            let id = controlTx.push(payload, now: Date())
            sealSend(.control, aux: id, extraFlags: PacketFlag.reliable, plain: payload)
        }
    }

    func send(input event: InputEvent) {
        let payload = event.encode()
        lock.withExclusiveLock {
            let id = inputTx.push(payload, now: Date())
            sealSend(.input, aux: id, extraFlags: PacketFlag.reliable, plain: payload)
        }
    }

    /// 切块并发送一个编码帧，返回帧号。
    @discardableResult
    func sendFrame(stream: MediaStream, codec: UInt8, keyframe: Bool, data: [UInt8]) -> UInt32? {
        lock.withExclusiveLock {
            guard !data.isEmpty else { return nil }
            let frameId = nextFrameId
            nextFrameId = nextFrameId &+ 1
            if nextFrameId == 0 { nextFrameId = 1 }
            let packetType: PacketType = stream == .video ? .mediaVideo : .mediaAudio
            let chunks = MediaFEC.split(
                stream: stream,
                codec: codec,
                frameId: frameId,
                keyframe: keyframe,
                frame: data,
                groupSize: config.groupSize
            )
            for chunk in chunks {
                transmit(packetType, chunk, retransmit: false)
            }
            stats.framesSent &+= 1
            // 只保留最近若干帧用于 NACK 重传。
            while sentChunks.count >= config.frameCache {
                guard let oldest = sentChunks.keys.min() else { break }
                sentChunks.removeValue(forKey: oldest)
            }
            sentChunks[frameId] = chunks
            return frameId
        }
    }

    private func transmit(_ type: PacketType, _ chunk: MediaChunk, retransmit: Bool) {
        var extra: UInt8 = 0
        if chunk.keyframe { extra |= PacketFlag.keyframe }
        if chunk.isParity { extra |= PacketFlag.fecParity }
        if retransmit { extra |= PacketFlag.retransmit }
        let payload = chunk.encode()
        guard payload.count + wlHeaderLen + aeadTagLen <= wlMaxDatagram else {
            lastSendError = "分片超出 MTU 限制"
            return
        }
        sealSend(type, aux: chunk.frameId, extraFlags: extra, plain: payload)
    }

    private func sealSend(_ type: PacketType, aux: UInt32, extraFlags: UInt8, plain: [UInt8]) {
        let seq = io.nextSeq()
        var header = PacketHeader(type: type, seq: seq, tsMs: io.nowMs)
        header.session = sessionId
        header.aux = aux
        header.flags = extraFlags | PacketFlag.encrypted
        let aad = header.encode()
        do {
            let sealed = try cipher.seal(seq: seq, aad: aad, plaintext: plain)
            try io.sendRaw(header: header, payload: sealed)
            stats.bytesSent &+= UInt64(sealed.count + wlHeaderLen)
        } catch {
            lastSendError = "\(error)"
        }
    }

    private func sendFeedback(_ feedback: Feedback) {
        lock.withExclusiveLock {
            lastFeedback = feedback
            sealSend(.feedback, aux: 0, extraFlags: 0, plain: feedback.encode())
        }
    }

    // MARK: 接收

    /// 排空接收缓冲并返回产生的事件。
    func pollEvents() -> [SessionEvent] {
        lock.withExclusiveLock {
            var events: [SessionEvent] = []
            var budget = 512
            while budget > 0 {
                budget -= 1
                guard let packet = io.recv() else { break }
                if let peer = io.peer, peer != packet.from { continue }
                let header = packet.header
                let datagramBytes = UInt64(packet.payload.count + wlHeaderLen)
                stats.bytesReceived &+= datagramBytes
                windowBytes &+= datagramBytes

                guard let type = header.packetType else { continue }
                switch type {
                case .ping:
                    var pong = PacketHeader(type: .pong, seq: io.nextSeq(), tsMs: io.nowMs)
                    pong.session = sessionId
                    pong.aux = header.aux
                    try? io.sendRaw(header: pong, payload: [])
                    continue
                case .pong:
                    let rtt = io.nowMs >= header.aux ? io.nowMs - header.aux : 0
                    stats.rttMs = UInt16(min(rtt, UInt32(UInt16.max)))
                    continue
                case .bye:
                    var reason = String(decoding: packet.payload, as: UTF8.self)
                    if header.session == sessionId,
                       let plain = try? cipher.open(seq: header.seq, aad: header.encode(), ciphertext: packet.payload) {
                        reason = String(decoding: plain, as: UTF8.self)
                    }
                    closedReason = reason
                    events.append(.closed(reason))
                    continue
                default:
                    break
                }

                guard header.session == sessionId else { continue }
                guard let plain = try? cipher.open(
                    seq: header.seq,
                    aad: header.encode(),
                    ciphertext: packet.payload
                ) else {
                    continue
                }

                switch type {
                case .control:
                    for message in controlRx.insert(header.aux, plain) {
                        if let decoded = try? ControlMessage.decode(message) {
                            events.append(.control(decoded))
                        }
                    }
                case .input:
                    for recorded in inputRx.insert(header.aux, plain) {
                        if let decoded = try? InputEvent.decode(recorded) {
                            events.append(.input(decoded))
                        }
                    }
                case .feedback:
                    guard let feedback = try? Feedback.decode(plain) else { continue }
                    lastFeedback = feedback
                    controlTx.ack(feedback.controlAck)
                    inputTx.ack(feedback.inputAck)
                    stats.lossPermille = feedback.lossPermille
                    stats.recvKbps = feedback.recvKbps
                    if feedback.rttMs > 0 { stats.rttMs = feedback.rttMs }
                    repair(with: feedback)
                    events.append(.feedback(feedback))
                case .mediaVideo, .mediaAudio:
                    if let event = handleMediaChunk(plain, type: type, frameId: header.aux) {
                        events.append(event)
                    }
                default:
                    break
                }
            }
            return events
        }
    }

    private func handleMediaChunk(_ payload: [UInt8], type: PacketType, frameId: UInt32) -> SessionEvent? {
        guard let chunk = try? MediaChunk.decode(payload), chunk.frameId == frameId else {
            return nil
        }
        if frameId > newestFrameId {
            newestFrameId = frameId
            // 丢掉过旧的不完整帧。
            let stale = assemblers.keys.filter { $0 &+ 12 < frameId }
            for id in stale {
                assemblers.removeValue(forKey: id)
                stats.framesDropped &+= 1
            }
        }
        let assembler: FrameAssembler
        if let existing = assemblers[frameId] {
            assembler = existing
        } else {
            assembler = FrameAssembler(chunk: chunk)
            assemblers[frameId] = assembler
        }
        windowExpected &+= 1
        let complete = (try? assembler.push(chunk)) ?? false
        guard complete else { return nil }
        windowReceived &+= 1

        let data = assembler.finish()
        let keyframe = assembler.isKeyframe
        let codec = assembler.codec
        assemblers.removeValue(forKey: frameId)
        guard let data else {
            stats.framesDropped &+= 1
            return nil
        }
        stats.framesReceived &+= 1
        let frame = VideoFrame(frameId: frameId, keyframe: keyframe, codec: codec, data: data)
        return type == .mediaVideo ? .video(frame) : .audio(frame)
    }

    /// 用缓存的已发送分片回应 NACK。
    private func repair(with feedback: Feedback) {
        guard feedback.nackMask != 0,
              let chunks = sentChunks[feedback.refFrameId] else { return }
        for (index, chunk) in chunks.enumerated() where index < 64 {
            guard feedback.nackMask & (UInt64(1) << UInt64(index)) != 0 else { continue }
            let type: PacketType = chunk.stream == .video ? .mediaVideo : .mediaAudio
            transmit(type, chunk, retransmit: true)
        }
    }

    // MARK: 定时器

    /// 重传、心跳、NACK 与统计，需要周期性调用。
    func tick() {
        lock.withExclusiveLock {
            let now = Date()
            for item in controlTx.takeDue(now) {
                sealSend(.control, aux: item.id, extraFlags: PacketFlag.reliable, plain: item.payload)
            }
            for item in inputTx.takeDue(now) {
                sealSend(.input, aux: item.id, extraFlags: PacketFlag.reliable, plain: item.payload)
            }

            if now.timeIntervalSince(lastPingAt) >= 0.5 {
                lastPingAt = now
                var ping = PacketHeader(type: .ping, seq: io.nextSeq(), tsMs: io.nowMs)
                ping.session = sessionId
                ping.aux = io.nowMs
                try? io.sendRaw(header: ping, payload: [])
            }

            if now.timeIntervalSince(lastNackAt) >= 0.006 {
                lastNackAt = now
                if let nack = pendingNack() {
                    sendFeedback(nack)
                }
            }

            if now.timeIntervalSince(lastStatsAt) >= 0.5 {
                let elapsed = max(now.timeIntervalSince(lastStatsAt), 0.001)
                stats.recvKbps = UInt32(max(0, Double(windowBytes) * 8.0 / elapsed / 1000.0))
                if windowExpected > 0 {
                    let lost = windowExpected &- min(windowExpected, windowReceived)
                    stats.lossPermille = UInt16(min(1000, Int((Double(lost) / Double(windowExpected)) * 1000.0)))
                }
                lastStatsAt = now
                windowBytes = 0
                windowExpected = 0
                windowReceived = 0
                let report = Feedback(
                    refFrameId: newestFrameId,
                    nackMask: 0,
                    recvKbps: stats.recvKbps,
                    lossPermille: stats.lossPermille,
                    rttMs: stats.rttMs,
                    controlAck: controlRx.ack,
                    inputAck: inputRx.ack,
                    bufferMs: 0,
                    jitterMs: 0
                )
                sendFeedback(report)
            }
        }
    }

    private func pendingNack() -> Feedback? {
        guard let frameId = assemblers.keys.max(), let assembler = assemblers[frameId] else {
            return nil
        }
        var mask: UInt64 = 0
        for index in assembler.missingChunks() where index < 64 {
            mask |= UInt64(1) << UInt64(index)
        }
        guard mask != 0 else { return nil }
        return Feedback(
            refFrameId: frameId,
            nackMask: mask,
            recvKbps: stats.recvKbps,
            lossPermille: stats.lossPermille,
            rttMs: stats.rttMs,
            controlAck: controlRx.ack,
            inputAck: inputRx.ack,
            bufferMs: 0,
            jitterMs: 0
        )
    }

    func shutdown(reason: String) {
        lock.withExclusiveLock {
            var header = PacketHeader(type: .bye, seq: io.nextSeq(), tsMs: io.nowMs)
            header.session = sessionId
            let aad = header.encode()
            guard let sealed = try? cipher.seal(
                seq: header.seq,
                aad: aad,
                plaintext: Array(reason.utf8)
            ) else { return }
            try? io.sendRaw(header: header, payload: sealed)
            closedReason = reason
        }
    }
}

extension NSLocking {
    /// 简化加锁/解锁的包装。
    func withExclusiveLock<T>(_ body: () throws -> T) rethrows -> T {
        lock()
        defer { unlock() }
        return try body()
    }
}
