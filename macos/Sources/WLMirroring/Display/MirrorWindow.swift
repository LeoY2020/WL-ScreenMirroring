import AppKit
import CoreGraphics
import Foundation

/// 显示解码帧的视图：支持透明像素穿透点击。
final class MirrorContentView: NSView {
    /// 归一化鼠标移动（0...65535，左上为原点）。
    var onMouseMove: ((UInt16, UInt16) -> Void)?
    var onMouseButton: ((UInt8, Bool) -> Void)?
    var onWheel: ((Int16, Int16) -> Void)?
    var onKey: ((UInt16, Bool, UInt8) -> Void)?
    /// 关闭窗口的请求（Esc 且未开启反向操控时）。
    var onCloseRequest: (() -> Void)?

    /// 是否把输入转发给投屏端。
    var forwardsInput = false {
        didSet { window?.invalidateCursorRects(for: self) }
    }

    private var alphaMask: [UInt8] = []
    private let maskDimension = 64
    private var maskFrameCounter = 0
    private var trackingArea: NSTrackingArea?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        layer?.contentsGravity = .resize
        layer?.magnificationFilter = .linear
        alphaMask = [UInt8](repeating: 255, count: maskDimension * maskDimension)
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        wantsLayer = true
    }

    override var isOpaque: Bool { false }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    /// 透明或空白像素不接收事件，点击直接落到下面的桌面。
    override func hitTest(_ point: NSPoint) -> NSView? {
        guard forwardsInput else { return nil }
        guard bounds.contains(point) else { return nil }
        guard let alpha = alpha(at: point), alpha > 8 else { return nil }
        return super.hitTest(point)
    }

    func display(_ image: CGImage) {
        layer?.contents = image
        maskFrameCounter += 1
        // 透明度掩码每 20 帧重建一次即可。
        if maskFrameCounter % 20 == 1 {
            rebuildAlphaMask(from: image)
        }
    }

    func setWindowOnlyStyle(_ windowOnly: Bool) {
        layer?.backgroundColor = windowOnly ? NSColor.clear.cgColor : NSColor.black.cgColor
    }

    private func alpha(at point: NSPoint) -> UInt8? {
        guard alphaMask.count == maskDimension * maskDimension else { return nil }
        let size = bounds.size
        guard size.width > 0, size.height > 0 else { return nil }
        let normalizedX = CGFloat(point.x) / size.width
        let normalizedY = CGFloat(point.y) / size.height
        let column = min(maskDimension - 1, max(0, Int(normalizedX * CGFloat(maskDimension))))
        let row = min(maskDimension - 1, max(0, Int((1 - normalizedY) * CGFloat(maskDimension))))
        return alphaMask[row * maskDimension + column]
    }

    private func rebuildAlphaMask(from image: CGImage) {
        let dimension = maskDimension
        var pixels = [UInt8](repeating: 0, count: dimension * dimension * 4)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        pixels.withUnsafeMutableBytes { raw -> Void in
            guard let base = raw.baseAddress else { return }
            guard let context = CGContext(
                data: base,
                width: dimension,
                height: dimension,
                bitsPerComponent: 8,
                bytesPerRow: dimension * 4,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            ) else { return }
            context.interpolationQuality = .low
            context.draw(image, in: CGRect(x: 0, y: 0, width: dimension, height: dimension))
        }
        var mask = [UInt8](repeating: 255, count: dimension * dimension)
        for index in 0..<(dimension * dimension) {
            mask[index] = pixels[index * 4 + 3]
        }
        alphaMask = mask
    }

    // MARK: 事件

    override func updateTrackingAreas() {
        if let trackingArea {
            removeTrackingArea(trackingArea)
        }
        let options: NSTrackingArea.Options = [.mouseMoved, .activeInKeyWindow, .inVisibleRect, .mouseEnteredAndExited]
        let area = NSTrackingArea(rect: bounds, options: options, owner: self, userInfo: nil)
        addTrackingArea(area)
        trackingArea = area
        super.updateTrackingAreas()
    }

    private func normalized(_ event: NSEvent) -> (UInt16, UInt16) {
        let point = convert(event.locationInWindow, from: nil)
        let size = bounds.size
        guard size.width > 0, size.height > 0 else { return (0, 0) }
        let x = min(max(point.x / size.width, 0), 1)
        let y = min(max(1 - point.y / size.height, 0), 1)
        return (UInt16(x * 65535), UInt16(y * 65535))
    }

    override func mouseMoved(with event: NSEvent) {
        guard forwardsInput else { return }
        let (x, y) = normalized(event)
        onMouseMove?(x, y)
    }

    override func mouseDragged(with event: NSEvent) {
        mouseMoved(with: event)
    }

    override func rightMouseDragged(with event: NSEvent) {
        mouseMoved(with: event)
    }

    override func mouseDown(with event: NSEvent) {
        guard forwardsInput else { return }
        window?.makeFirstResponder(self)
        onMouseButton?(MouseButton.left.rawValue, true)
    }

    override func mouseUp(with event: NSEvent) {
        guard forwardsInput else { return }
        onMouseButton?(MouseButton.left.rawValue, false)
    }

    override func rightMouseDown(with event: NSEvent) {
        guard forwardsInput else { return }
        onMouseButton?(MouseButton.right.rawValue, true)
    }

    override func rightMouseUp(with event: NSEvent) {
        guard forwardsInput else { return }
        onMouseButton?(MouseButton.right.rawValue, false)
    }

    override func otherMouseDown(with event: NSEvent) {
        guard forwardsInput else { return }
        onMouseButton?(MouseButton.middle.rawValue, true)
    }

    override func otherMouseUp(with event: NSEvent) {
        guard forwardsInput else { return }
        onMouseButton?(MouseButton.middle.rawValue, false)
    }

    override func scrollWheel(with event: NSEvent) {
        guard forwardsInput else { return }
        // macOS 的滚动量以点为单位，Windows 一格是 120，这里放大后取整。
        let scale: CGFloat = event.hasPreciseScrollingDeltas ? 3 : 12
        let dx = clampToInt16(event.scrollingDeltaX * scale)
        let dy = clampToInt16(event.scrollingDeltaY * scale)
        if dx != 0 || dy != 0 {
            onWheel?(dx, dy)
        }
    }

    private func clampToInt16(_ value: CGFloat) -> Int16 {
        let rounded = Int(value.rounded())
        return Int16(max(Int(Int16.min), min(Int(Int16.max), rounded)))
    }

    private func modifierBits(_ event: NSEvent) -> UInt8 {
        var bits: UInt8 = 0
        let flags = event.modifierFlags
        if flags.contains(.shift) { bits |= InputModifiers.shift.rawValue }
        if flags.contains(.control) { bits |= InputModifiers.control.rawValue }
        if flags.contains(.option) { bits |= InputModifiers.alt.rawValue }
        if flags.contains(.command) { bits |= InputModifiers.meta.rawValue }
        return bits
    }

    override func keyDown(with event: NSEvent) {
        guard forwardsInput else {
            if event.keyCode == 53 { onCloseRequest?() }
            return
        }
        guard let vk = KeyMapping.windowsVK(fromMacKeyCode: event.keyCode) else { return }
        onKey?(vk, true, modifierBits(event))
    }

    override func keyUp(with event: NSEvent) {
        guard forwardsInput else { return }
        guard let vk = KeyMapping.windowsVK(fromMacKeyCode: event.keyCode) else { return }
        onKey?(vk, false, modifierBits(event))
    }

    override func flagsChanged(with event: NSEvent) {
        guard forwardsInput else { return }
        onKey?(0, false, modifierBits(event))
    }
}

/// 无边框镜像窗口：展示解码画面，可整屏或只显示一个窗口的大小。
final class MirrorWindowController {
    private let window: NSWindow
    private let contentView: MirrorContentView
    private var windowOnly = false
    private var currentSize: CGSize = .zero

    var onMouseMove: ((UInt16, UInt16) -> Void)? {
        get { contentView.onMouseMove }
        set { contentView.onMouseMove = newValue }
    }
    var onMouseButton: ((UInt8, Bool) -> Void)? {
        get { contentView.onMouseButton }
        set { contentView.onMouseButton = newValue }
    }
    var onWheel: ((Int16, Int16) -> Void)? {
        get { contentView.onWheel }
        set { contentView.onWheel = newValue }
    }
    var onKey: ((UInt16, Bool, UInt8) -> Void)? {
        get { contentView.onKey }
        set { contentView.onKey = newValue }
    }
    var onCloseRequest: (() -> Void)? {
        get { contentView.onCloseRequest }
        set { contentView.onCloseRequest = newValue }
    }

    init(title: String) {
        let frame = NSRect(x: 0, y: 0, width: 960, height: 540)
        contentView = MirrorContentView(frame: frame)
        window = NSWindow(
            contentRect: frame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.title = title
        window.isOpaque = false
        window.backgroundColor = .clear
        window.hasShadow = true
        window.level = .floating
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        window.isMovableByWindowBackground = true
        window.contentView = contentView
        // 默认不接收鼠标：只有开启反向操控后才接管点击。
        window.ignoresMouseEvents = true
    }

    var isVisible: Bool { window.isVisible }

    func show() {
        if let screen = NSScreen.main {
            let visible = screen.visibleFrame
            let width = min(visible.width * 0.7, 1280)
            let height = width * 9 / 16
            let originX = visible.midX - width / 2
            let originY = visible.midY - height / 2
            window.setFrame(NSRect(x: originX, y: originY, width: width, height: height), display: true)
        }
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(contentView)
    }

    func close() {
        window.orderOut(nil)
    }

    /// 是否为"仅窗口"模式（窗口大小贴合内容，背景透明）。
    func setWindowOnly(_ enabled: Bool) {
        windowOnly = enabled
        contentView.setWindowOnlyStyle(enabled)
        window.backgroundColor = enabled ? .clear : .black
    }

    /// 反向操控开关；关闭时整窗穿透，点击落到下面的桌面。
    func setReverseControl(_ enabled: Bool) {
        contentView.forwardsInput = enabled
        window.ignoresMouseEvents = !enabled
        if enabled {
            window.makeFirstResponder(contentView)
        }
    }

    /// 展示一帧解码画面；`size` 为像素尺寸。
    func present(image: CGImage, pixelSize: CGSize) {
        let pointSize = convertToPoints(pixelSize)
        if pointSize != currentSize {
            currentSize = pointSize
            if windowOnly {
                // 仅窗口模式：窗口直接贴合内容大小。
                window.setContentSize(pointSize)
            } else {
                // 全局投屏：保持宽高比缩放到屏幕内。
                let screenFrame = (window.screen ?? NSScreen.main)?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 720)
                let scale = min(screenFrame.width * 0.9 / pointSize.width, screenFrame.height * 0.9 / pointSize.height, 1)
                let fitted = CGSize(width: pointSize.width * scale, height: pointSize.height * scale)
                var frame = window.frame
                frame.size = fitted
                window.setFrame(frame, display: true)
            }
        }
        contentView.display(image)
    }

    private func convertToPoints(_ pixelSize: CGSize) -> CGSize {
        let scale = window.backingScaleFactor > 0 ? window.backingScaleFactor : 1
        return CGSize(width: pixelSize.width / scale, height: pixelSize.height / scale)
    }
}
