import AppKit
import CoreGraphics
import Foundation
import ObjectiveC

/// 通过私有 `CGVirtualDisplay*` 类创建一块扩展显示器（驱动程序无关）。
///
/// 这些类没有公开头文件，缺失时 `isSupported` 为 false，调用方应优雅降级。
final class VirtualDisplay {
    struct Spec {
        var name: String
        /// 像素尺寸（必须是偶数）。
        var pixelWidth: Int
        var pixelHeight: Int
        var refreshHz: Double
        /// 是否以 HiDPI（2x）方式呈现。
        var hiDPI: Bool
    }

    enum VirtualDisplayError: Error, CustomStringConvertible {
        case unsupported(String)
        case failed(String)

        var description: String {
            switch self {
            case .unsupported(let what): return "系统未提供 CGVirtualDisplay（\(what)）"
            case .failed(let what): return what
            }
        }
    }

    private var display: NSObject?
    private var settings: NSObject?
    private var mode: NSObject?
    private var descriptor: NSObject?
    private(set) var displayID: CGDirectDisplayID = 0

    private static let requiredClasses = [
        "CGVirtualDisplayDescriptor",
        "CGVirtualDisplay",
        "CGVirtualDisplaySettings",
        "CGVirtualDisplayMode"
    ]

    static var isSupported: Bool {
        requiredClasses.allSatisfy { NSClassFromString($0) != nil }
    }

    /// 缺失的类，用于向用户解释原因。
    static var missingClasses: [String] {
        requiredClasses.filter { NSClassFromString($0) == nil }
    }

    private static func instance(of className: String) throws -> NSObject {
        guard let cls = NSClassFromString(className) else {
            throw VirtualDisplayError.unsupported("缺少 \(className)")
        }
        guard let type = cls as? NSObject.Type else {
            throw VirtualDisplayError.unsupported("\(className) 不是 NSObject")
        }
        return type.init()
    }

    /// 调用带 (UInt32, UInt32, Double) 参数的私有初始化方法。
    private static func callTripleInit(
        on object: NSObject,
        selectorName: String,
        width: UInt32,
        height: UInt32,
        refreshRate: Double
    ) throws {
        let selector = NSSelectorFromString(selectorName)
        guard let method = class_getInstanceMethod(type(of: object), selector) else {
            throw VirtualDisplayError.unsupported("缺少方法 \(selectorName)")
        }
        typealias InitFunction = @convention(c) (AnyObject, Selector, UInt32, UInt32, Double) -> AnyObject
        let function = unsafeBitCast(method_getImplementation(method), to: InitFunction.self)
        _ = function(object, selector, width, height, refreshRate)
    }

    /// 创建虚拟显示器并返回其 displayID。
    @discardableResult
    func create(_ spec: Spec) throws -> CGDirectDisplayID {
        destroy()
        guard VirtualDisplay.isSupported else {
            throw VirtualDisplayError.unsupported(VirtualDisplay.missingClasses.joined(separator: ","))
        }

        let pixelWidth = UInt32(max(64, spec.pixelWidth & ~1))
        let pixelHeight = UInt32(max(64, spec.pixelHeight & ~1))

        let descriptor = try VirtualDisplay.instance(of: "CGVirtualDisplayDescriptor")
        descriptor.setValue(spec.name, forKey: "name")
        descriptor.setValue(NSNumber(value: pixelWidth), forKey: "maxPixelsWide")
        descriptor.setValue(NSNumber(value: pixelHeight), forKey: "maxPixelsHigh")
        // 按约 110 DPI 估算物理尺寸，系统只用它做缩放建议。
        let millimeters = NSSize(
            width: Double(pixelWidth) / 110.0 * 25.4,
            height: Double(pixelHeight) / 110.0 * 25.4
        )
        descriptor.setValue(NSValue(size: millimeters), forKey: "sizeInMillimeters")
        descriptor.setValue(NSNumber(value: 0x574C), forKey: "vendorID")
        descriptor.setValue(NSNumber(value: 0x0001), forKey: "productID")
        descriptor.setValue(NSNumber(value: 1), forKey: "serialNum")
        _ = descriptor.perform(
            NSSelectorFromString("setDispatchQueue:"),
            with: DispatchQueue(label: "wl.virtualdisplay")
        )

        let mode = try VirtualDisplay.instance(of: "CGVirtualDisplayMode")
        try VirtualDisplay.callTripleInit(
            on: mode,
            selectorName: "initWithWidth:height:refreshRate:",
            width: pixelWidth,
            height: pixelHeight,
            refreshRate: spec.refreshHz
        )

        let settings = try VirtualDisplay.instance(of: "CGVirtualDisplaySettings")
        settings.setValue([mode], forKey: "modes")
        settings.setValue(NSNumber(value: spec.hiDPI ? 1 : 0), forKey: "hiDPI")

        let display = try VirtualDisplay.instance(of: "CGVirtualDisplay")
        _ = display.perform(NSSelectorFromString("initWithDescriptor:"), with: descriptor)
        _ = display.perform(NSSelectorFromString("applySettings:"), with: settings)

        guard let number = display.value(forKey: "displayID") as? NSNumber, number.uint32Value != 0 else {
            throw VirtualDisplayError.failed("虚拟显示器创建失败（displayID 为 0）")
        }

        self.descriptor = descriptor
        self.mode = mode
        self.settings = settings
        self.display = display
        displayID = CGDirectDisplayID(number.uint32Value)

        // 等待系统的显示服务把这块屏幕标记为在线。
        for _ in 0..<50 {
            if CGDisplayIsOnline(displayID) != 0 { break }
            usleep(10_000)
        }
        return displayID
    }

    func destroy() {
        display = nil
        settings = nil
        mode = nil
        descriptor = nil
        displayID = 0
    }

    deinit {
        destroy()
    }
}
