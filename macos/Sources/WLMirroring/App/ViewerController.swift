import AppKit
import CoreVideo
import Foundation

struct ViewerSettings {
    var deviceName: String = "Mac"
    var listenPort: UInt16 = 47_800
    var autoAccept = false
}

/// 显示端流水线：传输 -> 解码 -> 镜像窗口，并把输入回传给投屏端。
final class ViewerController {
    enum Event {
        case listening(UInt16)
        case pairing(peerName: String, sas: String)
        case connected(peerName: String)
        case resolution(width: Int, height: Int)
        case stats(fps: Double, kbps: UInt32, decodeMs: Double)
        case reverseControl(Bool)
        case windowMode(Bool)
        case closed(String)
        case error(String)
    }

    var onEvent: ((Event) -> Void)?

    private let queue = DispatchQueue(label: "wl.view", qos: .userInitiated)
    private let stateLock = NSLock()
    private var settings: ViewerSettings
    private var stopRequested = false
    private var session: WLSession?

    private let pairingLock = NSLock()
    private let pairingSemaphore = DispatchSemaphore(value: 0)
    private var pairingDecision: Bool?

    private var windowController: MirrorWindowController?
    private var decoder: H264Decoder?
    private var framesDecoded = 0
    private var fpsWindowStart = Date()
    private var lastDecodeMilliseconds: Double = 0
    private var lastReport = Date()

    init(settings: ViewerSettings) {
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
        session?.shutdown(reason: "显示端关闭了投屏")
    }

    /// 用户对配对请求的答复。
    func resolvePairing(_ accept: Bool) {
        pairingLock.lock()
        pairingDecision = accept
        pairingLock.unlock()
        pairingSemaphore.signal()
    }

    private var isStopped: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return stopRequested
    }

    private func currentSettings() -> ViewerSettings {
        stateLock.lock()
        defer { stateLock.unlock() }
        return settings
    }

    // MARK: 主流程

    private func run() {
        let settings = currentSettings()
        let io: PacketIO
        do {
            io = try PacketIO(bindPort: settings.listenPort)
        } catch {
            onEvent?(.error("\(error)"))
            return
        }
        onEvent?(.listening(io.localPort))

        let identity = Identity()
        let capabilities: Capabilities = [.hardwareH264, .windowMode, .inputInjection, .uhd4K]
        let config = HandshakeConfig.receiver(
            deviceName: settings.deviceName,
            capabilities: capabilities,
            timeout: 20
        )

        let result: HandshakeResult
        do {
            result = try Handshake.perform(
                io: io,
                identity: identity,
                config: config,
                initialPeer: Endpoint.any(port: settings.listenPort),
                confirm: { [weak self] peer in
                    self?.askUser(peer) ?? false
                }
            )
        } catch {
            onEvent?(.closed("配对失败：\(error)"))
            return
        }
        guard !isStopped else { return }

        onEvent?(.connected(peerName: result.peer.name))
        let session = WLSession(io: result.io, keys: result.keys, sessionId: result.sessionId)
        self.session = session

        let decoder = H264Decoder()
        decoder.onDecodedFrame = { [weak self] pixelBuffer in
            self?.present(pixelBuffer)
        }
        decoder.onError = { [weak self] message in
            self?.onEvent?(.error(message))
            self?.session?.send(control: .requestKeyframe)
        }
        self.decoder = decoder

        let mirror = onMain { () -> MirrorWindowController in
            let controller = MirrorWindowController(title: "\(result.peer.name) - WL 投屏")
            controller.onMouseMove = { [weak session] x, y in
                session?.send(input: .mouseMove(x: x, y: y))
            }
            controller.onMouseButton = { [weak session] button, down in
                session?.send(input: .mouseButton(button: button, down: down))
            }
            controller.onWheel = { [weak session] dx, dy in
                session?.send(input: .mouseWheel(dx: dx, dy: dy))
            }
            controller.onKey = { [weak session] vk, down, modifiers in
                guard vk != 0 else { return }
                session?.send(input: .key(vk: vk, down: down, modifiers: modifiers))
            }
            controller.onCloseRequest = { [weak self] in
                self?.stop()
            }
            controller.show()
            return controller
        }
        windowController = mirror
        onMain { mirror.setReverseControl(false) }

        framesDecoded = 0
        fpsWindowStart = Date()
        lastReport = Date()

        while !isStopped {
            for event in session.pollEvents() {
                switch event {
                case .video(let frame):
                    let started = Date()
                    decoder.decode(frame.data)
                    lastDecodeMilliseconds = Date().timeIntervalSince(started) * 1000
                    framesDecoded += 1
                case .control(.displayInfo(_, let width, let height, _, _)):
                    onEvent?(.resolution(width: Int(width), height: Int(height)))
                case .control(.reverseControl(let enabled)):
                    onMain { mirror.setReverseControl(enabled) }
                    onEvent?(.reverseControl(enabled))
                case .control(.setMode(let mode, _, _)):
                    let windowOnly = mode == CaptureMode.window.rawValue
                    onMain { mirror.setWindowOnly(windowOnly) }
                    onEvent?(.windowMode(windowOnly))
                case .control(.stop(let reason)):
                    onEvent?(.closed(reason))
                    session.shutdown(reason: "显示端结束了投屏")
                    cleanup()
                    return
                case .closed(let reason):
                    onEvent?(.closed(reason))
                    cleanup()
                    return
                default:
                    break
                }
            }

            if Date().timeIntervalSince(lastReport) >= 0.5 {
                lastReport = Date()
                let elapsed = max(Date().timeIntervalSince(fpsWindowStart), 0.001)
                let fps = Double(framesDecoded) / elapsed
                framesDecoded = 0
                fpsWindowStart = Date()
                let statistics = session.statistics
                onEvent?(.stats(
                    fps: fps,
                    kbps: statistics.recvKbps,
                    decodeMs: lastDecodeMilliseconds
                ))
            }

            session.tick()
            usleep(1_000)
        }
        session.shutdown(reason: "显示端关闭了窗口")
        cleanup()
    }

    private func cleanup() {
        onMain { [weak self] in
            self?.windowController?.close()
        }
        windowController = nil
        decoder?.reset()
        decoder = nil
        session = nil
        onEvent?(.closed("已断开"))
    }

    private func present(_ pixelBuffer: CVPixelBuffer) {
        guard let image = H264Decoder.makeCGImage(pixelBuffer) else { return }
        let size = CGSize(
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer)
        )
        DispatchQueue.main.async { [weak self] in
            self?.windowController?.present(image: image, pixelSize: size)
        }
    }

    // MARK: 配对

    private func askUser(_ peer: PeerInfo) -> Bool {
        if currentSettings().autoAccept {
            return true
        }
        // 清掉上一轮可能残留的信号。
        while pairingSemaphore.wait(timeout: .now()) == .success {}
        onEvent?(.pairing(peerName: peer.name, sas: peer.sas))

        let deadline = Date().addingTimeInterval(30)
        while Date() < deadline {
            if pairingSemaphore.wait(timeout: .now() + 0.2) == .success {
                pairingLock.lock()
                let decision = pairingDecision ?? false
                pairingDecision = nil
                pairingLock.unlock()
                return decision
            }
            if isStopped { return false }
        }
        return false
    }

    private func onMain<T>(_ body: () -> T) -> T {
        if Thread.isMainThread {
            return body()
        }
        return DispatchQueue.main.sync(execute: body)
    }
}
