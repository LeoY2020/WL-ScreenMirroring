import Foundation

/// ASCII "WLM1" 按小端 u32 读出。
let wlMagic: UInt32 = 0x314D_4C57
let wlProtocolVersion: UInt8 = 1
/// 固定包头长度。
let wlHeaderLen = 24
/// 单个 UDP 报文的最大明文（含包头与 AEAD tag），留足 1280 MTU 余量。
let wlMaxDatagram = 1200
/// 允许接收的最大解码帧（明文）字节数。
let wlMaxFrameBytes = 32 * 1024 * 1024

enum PacketType: UInt8 {
    case hello = 0x01
    case helloAck = 0x02
    case confirm = 0x03
    case established = 0x04
    case refuse = 0x05
    case control = 0x10
    case feedback = 0x11
    case input = 0x12
    case mediaVideo = 0x20
    case mediaAudio = 0x21
    case ping = 0x30
    case pong = 0x31
    case bye = 0x32

    static func from(_ value: UInt8) throws -> PacketType {
        guard let type = PacketType(rawValue: value) else {
            throw WireError.unknownPacketType(value)
        }
        return type
    }

    var hasEncryptedPayload: Bool {
        switch self {
        case .control, .feedback, .input, .mediaVideo, .mediaAudio, .bye: return true
        default: return false
        }
    }
}

enum PacketFlag {
    static let keyframe: UInt8 = 0x01
    static let encrypted: UInt8 = 0x02
    static let retransmit: UInt8 = 0x04
    static let fecParity: UInt8 = 0x08
    static let reliable: UInt8 = 0x10
}

/// 24 字节包头。
struct PacketHeader: Equatable {
    var type: UInt8
    var flags: UInt8
    /// 会话内随机 id，握手阶段为 0。
    var session: UInt32
    /// 每个方向单调递增、不复用，同时作为 AEAD nonce 计数。
    var seq: UInt32
    /// 发送端单调时钟毫秒，用于 RTT 估算。
    var tsMs: UInt32
    /// 包类型相关的附加字段（帧 id、控制消息 id 等）。
    var aux: UInt32

    init(type: PacketType, seq: UInt32, tsMs: UInt32) {
        self.type = type.rawValue
        self.flags = 0
        self.session = 0
        self.seq = seq
        self.tsMs = tsMs
        self.aux = 0
    }

    var packetType: PacketType? { PacketType(rawValue: type) }

    func has(_ mask: UInt8) -> Bool { flags & mask != 0 }

    mutating func set(_ mask: UInt8, _ on: Bool) {
        if on { flags |= mask } else { flags &= ~mask }
    }

    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: wlHeaderLen)
        writer.u32(wlMagic)
        writer.u8(wlProtocolVersion)
        writer.u8(type)
        writer.u8(flags)
        writer.u8(UInt8(wlHeaderLen))
        writer.u32(session)
        writer.u32(seq)
        writer.u32(tsMs)
        writer.u32(aux)
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> PacketHeader {
        var reader = ByteReader(bytes)
        let magic = try reader.u32("magic")
        guard magic == wlMagic else { throw WireError.badMagic }
        let version = try reader.u8("version")
        guard version == wlProtocolVersion else { throw WireError.unsupportedVersion(version) }
        let type = try reader.u8("packet type")
        _ = try PacketType.from(type)
        let flags = try reader.u8("flags")
        let headerLen = try reader.u8("header len")
        guard Int(headerLen) == wlHeaderLen else { throw WireError.range("header len") }
        let session = try reader.u32("session")
        let seq = try reader.u32("seq")
        let tsMs = try reader.u32("ts")
        let aux = try reader.u32("aux")
        return PacketHeader(type: type, flags: flags, session: session, seq: seq, tsMs: tsMs, aux: aux)
    }

    private init(type: UInt8, flags: UInt8, session: UInt32, seq: UInt32, tsMs: UInt32, aux: UInt32) {
        self.type = type
        self.flags = flags
        self.session = session
        self.seq = seq
        self.tsMs = tsMs
        self.aux = aux
    }
}
