import Foundation

/// 协议层错误，与 Rust 端 `ProtocolError` 一一对应。
enum WireError: Error, CustomStringConvertible {
    case underflow(String)
    case range(String)
    case badMagic
    case unsupportedVersion(UInt8)
    case unknownPacketType(UInt8)
    case unknownTag(UInt16)
    case crypto(String)
    case tooLarge(Int)

    var description: String {
        switch self {
        case .underflow(let what): return "读取 \(what) 时数据不足"
        case .range(let what): return "数值越界：\(what)"
        case .badMagic: return "魔数不匹配"
        case .unsupportedVersion(let v): return "不支持的协议版本 \(v)"
        case .unknownPacketType(let t): return "未知包类型 \(t)"
        case .unknownTag(let t): return String(format: "未知消息标签 0x%04X", t)
        case .crypto(let message): return "加密失败：\(message)"
        case .tooLarge(let n): return "数据过大：\(n) 字节"
        }
    }
}

/// 小端写入器，布局与 Rust `Writer` 完全一致。
struct ByteWriter {
    private(set) var bytes: [UInt8] = []

    init(capacity: Int = 64) {
        bytes.reserveCapacity(capacity)
    }

    var count: Int { bytes.count }
    var isEmpty: Bool { bytes.isEmpty }

    mutating func u8(_ value: UInt8) { bytes.append(value) }
    mutating func bool(_ value: Bool) { bytes.append(value ? 1 : 0) }
    mutating func u16(_ value: UInt16) { appendLittleEndian(value) }
    mutating func u32(_ value: UInt32) { appendLittleEndian(value) }
    mutating func u64(_ value: UInt64) { appendLittleEndian(value) }
    mutating func i16(_ value: Int16) { u16(UInt16(bitPattern: value)) }
    mutating func i32(_ value: Int32) { u32(UInt32(bitPattern: value)) }

    mutating func raw<S: Sequence>(_ chunk: S) where S.Element == UInt8 {
        bytes.append(contentsOf: chunk)
    }

    /// u16 长度前缀的 UTF-8 字符串；超长时截断在 UTF-8 字符边界上。
    mutating func str(_ value: String) {
        var utf8 = Array(value.utf8)
        if utf8.count > Int(UInt16.max) {
            var end = Int(UInt16.max)
            while end > 0 && (utf8[end] & 0xC0) == 0x80 { end -= 1 }
            utf8 = Array(utf8[0..<end])
        }
        u16(UInt16(utf8.count))
        bytes.append(contentsOf: utf8)
    }

    private mutating func appendLittleEndian<T: FixedWidthInteger>(_ value: T) {
        withUnsafeBytes(of: value.littleEndian) { raw in
            bytes.append(contentsOf: raw)
        }
    }
}

/// 小端读取器；任何畸形输入都抛错而不是崩溃。
struct ByteReader {
    private let buffer: [UInt8]
    private var position: Int = 0

    init(_ bytes: [UInt8]) {
        buffer = bytes
    }

    init(_ bytes: ArraySlice<UInt8>) {
        buffer = Array(bytes)
    }

    var remaining: Int { buffer.count - position }
    var isEmpty: Bool { remaining == 0 }

    mutating func take(_ count: Int, _ what: String) throws -> [UInt8] {
        guard count >= 0, remaining >= count else {
            throw WireError.underflow(what)
        }
        let slice = Array(buffer[position..<(position + count)])
        position += count
        return slice
    }

    mutating func u8(_ what: String) throws -> UInt8 {
        guard remaining >= 1 else { throw WireError.underflow(what) }
        let value = buffer[position]
        position += 1
        return value
    }

    mutating func bool(_ what: String) throws -> Bool {
        switch try u8(what) {
        case 0: return false
        case 1: return true
        default: throw WireError.range("bool")
        }
    }

    mutating func u16(_ what: String) throws -> UInt16 {
        guard remaining >= 2 else { throw WireError.underflow(what) }
        let value = UInt16(buffer[position]) | (UInt16(buffer[position + 1]) << 8)
        position += 2
        return value
    }

    mutating func u32(_ what: String) throws -> UInt32 {
        guard remaining >= 4 else { throw WireError.underflow(what) }
        let value = UInt32(buffer[position])
            | (UInt32(buffer[position + 1]) << 8)
            | (UInt32(buffer[position + 2]) << 16)
            | (UInt32(buffer[position + 3]) << 24)
        position += 4
        return value
    }

    mutating func u64(_ what: String) throws -> UInt64 {
        let low = try u32(what)
        let high = try u32(what)
        return UInt64(low) | (UInt64(high) << 32)
    }

    mutating func i16(_ what: String) throws -> Int16 {
        Int16(bitPattern: try u16(what))
    }

    mutating func i32(_ what: String) throws -> Int32 {
        Int32(bitPattern: try u32(what))
    }

    mutating func fixed(_ count: Int, _ what: String) throws -> [UInt8] {
        try take(count, what)
    }

    /// 长度前缀（u16）UTF-8 字符串，非法字节按替换字符处理（与 Rust 的 from_utf8_lossy 一致）。
    mutating func str(_ what: String) throws -> String {
        let count = Int(try u16(what))
        let raw = try take(count, what)
        return String(decoding: raw, as: UTF8.self)
    }

    mutating func rest() -> [UInt8] {
        let slice = Array(buffer[position...])
        position = buffer.count
        return slice
    }
}
