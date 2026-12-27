import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

/// 平台中立键码（此处沿用 Windows 虚拟键码）与 macOS 硬件键码之间的映射。
enum KeyMapping {
    /// VK 码表：macOS 键码 -> Windows VK。
    private static let macToWindows: [UInt16: UInt16] = [
        0: 0x41, 1: 0x53, 2: 0x44, 3: 0x46, 4: 0x48, 5: 0x47, 6: 0x5A, 7: 0x58,
        8: 0x43, 9: 0x56, 11: 0x42, 12: 0x51, 13: 0x57, 14: 0x45, 15: 0x52,
        16: 0x59, 17: 0x54, 18: 0x31, 19: 0x32, 20: 0x33, 21: 0x34, 22: 0x36,
        23: 0x35, 24: 0xBB, 25: 0x39, 26: 0x37, 27: 0xBD, 28: 0x38, 29: 0x30,
        30: 0xDD, 31: 0x4F, 32: 0x55, 33: 0xDB, 34: 0x49, 35: 0x50, 36: 0x0D,
        37: 0x4C, 38: 0x4A, 39: 0xDE, 40: 0x4B, 41: 0xBA, 42: 0xDC, 43: 0xBC,
        44: 0xBF, 45: 0x4E, 46: 0x4D, 47: 0xBE, 48: 0x09, 49: 0x20, 50: 0xC0,
        51: 0x08, 53: 0x1B,
        96: 0x74, 97: 0x75, 98: 0x76, 99: 0x72, 100: 0x77, 101: 0x78,
        103: 0x7A, 105: 0x7C, 107: 0x7D, 109: 0x79, 111: 0x7B,
        114: 0x2F, 115: 0x24, 116: 0x21, 117: 0x2E, 118: 0x73, 119: 0x23,
        120: 0x71, 121: 0x22, 122: 0x70, 123: 0x25, 124: 0x27, 125: 0x28, 126: 0x26
    ]

    /// 修饰键单独处理，避免与普通按键冲突。
    private static let modifierKeys: [UInt16: UInt16] = [
        56: 0x10, // 左 Shift
        60: 0x10, // 右 Shift
        59: 0x11, // 左 Control
        62: 0x11, // 右 Control
        58: 0x12, // 左 Option
        61: 0x12, // 右 Option
        55: 0x5B, // 左 Command
        54: 0x5C  // 右 Command
    ]

    static func windowsVK(fromMacKeyCode keyCode: UInt16) -> UInt16? {
        if let vk = macToWindows[keyCode] { return vk }
        return modifierKeys[keyCode]
    }

    static func macKeyCode(fromWindowsVK vk: UInt16) -> CGKeyCode? {
        for (mac, mapped) in macToWindows where mapped == vk {
            return CGKeyCode(mac)
        }
        switch vk {
        case 0x10: return 56 // Shift
        case 0x11: return 59 // Control
        case 0x12: return 58 // Option
        case 0x5B, 0x5C: return 55 // Command
        default: return nil
        }
    }
}

/// 把显示端的输入事件注入到本机（反向操控）。
final class InputInjector {
    /// 被投屏内容在桌面上的矩形（CG 全局坐标，左上为原点）。
    var target: CGRect

    init(target: CGRect = .zero) {
        self.target = target
    }

    static var hasAccessibilityPermission: Bool {
        let options = ["AXTrustedCheckOptionPrompt": false] as CFDictionary
        return AXIsProcessTrustedWithOptions(options)
    }

    @discardableResult
    static func requestAccessibilityPermission() -> Bool {
        let options = ["AXTrustedCheckOptionPrompt": true] as CFDictionary
        return AXIsProcessTrustedWithOptions(options)
    }

    func inject(_ event: InputEvent) {
        switch event {
        case .mouseMove(let x, let y):
            postMouseMove(to: screenPoint(x: x, y: y))
        case .mouseButton(let button, let down):
            postMouseButton(button: button, down: down)
        case .mouseWheel(let dx, let dy):
            postWheel(dx: dx, dy: dy)
        case .key(let vk, let down, _):
            postKey(vk: vk, down: down)
        case .modifiers:
            break
        }
    }

    private func screenPoint(x: UInt16, y: UInt16) -> CGPoint {
        let width = max(target.width, 1)
        let height = max(target.height, 1)
        return CGPoint(
            x: target.minX + CGFloat(x) / 65535.0 * width,
            y: target.minY + CGFloat(y) / 65535.0 * height
        )
    }

    private func postMouseMove(to point: CGPoint) {
        guard let event = CGEvent(
            mouseEventSource: nil,
            mouseType: .mouseMoved,
            mouseCursorPosition: point,
            mouseButton: .left
        ) else { return }
        event.post(tap: .cghidEventTap)
    }

    private func postMouseButton(button: UInt8, down: Bool) {
        let location = CGEvent(source: nil)?.location ?? .zero
        let type: CGEventType
        let mouseButton: CGMouseButton
        switch button {
        case MouseButton.left.rawValue:
            type = down ? .leftMouseDown : .leftMouseUp
            mouseButton = .left
        case MouseButton.right.rawValue:
            type = down ? .rightMouseDown : .rightMouseUp
            mouseButton = .right
        default:
            type = down ? .otherMouseDown : .otherMouseUp
            mouseButton = .center
        }
        guard let event = CGEvent(
            mouseEventSource: nil,
            mouseType: type,
            mouseCursorPosition: location,
            mouseButton: mouseButton
        ) else { return }
        if button == MouseButton.middle.rawValue {
            event.setIntegerValueField(.mouseEventButtonNumber, value: 2)
        }
        event.post(tap: .cghidEventTap)
    }

    private func postWheel(dx: Int16, dy: Int16) {
        // 协议里一格是 120，macOS 的滚动事件以"行"为单位。
        let vertical = wheelLines(dy)
        let horizontal = wheelLines(dx)
        guard vertical != 0 || horizontal != 0 else { return }
        guard let event = CGEvent(
            scrollWheelEvent2Source: nil,
            units: .line,
            wheelCount: 2,
            wheel1: Int32(vertical),
            wheel2: Int32(horizontal),
            wheel3: 0
        ) else { return }
        event.post(tap: .cghidEventTap)
    }

    private func wheelLines(_ delta: Int16) -> Int16 {
        let lines = Int(delta) / 120
        if lines != 0 { return Int16(clamping: lines) }
        return delta == 0 ? 0 : (delta > 0 ? 1 : -1)
    }

    private func postKey(vk: UInt16, down: Bool) {
        guard let keyCode = KeyMapping.macKeyCode(fromWindowsVK: vk) else { return }
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: keyCode, keyDown: down) else {
            return
        }
        event.post(tap: .cghidEventTap)
    }
}
