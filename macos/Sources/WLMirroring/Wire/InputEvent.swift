import Foundation

/// 反向操控事件，从显示端发往投屏端。
enum InputEventTag {
    static let mouseMove: UInt8 = 0x01
    static let mouseButton: UInt8 = 0x02
    static let mouseWheel: UInt8 = 0x03
    static let key: UInt8 = 0x04
    static let modifiers: UInt8 = 0x05
}

enum MouseButton: UInt8 {
    case left = 0
    case right = 1
    case middle = 2
    case x1 = 3
    case x2 = 4
}

struct InputModifiers: OptionSet {
    let rawValue: UInt8
    static let shift = InputModifiers(rawValue: 0x01)
    static let control = InputModifiers(rawValue: 0x02)
    static let alt = InputModifiers(rawValue: 0x04)
    static let meta = InputModifiers(rawValue: 0x08)
}

enum InputEvent: Equatable {
    /// 图像内的绝对坐标，每轴 0...65535。
    case mouseMove(x: UInt16, y: UInt16)
    case mouseButton(button: UInt8, down: Bool)
    case mouseWheel(dx: Int16, dy: Int16)
    /// vk 为平台中立的虚拟键码（本工程与 Windows 的 VK 码保持一致）。
    case key(vk: UInt16, down: Bool, modifiers: UInt8)
    case modifiers(state: UInt8)

    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: 12)
        switch self {
        case .mouseMove(let x, let y):
            writer.u8(InputEventTag.mouseMove)
            writer.u8(0)
            writer.u16(x)
            writer.u16(y)
        case .mouseButton(let button, let down):
            writer.u8(InputEventTag.mouseButton)
            writer.u8(button)
            writer.bool(down)
        case .mouseWheel(let dx, let dy):
            writer.u8(InputEventTag.mouseWheel)
            writer.u8(0)
            writer.i16(dx)
            writer.i16(dy)
        case .key(let vk, let down, let modifiers):
            writer.u8(InputEventTag.key)
            writer.u8(0)
            writer.u16(vk)
            writer.bool(down)
            writer.u8(modifiers)
        case .modifiers(let state):
            writer.u8(InputEventTag.modifiers)
            writer.u8(state)
        }
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> InputEvent {
        var reader = ByteReader(bytes)
        let tag = try reader.u8("input.tag")
        switch tag {
        case InputEventTag.mouseMove:
            _ = try reader.u8("input.reserved")
            let x = try reader.u16("input.x")
            let y = try reader.u16("input.y")
            return .mouseMove(x: x, y: y)
        case InputEventTag.mouseButton:
            let button = try reader.u8("input.button")
            let down = try reader.bool("input.down")
            return .mouseButton(button: button, down: down)
        case InputEventTag.mouseWheel:
            _ = try reader.u8("input.reserved")
            let dx = try reader.i16("input.dx")
            let dy = try reader.i16("input.dy")
            return .mouseWheel(dx: dx, dy: dy)
        case InputEventTag.key:
            _ = try reader.u8("input.reserved")
            let vk = try reader.u16("input.vk")
            let down = try reader.bool("input.down")
            let modifiers = try reader.u8("input.mods")
            return .key(vk: vk, down: down, modifiers: modifiers)
        case InputEventTag.modifiers:
            return .modifiers(state: try reader.u8("input.state"))
        default:
            throw WireError.unknownPacketType(tag)
        }
    }
}
