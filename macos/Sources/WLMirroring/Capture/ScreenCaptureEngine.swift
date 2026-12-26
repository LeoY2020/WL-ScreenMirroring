import AppKit
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// 可采集的显示器。
struct CaptureDisplay {
    var id: CGDirectDisplayID
    var name: String
    /// 像素宽高（已含 Retina 缩放）。
    var pixelWidth: Int
    var pixelHeight: Int
    var pointWidth: Int
    var pointHeight: Int
    var isPrimary: Bool
    var refreshHz: Double
}

/// 可采集的窗口。
struct CaptureWindowSummary {
    var id: CGWindowID
    var title: String
    var appName: String
    var pid: pid_t
    var width: Int
    var height: Int
}

enum CaptureSource {
    case display(CGDirectDisplayID)
    case window(CGWindowID)
}

enum CaptureError: Error, CustomStringConvertible {
    case permissionDenied
    case displayNotFound
    case windowNotFound
    case runtime(String)

    var description: String {
        switch self {
        case .permissionDenied: return "未获得屏幕录制权限，请在系统设置中授权"
        case .displayNotFound: return "找不到所选显示器"
        case .windowNotFound: return "找不到所选窗口"
        case .runtime(let message): return message
        }
    }
}

/// ScreenCaptureKit 封装：列显示器/窗口，并把 CMSampleBuffer 交给回调。
final class ScreenCaptureEngine: NSObject, SCStreamOutput, SCStreamDelegate {
    struct Settings {
        /// 输出像素宽度（需为偶数）。
        var width: Int
        /// 输出像素高度（需为偶数）。
        var height: Int
        var fps: Int
        var showsCursor: Bool
    }

    private var stream: SCStream?
    private let sampleQueue = DispatchQueue(label: "wl.capture.samples", qos: .userInitiated)
    private(set) var isRunning = false

    /// 采集到的画面（在 `wl.capture.samples` 队列回调）。
    var onFrame: ((CMSampleBuffer) -> Void)?
    var onError: ((Error) -> Void)?

    // MARK: 权限

    static var hasPermission: Bool { CGPreflightScreenCaptureAccess() }

    @discardableResult
    static func requestPermission() -> Bool { CGRequestScreenCaptureAccess() }

    // MARK: 枚举

    private static func localizedDisplayNames() -> [CGDirectDisplayID: String] {
        var names: [CGDirectDisplayID: String] = [:]
        for screen in NSScreen.screens {
            let key = NSDeviceDescriptionKey("NSScreenNumber")
            if let number = screen.deviceDescription[key] as? NSNumber {
                names[CGDirectDisplayID(number.uint32Value)] = screen.localizedName
            }
        }
        return names
    }

    static func listDisplays() async throws -> [CaptureDisplay] {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        let names = await MainActor.run { localizedDisplayNames() }
        let primary = CGMainDisplayID()
        var result: [CaptureDisplay] = []
        for (index, display) in content.displays.enumerated() {
            let id = display.displayID
            let mode = CGDisplayCopyDisplayMode(id)
            result.append(CaptureDisplay(
                id: id,
                name: names[id] ?? "显示器 \(index + 1)",
                pixelWidth: CGDisplayPixelsWide(id),
                pixelHeight: CGDisplayPixelsHigh(id),
                pointWidth: display.width,
                pointHeight: display.height,
                isPrimary: id == primary,
                refreshHz: Double(mode?.refreshRate ?? 60)
            ))
        }
        return result.sorted { lhs, rhs in
            if lhs.isPrimary != rhs.isPrimary { return lhs.isPrimary }
            return lhs.id < rhs.id
        }
    }

    static func listWindows() async throws -> [CaptureWindowSummary] {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        var result: [CaptureWindowSummary] = []
        for window in content.windows {
            guard let app = window.owningApplication else { continue }
            guard window.isOnScreen, window.windowLayer == 0 else { continue }
            let title = window.title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let frame = window.frame
            guard frame.width >= 64, frame.height >= 64 else { continue }
            result.append(CaptureWindowSummary(
                id: window.windowID,
                title: title.isEmpty ? app.applicationName : title,
                appName: app.applicationName,
                pid: app.processID,
                width: Int(frame.width),
                height: Int(frame.height)
            ))
        }
        return result.sorted { $0.title.localizedStandardCompare($1.title) == .orderedAscending }
    }

    // MARK: 采集

    func start(source: CaptureSource, settings: Settings) async throws {
        if isRunning {
            await stop()
        }
        guard ScreenCaptureEngine.hasPermission else {
            throw CaptureError.permissionDenied
        }
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)

        let filter: SCContentFilter
        switch source {
        case .display(let displayID):
            guard let display = content.displays.first(where: { $0.displayID == displayID }) else {
                throw CaptureError.displayNotFound
            }
            filter = SCContentFilter(display: display, excludingWindows: [])
        case .window(let windowID):
            guard let window = content.windows.first(where: { $0.windowID == windowID }) else {
                throw CaptureError.windowNotFound
            }
            filter = SCContentFilter(desktopIndependentWindow: window)
        }

        let configuration = SCStreamConfiguration()
        configuration.width = max(16, settings.width & ~1)
        configuration.height = max(16, settings.height & ~1)
        configuration.minimumFrameInterval = CMTime(
            value: 1,
            timescale: CMTimeScale(max(1, settings.fps))
        )
        configuration.pixelFormat = kCVPixelFormatType_32BGRA
        configuration.queueDepth = 6
        configuration.showsCursor = settings.showsCursor
        configuration.capturesAudio = false
        configuration.colorSpaceName = CGColorSpace.sRGB

        let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
        do {
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: sampleQueue)
            try await stream.startCapture()
        } catch {
            throw CaptureError.runtime("启动采集失败：\(error.localizedDescription)")
        }
        self.stream = stream
        isRunning = true
    }

    func stop() async {
        guard let stream else {
            isRunning = false
            return
        }
        self.stream = nil
        isRunning = false
        try? stream.removeStreamOutput(self, type: .screen)
        do {
            try await stream.stopCapture()
        } catch {
            // 停止失败不影响后续重新开始。
        }
    }

    /// 从 CMSampleBuffer 取出像素缓冲。
    static func pixelBuffer(from sampleBuffer: CMSampleBuffer) -> CVPixelBuffer? {
        CMSampleBufferGetImageBuffer(sampleBuffer)
    }

    // MARK: SCStreamOutput / SCStreamDelegate

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, CMSampleBufferIsValid(sampleBuffer) else { return }
        // 只处理完整帧，避免把被遮挡的残缺帧送去编码。
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
           let rawStatus = attachments.first?[SCStreamFrameInfo.status] as? Int,
           let status = SCFrameStatus(rawValue: rawStatus) {
            guard status == .complete else { return }
        }
        onFrame?(sampleBuffer)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        isRunning = false
        onError?(CaptureError.runtime("采集被中断：\(error.localizedDescription)"))
    }
}
