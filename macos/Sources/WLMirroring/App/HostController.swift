import AppKit
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation

/// 投屏端设置（值语义，便于跨线程传递）。
struct HostSettings {
    var deviceName: String = "Mac"
    var transport: TransportMode = .auto
    var quality: QualityPreset = .balanced
    var bitrateKbps: UInt32 = 8_000
    var fps: Int = 60
    var scalePermille: UInt16 = 1_000
    var mode: CaptureMode = .fullDesktop
    var displayId: CGDirectDisplayID = CGMainDisplayID()
    var windowId: CGWindowID = 0
    var allowReverseControl = false
    var listenPort: UInt16 = 47_800
    /// 为空时用广播地址自动发现显示端。
    var targetAddress: String = ""
    /// 是否需要先创建扩展显示器。
    var extendedDisplayPixelWidth: Int = 1_920
    var extendedDisplayPixelHeight: Int = 1_080
    var extendedDisplayRefreshHz: Double = 60
}

/// 投屏端流水线：采集 -> 编码 -> 传输，并处理反向操控注入。
final class HostController {
    enum Event {
        case listening(UInt16)
        case connected(peerName: String, sas: String)
        case disconnected(reason: String)
        case stats(fps: Double, kbps: UInt32, rttMs: UInt16, lossPermille: UInt16, dropped: UInt32)
        case encoder(hardware: Bool, width: Int, height: Int)
        case virtualDisplay(supported: Bool, message: String)
        case error(String)
    }

    var onEvent: ((Event) -> Void)?

    private let queue = DispatchQueue(label: "wl.host", qos: .userInitiated)
    private let stateLock = NSLock()
    private var settings: HostSettings
    private var stopRequested = false
    private var restartPipeline = false
    private var pipelineError: String?

    private var capture: ScreenCaptureEngine?
    private var encoder: H264Encoder?
    private var virtualDisplay: VirtualDisplay?
    private var session: WLSession?
    private var pendingSource: CaptureSource?
    private var encoderDimensions = (width: 0, height: 0)

    private let frameLock = NSLock()
    private var pendingFrames: [(data: Data, keyframe: Bool)] = []
    private var pendingWindowList: [WindowInfo]?

    private var framesInWindow: UInt32 = 0
    private var fpsWindowStart = Date()
    private var lastReport = Date()

    init(settings: HostSettings) {
        self.settings = settings
    }

    // MARK: 生命周期

    func start() {
        stateLock.lock()
        stopRequested = false
        stateLock.unlock()
        queue.async { [weak self] in
            self?.run()
        }
    }

    func stop() {
        stateLock.lock()
        stopRequested = true
        stateLock.unlock()
        session?.shutdown(reason: "投屏端停止了投屏")
    }

    /// 运行中修改设置：影响码率/帧率的直接热更新，影响采集源的会重建流水线。
    func update(_ newSettings: HostSettings) {
        stateLock.lock()
        let previous = settings
        settings = newSettings
        stateLock.unlock()

        encoder?.updateBitrate(newSettings.bitrateKbps)
        encoder?.updateFrameRate(newSettings.fps)
        session?.setTargetKbps(newSettings.bitrateKbps)

        if let session {
            session.send(control: .videoConfig(VideoConfig(
                preset: newSettings.quality.rawValue,
                maxBitrateKbps: newSettings.bitrateKbps,
                maxFps: UInt16(clamping: newSettings.fps),
                scalePermille: newSettings.scalePermille,
                codec: MediaWire.codecH264
            )))
            session.send(control: .reverseControl(enabled: newSettings.allowReverseControl))
            session.send(control: .setMode(
                mode: newSettings.mode.rawValue,
                windowId: UInt64(newSettings.windowId),
                displayIndex: 0
            ))
        }

        let sourceChanged = previous.mode != newSettings.mode
            || previous.displayId != newSettings.displayId
            || previous.windowId != newSettings.windowId
            || previous.scalePermille != newSettings.scalePermille
            || previous.fps != newSettings.fps
        if sourceChanged {
            stateLock.lock()
            restartPipeline = true
            stateLock.unlock()
        }
    }

    func requestKeyframe() {
        encoder?.requestKeyframe()
    }

    /// 由界面刷新后推送窗口列表给显示端。
    func sendWindowList(_ windows: [WindowInfo]) {
        frameLock.lock()
        pendingWindowList = windows
        frameLock.unlock()
    }

    // MARK: 主循环

    private func run() {
        while !isStopped {
            if !startPipeline() {
                sleepMilliseconds(500)
                continue
            }
            runSession()
            stopPipeline()
            sleepMilliseconds(300)
        }
        stopPipeline()
        onEvent?(.disconnected(reason: "已停止"))
    }

    private var isStopped: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return stopRequested
    }

    private func currentSettings() -> HostSettings {
        stateLock.lock()
        defer { stateLock.unlock() }
        return settings
    }

    private func takeRestartFlag() -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        let value = restartPipeline
        restartPipeline = false
        return value
    }

    private func sleepMilliseconds(_ milliseconds: UInt32) {
        usleep(milliseconds * 1_000)
    }

    // MARK: 采集 + 编码

    private func startPipeline() -> Bool {
        let settings = currentSettings()

        // 扩展显示器模式：先创建虚拟屏幕，再采集它。
        var displayId = settings.displayId
        if settings.mode == .extendedDisplay {
            let virtual = VirtualDisplay()
            if VirtualDisplay.isSupported {
                do {
                    displayId = try virtual.create(VirtualDisplay.Spec(
                        name: "WL 扩展显示器",
                        pixelWidth: settings.extendedDisplayPixelWidth,
                        pixelHeight: settings.extendedDisplayPixelHeight,
                        refreshHz: settings.extendedDisplayRefreshHz,
                        hiDPI: true
                    ))
                    virtualDisplay = virtual
                    onEvent?(.virtualDisplay(supported: true, message: "已创建扩展显示器"))
                } catch {
                    onEvent?(.virtualDisplay(supported: false, message: "创建扩展显示器失败：\(error)"))
                    return false
                }
            } else {
                let missing = VirtualDisplay.missingClasses.joined(separator: ", ")
                onEvent?(.virtualDisplay(supported: false, message: "当前系统缺少 \(missing)，无法创建扩展显示器"))
                return false
            }
        }

        let source: CaptureSource
        let pixelWidth: Int
        let pixelHeight: Int
        switch settings.mode {
        case .window:
            let bounds = HostController.windowBounds(id: settings.windowId)
            let windowScale = NSScreen.main?.backingScaleFactor ?? 2
            source = .window(settings.windowId)
            pixelWidth = max(16, Int((bounds?.width ?? 1280) * windowScale))
            pixelHeight = max(16, Int((bounds?.height ?? 720) * windowScale))
        case .fullDesktop, .extendedDisplay:
            let mode = CGDisplayCopyDisplayMode(displayId)
            let width = mode?.pixelWidth ?? CGDisplayPixelsWide(displayId)
            let height = mode?.pixelHeight ?? CGDisplayPixelsHigh(displayId)
            source = .display(displayId)
            pixelWidth = max(16, width)
            pixelHeight = max(16, height)
        }

        let scale = Double(max(100, min(2_000, Int(settings.scalePermille)))) / 1000.0
        let targetWidth = max(16, Int(Double(pixelWidth) * scale)) & ~1
        let targetHeight = max(16, Int(Double(pixelHeight) * scale)) & ~1

        let engine = ScreenCaptureEngine()
        engine.onFrame = { [weak self] sampleBuffer in
            self?.handleCapturedFrame(sampleBuffer)
        }
        engine.onError = { [weak self] error in
            self?.onEvent?(.error("采集错误：\(error)"))
        }
        capture = engine
        pendingSource = source

        return startCaptureAndEncoder(width: targetWidth, height: targetHeight)
    }

    /// 采集启动是 async 的，用信号量把它桥接回同步循环。
    private func startCaptureAndEncoder(width: Int, height: Int) -> Bool {
        let settings = currentSettings()
        guard let source = pendingSource else {
            onEvent?(.error("采集源无效"))
            return false
        }

        stateLock.lock()
        pipelineError = nil
        stateLock.unlock()

        let configuration = ScreenCaptureEngine.Settings(
            width: width,
            height: height,
            fps: settings.fps,
            showsCursor: true
        )
        do {
            let encoder = try H264Encoder(configuration: H264Encoder.Configuration(
                width: width,
                height: height,
                fps: settings.fps,
                bitrateKbps: settings.bitrateKbps,
                keyframeIntervalSeconds: 2
            ))
            encoder.onEncodedFrame = { [weak self] data, keyframe in
                self?.enqueueEncodedFrame(data: data, keyframe: keyframe)
            }
            encoder.onError = { [weak self] message in
                self?.onEvent?(.error(message))
            }
            self.encoder = encoder
            encoderDimensions = (width: width, height: height)
            onEvent?(.encoder(hardware: encoder.isHardwareAccelerated, width: width, height: height))
        } catch {
            onEvent?(.error("创建编码器失败：\(error)"))
            return false
        }

        guard let capture else { return false }
        let semaphore = DispatchSemaphore(value: 0)
        let engine = capture
        Task { [weak self] in
            defer { semaphore.signal() }
            do {
                try await engine.start(source: source, settings: configuration)
            } catch {
                guard let self else { return }
                self.stateLock.lock()
                self.pipelineError = "启动采集失败：\(error)"
                self.stateLock.unlock()
            }
        }
        semaphore.wait()

        stateLock.lock()
        let failure = pipelineError
        stateLock.unlock()
        if let failure {
            onEvent?(.error(failure))
            return false
        }
        return true
    }

    private func stopPipeline() {
        encoder?.invalidate()
        encoder = nil
        let engine = capture
        capture = nil
        if let engine {
            let semaphore = DispatchSemaphore(value: 0)
            Task {
                await engine.stop()
                semaphore.signal()
            }
            _ = semaphore.wait(timeout: .now() + 2)
        }
        virtualDisplay?.destroy()
        virtualDisplay = nil
        frameLock.lock()
        pendingFrames.removeAll()
        frameLock.unlock()
    }

    private func handleCapturedFrame(_ sampleBuffer: CMSampleBuffer) {
        guard let pixelBuffer = ScreenCaptureEngine.pixelBuffer(from: sampleBuffer) else { return }
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        guard width >= 16, height >= 16 else { return }
        if encoder == nil || encoderDimensions != (width, height) {
            // 尺寸变化需要重建编码器。
            let settings = currentSettings()
            do {
                let encoder = try H264Encoder(configuration: H264Encoder.Configuration(
                    width: width,
                    height: height,
                    fps: settings.fps,
                    bitrateKbps: settings.bitrateKbps,
                    keyframeIntervalSeconds: 2
                ))
                encoder.onEncodedFrame = { [weak self] data, keyframe in
                    self?.enqueueEncodedFrame(data: data, keyframe: keyframe)
                }
                encoder.onError = { [weak self] message in
                    self?.onEvent?(.error(message))
                }
                self.encoder?.invalidate()
                self.encoder = encoder
                encoderDimensions = (width, height)
                onEvent?(.encoder(hardware: encoder.isHardwareAccelerated, width: width, height: height))
            } catch {
                onEvent?(.error("重建编码器失败：\(error)"))
                return
            }
        }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        encoder?.encode(pixelBuffer, presentationTimeStamp: CMTimeGetSeconds(pts).isFinite ? pts : CMClockGetTime(CMClockGetHostTimeClock()))
    }

    private func enqueueEncodedFrame(data: Data, keyframe: Bool) {
        frameLock.lock()
        // 积压过多时丢最旧的帧，避免延迟累积。
        if pendingFrames.count > 8 {
            pendingFrames.removeFirst(pendingFrames.count - 8)
        }
        pendingFrames.append((data: data, keyframe: keyframe))
        frameLock.unlock()
    }

    // MARK: 会话

    private func runSession() {
        let settings = currentSettings()
        var io: PacketIO
        do {
            io = try PacketIO(bindPort: settings.listenPort)
        } catch {
            onEvent?(.error("\(error)"))
            return
        }
        onEvent?(.listening(io.localPort))

        let initialPeer: Endpoint
        if let explicit = Endpoint.parse(settings.targetAddress), !settings.targetAddress.isEmpty {
            initialPeer = Endpoint(address: explicit.address, port: explicit.port == 0 ? settings.listenPort : explicit.port)
        } else if let broadcast = Endpoint.broadcast(port: settings.listenPort) {
            initialPeer = broadcast
        } else {
            onEvent?(.error("无法构造广播地址"))
            return
        }

        let identity = Identity()
        var caps: Capabilities = [
            .hardwareH264,
            .windowMode,
            .inputInjection,
            .cursorOverlay,
            .uhd4K
        ]
        if VirtualDisplay.isSupported {
            caps.insert(.virtualDisplay)
        }
        let config = HandshakeConfig.sender(
            deviceName: settings.deviceName,
            capabilities: caps,
            transport: settings.transport,
            timeout: 3
        )

        let result: HandshakeResult
        do {
            result = try Handshake.perform(
                io: io,
                identity: identity,
                config: config,
                initialPeer: initialPeer,
                confirm: { _ in true }
            )
        } catch {
            onEvent?(.disconnected(reason: "\(error)"))
            return
        }

        onEvent?(.connected(peerName: result.peer.name, sas: result.peer.sas))
        let session = WLSession(io: result.io, keys: result.keys, sessionId: result.sessionId)
        self.session = session
        session.setTargetKbps(settings.bitrateKbps)
        session.send(control: .videoConfig(VideoConfig(
            preset: settings.quality.rawValue,
            maxBitrateKbps: settings.bitrateKbps,
            maxFps: UInt16(clamping: settings.fps),
            scalePermille: settings.scalePermille,
            codec: MediaWire.codecH264
        )))
        session.send(control: .reverseControl(enabled: settings.allowReverseControl))
        session.send(control: .setMode(
            mode: settings.mode.rawValue,
            windowId: UInt64(settings.windowId),
            displayIndex: 0
        ))

        let injector = InputInjector(target: injectionTarget())
        lastReport = Date()
        framesInWindow = 0
        fpsWindowStart = Date()
        var lastDisplayInfo = (0, 0)
        var lastWindowListAt = Date.distantPast

        while !isStopped {
            if takeRestartFlag() {
                session.shutdown(reason: "投屏参数已更改")
                break
            }
            let current = currentSettings()
            injector.target = injectionTarget()

            for event in session.pollEvents() {
                switch event {
                case .input(let inputEvent):
                    if current.allowReverseControl {
                        injector.inject(inputEvent)
                    }
                case .control(.stop(let reason)):
                    onEvent?(.disconnected(reason: reason))
                    session.shutdown(reason: "显示端结束了投屏")
                    self.session = nil
                    return
                case .closed(let reason):
                    onEvent?(.disconnected(reason: reason))
                    self.session = nil
                    return
                case .control(.requestKeyframe):
                    encoder?.requestKeyframe()
                case .feedback(let feedback):
                    // 显示端报告丢包时立刻补一个关键帧，画面更快恢复。
                    if feedback.lossPermille > 80 {
                        encoder?.requestKeyframe()
                    }
                default:
                    break
                }
            }

            var frames: [(data: Data, keyframe: Bool)] = []
            frameLock.lock()
            frames = pendingFrames
            pendingFrames.removeAll()
            let windowList = pendingWindowList
            pendingWindowList = nil
            frameLock.unlock()

            for frame in frames {
                session.sendFrame(
                    stream: .video,
                    codec: MediaWire.codecH264,
                    keyframe: frame.keyframe,
                    data: [UInt8](frame.data)
                )
                framesInWindow += 1
            }

            if let windowList, Date().timeIntervalSince(lastWindowListAt) >= 1.0 {
                lastWindowListAt = Date()
                session.send(control: .windowList(windowList))
            }

            if encoderDimensions != lastDisplayInfo, encoderDimensions.width > 0 {
                lastDisplayInfo = encoderDimensions
                session.send(control: .displayInfo(
                    count: 1,
                    width: UInt16(clamping: encoderDimensions.width),
                    height: UInt16(clamping: encoderDimensions.height),
                    scalePermille: current.scalePermille,
                    refreshHz: UInt16(clamping: current.fps)
                ))
            }

            if Date().timeIntervalSince(lastReport) >= 0.5 {
                lastReport = Date()
                let elapsed = max(Date().timeIntervalSince(fpsWindowStart), 0.001)
                let fps = Double(framesInWindow) / elapsed
                framesInWindow = 0
                fpsWindowStart = Date()
                let stats = session.statistics
                onEvent?(.stats(
                    fps: fps,
                    kbps: stats.recvKbps,
                    rttMs: stats.rttMs,
                    lossPermille: stats.lossPermille,
                    dropped: stats.framesDropped
                ))
            }

            session.tick()
            usleep(1_000)
        }
        session.shutdown(reason: "投屏端停止了投屏")
        self.session = nil
    }

    /// 反向操控的坐标映射目标（被投屏内容在桌面上的区域）。
    private func injectionTarget() -> CGRect {
        let settings = currentSettings()
        switch settings.mode {
        case .window:
            if let bounds = HostController.windowBounds(id: settings.windowId) {
                return bounds
            }
            return .zero
        case .fullDesktop:
            return CGDisplayBounds(settings.displayId)
        case .extendedDisplay:
            return CGDisplayBounds(virtualDisplay?.displayID ?? settings.displayId)
        }
    }

    /// 通过窗口服务查询窗口在屏幕上的位置。
    static func windowBounds(id: CGWindowID) -> CGRect? {
        guard id != 0 else { return nil }
        let options: CGWindowListOption = [.optionIncludingWindow]
        guard let list = CGWindowListCopyWindowInfo(options, id) as? [[String: Any]] else {
            return nil
        }
        for entry in list {
            guard let number = entry[kCGWindowNumber as String] as? NSNumber,
                  number.uint32Value == id else { continue }
            guard let boundsDict = entry[kCGWindowBounds as String] as? [String: Any] else { continue }
            let rect = CGRect(
                x: (boundsDict["X"] as? NSNumber)?.doubleValue ?? 0,
                y: (boundsDict["Y"] as? NSNumber)?.doubleValue ?? 0,
                width: (boundsDict["Width"] as? NSNumber)?.doubleValue ?? 0,
                height: (boundsDict["Height"] as? NSNumber)?.doubleValue ?? 0
            )
            return rect.width > 1 && rect.height > 1 ? rect : nil
        }
        return nil
    }
}
