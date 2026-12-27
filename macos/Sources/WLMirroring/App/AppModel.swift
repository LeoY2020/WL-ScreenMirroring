import AppKit
import Combine
import CoreGraphics
import Foundation

/// 界面上展示的实时指标。
struct StatsSnapshot {
    var fps: Double = 0
    var kbps: UInt32 = 0
    var rttMs: UInt16 = 0
    var lossPermille: UInt16 = 0
    var dropped: UInt32 = 0
    var decodeMs: Double = 0
}

struct PairingRequest: Identifiable {
    let id = UUID()
    var peerName: String
    var sas: String
}

/// 应用状态：把界面设置翻译成投屏端/显示端配置并收集事件。
final class AppModel: ObservableObject {
    // 传输与画质
    @Published var transport: TransportMode = .auto
    @Published var quality: QualityPreset = .balanced
    @Published var bitrateKbps: Int = 8_000
    @Published var fps: Int = 60
    @Published var mode: CaptureMode = .fullDesktop
    @Published var allowReverseControl = false
    @Published var listenPort: Int = 47_800
    @Published var targetAddress: String = ""
    @Published var selectedDisplayId: CGDirectDisplayID = CGMainDisplayID()
    @Published var selectedWindowId: CGWindowID = 0

    // 可选项
    @Published var displays: [CaptureDisplay] = []
    @Published var windows: [CaptureWindowSummary] = []

    // 投屏端状态
    @Published var hostRunning = false
    @Published var hostStatus = "未开始"
    @Published var peerSummary: String?
    @Published var encoderInfo = "等待开始"
    @Published var hostStats = StatsSnapshot()

    // 显示端状态
    @Published var viewerRunning = false
    @Published var viewerStatus = "未启动"
    @Published var pairingRequest: PairingRequest?
    @Published var reverseControlActive = false
    @Published var viewerStats = StatsSnapshot()

    // 权限与能力
    @Published var screenPermission = ScreenCaptureEngine.hasPermission
    @Published var accessibilityPermission = InputInjector.hasAccessibilityPermission
    @Published var virtualDisplaySupported = VirtualDisplay.isSupported
    @Published var noticeMessage: String?
    @Published var logLines: [String] = []

    private var host: HostController?
    private var viewer: ViewerController?

    private var displayRefreshTimer: Timer?

    init() {
        appendLog("WL 投屏已启动，双端配对码需一致")
        refreshPermissions()
        refreshSources()
        displayRefreshTimer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            self?.refreshSources()
        }
    }

    deinit {
        displayRefreshTimer?.invalidate()
    }

    // MARK: 权限与源

    func refreshPermissions() {
        screenPermission = ScreenCaptureEngine.hasPermission
        accessibilityPermission = InputInjector.hasAccessibilityPermission
        virtualDisplaySupported = VirtualDisplay.isSupported
    }

    func requestScreenPermission() {
        ScreenCaptureEngine.requestPermission()
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            self?.refreshPermissions()
        }
    }

    func requestAccessibilityPermission() {
        InputInjector.requestAccessibilityPermission()
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            self?.refreshPermissions()
        }
    }

    func refreshSources() {
        Task { [weak self] in
            guard let self else { return }
            do {
                let displays = try await ScreenCaptureEngine.listDisplays()
                let windows = (try? await ScreenCaptureEngine.listWindows()) ?? []
                DispatchQueue.main.async {
                    self.displays = displays
                    self.windows = windows
                    if !displays.contains(where: { $0.id == self.selectedDisplayId }), let first = displays.first {
                        self.selectedDisplayId = first.id
                    }
                    self.pushWindowList()
                }
            } catch {
                DispatchQueue.main.async {
                    self.noticeMessage = "无法枚举采集源：\(error)"
                }
            }
        }
    }

    private func pushWindowList() {
        let list = windows.map { window in
            WindowInfo(
                id: UInt64(window.id),
                x: 0,
                y: 0,
                width: UInt16(clamping: window.width),
                height: UInt16(clamping: window.height),
                pid: UInt32(clamping: Int(window.pid)),
                visible: true,
                title: window.title
            )
        }
        host?.sendWindowList(list)
    }

    // MARK: 设置变更

    var currentHostSettings: HostSettings {
        var settings = HostSettings()
        settings.deviceName = Host.current().localizedName ?? "Mac"
        settings.transport = transport
        settings.quality = quality
        settings.bitrateKbps = UInt32(max(500, bitrateKbps))
        settings.fps = max(15, min(120, fps))
        settings.scalePermille = quality == .custom ? 1_000 : quality.defaults.scalePermille
        settings.mode = mode
        settings.displayId = selectedDisplayId
        settings.windowId = selectedWindowId
        settings.allowReverseControl = allowReverseControl
        settings.listenPort = UInt16(clamping: max(1_024, min(65_535, listenPort)))
        settings.targetAddress = targetAddress
        return settings
    }

    func applyQuality(_ preset: QualityPreset) {
        quality = preset
        let defaults = preset.defaults
        bitrateKbps = Int(defaults.bitrateKbps)
        fps = Int(defaults.fps)
        pushHostUpdate()
    }

    func pushHostUpdate() {
        guard let host, hostRunning else { return }
        host.update(currentHostSettings)
    }

    // MARK: 投屏端

    func startHosting() {
        guard !hostRunning else { return }
        guard ScreenCaptureEngine.hasPermission else {
            screenPermission = false
            noticeMessage = "需要屏幕录制权限才能开始投屏"
            return
        }
        let settings = currentHostSettings
        let controller = HostController(settings: settings)
        controller.onEvent = { [weak self] event in
            DispatchQueue.main.async {
                self?.handleHostEvent(event)
            }
        }
        host = controller
        hostRunning = true
        hostStatus = "正在搜索显示端…"
        peerSummary = nil
        pushWindowList()
        controller.start()
        appendLog("开始投屏：\(mode.label)，\(bitrateKbps) kbps / \(fps) fps")
    }

    func stopHosting() {
        host?.stop()
        host = nil
        hostRunning = false
        hostStatus = "未开始"
        peerSummary = nil
        hostStats = StatsSnapshot()
        appendLog("已停止投屏")
    }

    private func handleHostEvent(_ event: HostController.Event) {
        switch event {
        case .listening(let port):
            hostStatus = "正在搜索显示端（端口 \(port)）"
        case .connected(let peerName, let sas):
            hostStatus = "已连接"
            peerSummary = "\(peerName) · 配对码 \(sas)"
            appendLog("已连接显示端 \(peerName)，配对码 \(sas)")
        case .disconnected(let reason):
            hostStatus = "已断开：\(reason)"
            peerSummary = nil
            appendLog("投屏连接结束：\(reason)")
        case .stats(let fps, let kbps, let rttMs, let lossPermille, let dropped):
            hostStats.fps = fps
            hostStats.kbps = kbps
            hostStats.rttMs = rttMs
            hostStats.lossPermille = lossPermille
            hostStats.dropped = dropped
        case .encoder(let hardware, let width, let height):
            encoderInfo = "\(hardware ? "硬件" : "软件")编码 · \(width)×\(height)"
        case .virtualDisplay(let supported, let message):
            virtualDisplaySupported = supported
            noticeMessage = message
            appendLog(message)
        case .error(let message):
            hostStatus = "错误：\(message)"
            appendLog(message)
        }
    }

    // MARK: 显示端

    func startViewing() {
        guard !viewerRunning else { return }
        var settings = ViewerSettings()
        settings.deviceName = Host.current().localizedName ?? "Mac"
        settings.listenPort = UInt16(clamping: max(1_024, min(65_535, listenPort)))
        settings.autoAccept = false
        let controller = ViewerController(settings: settings)
        controller.onEvent = { [weak self] event in
            DispatchQueue.main.async {
                self?.handleViewerEvent(event)
            }
        }
        viewer = controller
        viewerRunning = true
        viewerStatus = "等待投屏端连接…"
        controller.start()
        appendLog("显示端已启动，监听端口 \(settings.listenPort)")
    }

    func stopViewing() {
        viewer?.stop()
        viewer = nil
        viewerRunning = false
        viewerStatus = "未启动"
        pairingRequest = nil
        reverseControlActive = false
        viewerStats = StatsSnapshot()
        appendLog("已停止显示")
    }

    func acceptPairing() {
        viewer?.resolvePairing(true)
        pairingRequest = nil
    }

    func declinePairing() {
        viewer?.resolvePairing(false)
        pairingRequest = nil
    }

    private func handleViewerEvent(_ event: ViewerController.Event) {
        switch event {
        case .listening(let port):
            viewerStatus = "等待投屏端连接（端口 \(port)）"
        case .pairing(let peerName, let sas):
            pairingRequest = PairingRequest(peerName: peerName, sas: sas)
            viewerStatus = "\(peerName) 请求投屏"
        case .connected(let peerName):
            viewerStatus = "已连接到 \(peerName)"
            appendLog("已连接投屏端 \(peerName)")
        case .resolution(let width, let height):
            viewerStatus = "已连接 · \(width)×\(height)"
        case .stats(let fps, let kbps, let decodeMs):
            viewerStats.fps = fps
            viewerStats.kbps = kbps
            viewerStats.decodeMs = decodeMs
        case .reverseControl(let enabled):
            reverseControlActive = enabled
            appendLog(enabled ? "投屏端已允许反向操控" : "投屏端关闭了反向操控")
        case .windowMode(let windowOnly):
            appendLog(windowOnly ? "切换为仅窗口模式" : "切换为全屏镜像")
        case .closed(let reason):
            viewerStatus = "已结束：\(reason)"
            viewerRunning = false
            viewer = nil
            reverseControlActive = false
            appendLog("显示端结束：\(reason)")
        case .error(let message):
            viewerStatus = "错误：\(message)"
            appendLog(message)
        }
    }

    // MARK: 日志

    func appendLog(_ line: String) {
        let stamp = DateFormatter.localizedString(from: Date(), dateStyle: .none, timeStyle: .medium)
        logLines.insert("[\(stamp)] \(line)", at: 0)
        if logLines.count > 60 {
            logLines.removeLast(logLines.count - 60)
        }
    }
}
