import Foundation

/// 控制平面消息标签，与 Rust `control::tag` 一致。
enum ControlTag {
    static let videoConfig: UInt16 = 0x0001
    static let setMode: UInt16 = 0x0002
    static let windowList: UInt16 = 0x0003
    static let cursor: UInt16 = 0x0004
    static let requestKeyframe: UInt16 = 0x0005
    static let stats: UInt16 = 0x0006
    static let stop: UInt16 = 0x0007
    static let reverseControl: UInt16 = 0x0008
    static let displayInfo: UInt16 = 0x0009
    static let ping: UInt16 = 0x000A
}

/// 投屏方式。
enum CaptureMode: UInt8, CaseIterable {
    case fullDesktop = 0
    case window = 1
    case extendedDisplay = 2

    var label: String {
        switch self {
        case .fullDesktop: return "全局投屏"
        case .window: return "仅投屏窗口"
        case .extendedDisplay: return "扩展显示器"
        }
    }

    var detail: String {
        switch self {
        case .fullDesktop: return "把整个桌面镜像到显示端"
        case .window: return "只传输选中的窗口内容，其余保持本地"
        case .extendedDisplay: return "把显示端当作外置显示器使用"
        }
    }

    var symbolName: String {
        switch self {
        case .fullDesktop: return "display"
        case .window: return "macwindow"
        case .extendedDisplay: return "rectangle.on.rectangle"
        }
    }
}

/// 画质预设。
enum QualityPreset: UInt8, CaseIterable {
    case smooth = 0
    case balanced = 1
    case sharp = 2
    case custom = 3

    var label: String {
        switch self {
        case .smooth: return "流畅"
        case .balanced: return "均衡"
        case .sharp: return "高清"
        case .custom: return "自定义"
        }
    }

    /// (码率 kbps, 帧率, 缩放千分比)
    var defaults: (bitrateKbps: UInt32, fps: UInt16, scalePermille: UInt16) {
        switch self {
        case .smooth: return (3_000, 30, 750)
        case .sharp: return (24_000, 60, 1_000)
        case .custom: return (12_000, 60, 1_000)
        case .balanced: return (8_000, 60, 1_000)
        }
    }
}

struct VideoConfig: Equatable {
    var preset: UInt8
    var maxBitrateKbps: UInt32
    var maxFps: UInt16
    /// 输出缩放千分比（1000 = 原生分辨率）。
    var scalePermille: UInt16
    /// 0 = H.264，1 = HEVC
    var codec: UInt8

    static func forPreset(_ preset: QualityPreset) -> VideoConfig {
        let defaults = preset.defaults
        return VideoConfig(
            preset: preset.rawValue,
            maxBitrateKbps: defaults.bitrateKbps,
            maxFps: defaults.fps,
            scalePermille: defaults.scalePermille,
            codec: 0
        )
    }
}

struct WindowInfo: Equatable {
    var id: UInt64
    var x: Int32
    var y: Int32
    var width: UInt16
    var height: UInt16
    var pid: UInt32
    var visible: Bool
    var title: String
}

struct StreamStats: Equatable {
    /// 帧率 * 100。
    var fpsCenti: UInt32
    /// 视频码率 kbit/s。
    var kbps: UInt32
    var rttMs: UInt16
    /// 丢包千分比。
    var lossPermille: UInt16
    var latencyMs: UInt16
    var dropped: UInt16
}

/// 控制平面消息，全部走可靠通道。
enum ControlMessage: Equatable {
    case videoConfig(VideoConfig)
    case setMode(mode: UInt8, windowId: UInt64, displayIndex: UInt8)
    case windowList([WindowInfo])
    case cursor(visible: Bool, x: Int32, y: Int32, shape: UInt8)
    case requestKeyframe
    case stats(StreamStats)
    case stop(reason: String)
    case reverseControl(enabled: Bool)
    case displayInfo(count: UInt8, width: UInt16, height: UInt16, scalePermille: UInt16, refreshHz: UInt16)
    case ping(nonce: UInt32)

    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: 64)
        switch self {
        case .videoConfig(let config):
            writer.u16(ControlTag.videoConfig)
            writer.u8(config.preset)
            writer.u8(config.codec)
            writer.u32(config.maxBitrateKbps)
            writer.u16(config.maxFps)
            writer.u16(config.scalePermille)
            writer.u16(0)
        case .setMode(let mode, let windowId, let displayIndex):
            writer.u16(ControlTag.setMode)
            writer.u8(mode)
            writer.u8(displayIndex)
            writer.u16(0)
            writer.u64(windowId)
        case .windowList(let list):
            writer.u16(ControlTag.windowList)
            writer.u16(UInt16(truncatingIfNeeded: list.count))
            for window in list {
                writer.u64(window.id)
                writer.i32(window.x)
                writer.i32(window.y)
                writer.u16(window.width)
                writer.u16(window.height)
                writer.u32(window.pid)
                writer.bool(window.visible)
                writer.u8(0)
                writer.u8(0)
                writer.u8(0)
                writer.str(window.title)
            }
        case .cursor(let visible, let x, let y, let shape):
            writer.u16(ControlTag.cursor)
            writer.bool(visible)
            writer.u8(shape)
            writer.u16(0)
            writer.i32(x)
            writer.i32(y)
        case .requestKeyframe:
            writer.u16(ControlTag.requestKeyframe)
        case .stats(let stats):
            writer.u16(ControlTag.stats)
            writer.u32(stats.fpsCenti)
            writer.u32(stats.kbps)
            writer.u16(stats.rttMs)
            writer.u16(stats.lossPermille)
            writer.u16(stats.latencyMs)
            writer.u16(stats.dropped)
        case .stop(let reason):
            writer.u16(ControlTag.stop)
            writer.u8(0)
            writer.str(reason)
        case .reverseControl(let enabled):
            writer.u16(ControlTag.reverseControl)
            writer.bool(enabled)
            writer.u8(0)
        case .displayInfo(let count, let width, let height, let scalePermille, let refreshHz):
            writer.u16(ControlTag.displayInfo)
            writer.u8(count)
            writer.u16(width)
            writer.u16(height)
            writer.u16(scalePermille)
            writer.u16(refreshHz)
        case .ping(let nonce):
            writer.u16(ControlTag.ping)
            writer.u32(nonce)
        }
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> ControlMessage {
        var reader = ByteReader(bytes)
        let tag = try reader.u16("control.tag")
        switch tag {
        case ControlTag.videoConfig:
            let preset = try reader.u8("vc.preset")
            let codec = try reader.u8("vc.codec")
            let bitrate = try reader.u32("vc.bitrate")
            let fps = try reader.u16("vc.fps")
            let scale = try reader.u16("vc.scale")
            _ = try reader.u16("vc.reserved")
            return .videoConfig(VideoConfig(
                preset: preset,
                maxBitrateKbps: bitrate,
                maxFps: fps,
                scalePermille: scale,
                codec: codec
            ))
        case ControlTag.setMode:
            let mode = try reader.u8("sm.mode")
            let displayIndex = try reader.u8("sm.display")
            _ = try reader.u16("sm.reserved")
            let windowId = try reader.u64("sm.window")
            return .setMode(mode: mode, windowId: windowId, displayIndex: displayIndex)
        case ControlTag.windowList:
            let count = Int(try reader.u16("wl.count"))
            var list: [WindowInfo] = []
            list.reserveCapacity(min(count, 256))
            for _ in 0..<count {
                let id = try reader.u64("wl.id")
                let x = try reader.i32("wl.x")
                let y = try reader.i32("wl.y")
                let width = try reader.u16("wl.w")
                let height = try reader.u16("wl.h")
                let pid = try reader.u32("wl.pid")
                let visible = try reader.bool("wl.visible")
                _ = try reader.fixed(3, "wl.reserved")
                let title = try reader.str("wl.title")
                list.append(WindowInfo(
                    id: id, x: x, y: y, width: width, height: height,
                    pid: pid, visible: visible, title: title
                ))
            }
            return .windowList(list)
        case ControlTag.cursor:
            let visible = try reader.bool("cur.visible")
            let shape = try reader.u8("cur.shape")
            _ = try reader.u16("cur.reserved")
            let x = try reader.i32("cur.x")
            let y = try reader.i32("cur.y")
            return .cursor(visible: visible, x: x, y: y, shape: shape)
        case ControlTag.requestKeyframe:
            return .requestKeyframe
        case ControlTag.stats:
            let fpsCenti = try reader.u32("st.fps")
            let kbps = try reader.u32("st.kbps")
            let rttMs = try reader.u16("st.rtt")
            let lossPermille = try reader.u16("st.loss")
            let latencyMs = try reader.u16("st.latency")
            let dropped = try reader.u16("st.dropped")
            return .stats(StreamStats(
                fpsCenti: fpsCenti,
                kbps: kbps,
                rttMs: rttMs,
                lossPermille: lossPermille,
                latencyMs: latencyMs,
                dropped: dropped
            ))
        case ControlTag.stop:
            _ = try reader.u8("stop.code")
            return .stop(reason: try reader.str("stop.reason"))
        case ControlTag.reverseControl:
            let enabled = try reader.bool("rc.enabled")
            _ = try reader.u8("rc.reserved")
            return .reverseControl(enabled: enabled)
        case ControlTag.displayInfo:
            return .displayInfo(
                count: try reader.u8("di.count"),
                width: try reader.u16("di.w"),
                height: try reader.u16("di.h"),
                scalePermille: try reader.u16("di.scale"),
                refreshHz: try reader.u16("di.hz")
            )
        case ControlTag.ping:
            return .ping(nonce: try reader.u32("ping.nonce"))
        default:
            throw WireError.unknownTag(tag)
        }
    }
}
