import Foundation

/// 显示端反馈：媒体块 NACK、可靠通道累积确认、传输统计。固定 32 字节。
struct Feedback: Equatable {
    /// `nackMask` 指向的帧。
    var refFrameId: UInt32
    /// 第 n 位置位表示 `refFrameId` 的第 n 个块仍然缺失。
    var nackMask: UInt64
    /// 显示端测得的接收码率。
    var recvKbps: UInt32
    /// 最近一个统计周期内的丢包千分比。
    var lossPermille: UInt16
    /// 投屏端测得的往返时延（回显）。
    var rttMs: UInt16
    /// 已连续收到的最大控制消息 id。
    var controlAck: UInt32
    /// 已连续收到的最大输入事件 id。
    var inputAck: UInt32
    /// 播放缓冲时长（毫秒）。
    var bufferMs: UInt16
    /// 抖动（平均绝对偏差，毫秒）。
    var jitterMs: UInt16

    static let wireLength = 32

    init(
        refFrameId: UInt32 = 0,
        nackMask: UInt64 = 0,
        recvKbps: UInt32 = 0,
        lossPermille: UInt16 = 0,
        rttMs: UInt16 = 0,
        controlAck: UInt32 = 0,
        inputAck: UInt32 = 0,
        bufferMs: UInt16 = 0,
        jitterMs: UInt16 = 0
    ) {
        self.refFrameId = refFrameId
        self.nackMask = nackMask
        self.recvKbps = recvKbps
        self.lossPermille = lossPermille
        self.rttMs = rttMs
        self.controlAck = controlAck
        self.inputAck = inputAck
        self.bufferMs = bufferMs
        self.jitterMs = jitterMs
    }

    var missingChunkCount: Int { nackMask.nonzeroBitCount }

    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: Feedback.wireLength)
        writer.u32(refFrameId)
        writer.u64(nackMask)
        writer.u32(recvKbps)
        writer.u16(lossPermille)
        writer.u16(rttMs)
        writer.u32(controlAck)
        writer.u32(inputAck)
        writer.u16(bufferMs)
        writer.u16(jitterMs)
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> Feedback {
        var reader = ByteReader(bytes)
        let refFrameId = try reader.u32("fb.frame")
        let nackMask = try reader.u64("fb.nack")
        let recvKbps = try reader.u32("fb.kbps")
        let lossPermille = try reader.u16("fb.loss")
        let rttMs = try reader.u16("fb.rtt")
        let controlAck = try reader.u32("fb.ctrl_ack")
        let inputAck = try reader.u32("fb.input_ack")
        let bufferMs = try reader.u16("fb.buffer")
        let jitterMs = try reader.u16("fb.jitter")
        return Feedback(
            refFrameId: refFrameId,
            nackMask: nackMask,
            recvKbps: recvKbps,
            lossPermille: lossPermille,
            rttMs: rttMs,
            controlAck: controlAck,
            inputAck: inputAck,
            bufferMs: bufferMs,
            jitterMs: jitterMs
        )
    }
}
