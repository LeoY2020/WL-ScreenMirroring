import Foundation

enum Role: UInt8 {
    case sender = 1
    case receiver = 2
}

enum TransportMode: UInt8, CaseIterable {
    case auto = 0
    case wlan = 1
    case bluetooth = 2

    var label: String {
        switch self {
        case .auto: return "自动"
        case .wlan: return "WLAN"
        case .bluetooth: return "蓝牙"
        }
    }
}

/// 与 Rust `handshake::caps` 一致的能力位。
struct Capabilities: OptionSet {
    let rawValue: UInt32

    static let hardwareH264 = Capabilities(rawValue: 0x0000_0001)
    static let hardwareHEVC = Capabilities(rawValue: 0x0000_0002)
    static let windowMode = Capabilities(rawValue: 0x0000_0004)
    static let virtualDisplay = Capabilities(rawValue: 0x0000_0008)
    static let audio = Capabilities(rawValue: 0x0000_0010)
    static let inputInjection = Capabilities(rawValue: 0x0000_0020)
    static let cursorOverlay = Capabilities(rawValue: 0x0000_0040)
    static let hdr = Capabilities(rawValue: 0x0000_0080)
    static let uhd4K = Capabilities(rawValue: 0x0000_0100)
}

/// `Hello`（投屏端 -> 显示端），包类型 0x01。
struct Hello {
    var minVersion: UInt8
    var maxVersion: UInt8
    var role: UInt8
    var publicKey: [UInt8]
    var salt: [UInt8]
    var peerId: [UInt8]
    var caps: UInt32
    var deviceName: String
    var preferredTransport: UInt8

    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: 128)
        writer.u8(minVersion)
        writer.u8(maxVersion)
        writer.u8(role)
        writer.u8(0)
        writer.raw(publicKey)
        writer.raw(salt)
        writer.raw(peerId)
        writer.u32(caps)
        writer.u8(preferredTransport)
        writer.u8(0)
        writer.u8(0)
        writer.u8(0)
        writer.str(deviceName)
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> Hello {
        var reader = ByteReader(bytes)
        let minVersion = try reader.u8("hello.min_version")
        let maxVersion = try reader.u8("hello.max_version")
        let role = try reader.u8("hello.role")
        _ = try reader.u8("hello.reserved")
        let publicKey = try reader.fixed(32, "hello.pubkey")
        let salt = try reader.fixed(4, "hello.salt")
        let peerId = try reader.fixed(16, "hello.peer_id")
        let caps = try reader.u32("hello.caps")
        let preferredTransport = try reader.u8("hello.transport")
        _ = try reader.fixed(3, "hello.reserved2")
        let deviceName = try reader.str("hello.name")
        return Hello(
            minVersion: minVersion,
            maxVersion: maxVersion,
            role: role,
            publicKey: publicKey,
            salt: salt,
            peerId: peerId,
            caps: caps,
            deviceName: deviceName,
            preferredTransport: preferredTransport
        )
    }
}

/// `HelloAck`（显示端 -> 投屏端），包类型 0x02。
struct HelloAck {
    var version: UInt8
    var role: UInt8
    var publicKey: [UInt8]
    var salt: [UInt8]
    var peerId: [UInt8]
    /// 双方能力位的交集。
    var caps: UInt32
    var deviceName: String
    var transport: UInt8

    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: 128)
        writer.u8(version)
        writer.u8(role)
        writer.u8(0)
        writer.u8(0)
        writer.raw(publicKey)
        writer.raw(salt)
        writer.raw(peerId)
        writer.u32(caps)
        writer.u8(transport)
        writer.u8(0)
        writer.u8(0)
        writer.u8(0)
        writer.str(deviceName)
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> HelloAck {
        var reader = ByteReader(bytes)
        let version = try reader.u8("ack.version")
        let role = try reader.u8("ack.role")
        _ = try reader.u8("ack.reserved")
        _ = try reader.u8("ack.reserved")
        let publicKey = try reader.fixed(32, "ack.pubkey")
        let salt = try reader.fixed(4, "ack.salt")
        let peerId = try reader.fixed(16, "ack.peer_id")
        let caps = try reader.u32("ack.caps")
        let transport = try reader.u8("ack.transport")
        _ = try reader.fixed(3, "ack.reserved2")
        let deviceName = try reader.str("ack.name")
        return HelloAck(
            version: version,
            role: role,
            publicKey: publicKey,
            salt: salt,
            peerId: peerId,
            caps: caps,
            deviceName: deviceName,
            transport: transport
        )
    }
}
