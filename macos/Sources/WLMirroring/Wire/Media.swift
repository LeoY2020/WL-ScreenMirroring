import Foundation

/// 媒体子头固定长度。
enum MediaWire {
    static let headerLen = 20
    static let tagLen = 16
    /// 单个媒体报文里可用的明文载荷。
    static let maxChunkPayload = wlMaxDatagram - wlHeaderLen - tagLen - headerLen // 1140
    /// 每个 FEC 组包含的数据块数。
    static let defaultGroupSize: UInt16 = 8
    /// 编解码器编号：0 = H.264 Annex-B，1 = HEVC Annex-B，2 = NV12 原始帧（仅调试）。
    static let codecH264: UInt8 = 0
    static let codecHEVC: UInt8 = 1
}

enum MediaStream: UInt8 {
    case video = 0
    case audio = 1
}

/// 编码帧的一个分片。
struct MediaChunk: Equatable {
    var stream: MediaStream
    var codec: UInt8
    var frameId: UInt32
    var chunkIndex: UInt16
    /// 整帧的分片总数（含校验块）。
    var chunkCount: UInt16
    /// 数据块数量，数据块下标为 0..<dataCount。
    var dataCount: UInt16
    var frameLen: UInt32
    var groupSize: UInt16
    var keyframe: Bool
    var isParity: Bool
    var payload: [UInt8]

    /// 编码媒体子头 + 载荷（不含 24 字节包头）。
    func encode() -> [UInt8] {
        var writer = ByteWriter(capacity: MediaWire.headerLen + payload.count)
        writer.u8(stream.rawValue)
        writer.u8(codec)
        writer.u8(isParity ? 1 : 0)
        writer.u8(keyframe ? 1 : 0)
        writer.u32(frameId)
        writer.u16(chunkIndex)
        writer.u16(chunkCount)
        writer.u16(dataCount)
        writer.u16(groupSize)
        writer.u32(frameLen)
        writer.raw(payload)
        return writer.bytes
    }

    static func decode(_ bytes: [UInt8]) throws -> MediaChunk {
        guard bytes.count >= MediaWire.headerLen else {
            throw WireError.underflow("media header")
        }
        var reader = ByteReader(bytes)
        let rawStream = try reader.u8("media.stream")
        guard let stream = MediaStream(rawValue: rawStream) else {
            throw WireError.range("media.stream")
        }
        let codec = try reader.u8("media.codec")
        let parity = try reader.u8("media.parity") != 0
        let keyframe = try reader.u8("media.keyframe") != 0
        let frameId = try reader.u32("media.frame_id")
        let chunkIndex = try reader.u16("media.chunk_index")
        let chunkCount = try reader.u16("media.chunk_count")
        let dataCount = try reader.u16("media.data_count")
        let groupSize = try reader.u16("media.group_size")
        let frameLen = try reader.u32("media.frame_len")

        guard chunkCount > 0, chunkIndex < chunkCount, dataCount <= chunkCount else {
            throw WireError.range("media.chunk_index")
        }
        guard Int(frameLen) <= wlMaxFrameBytes else {
            throw WireError.tooLarge(Int(frameLen))
        }
        return MediaChunk(
            stream: stream,
            codec: codec,
            frameId: frameId,
            chunkIndex: chunkIndex,
            chunkCount: chunkCount,
            dataCount: dataCount,
            frameLen: frameLen,
            groupSize: groupSize,
            keyframe: keyframe,
            isParity: parity,
            payload: Array(bytes[MediaWire.headerLen...])
        )
    }
}

enum MediaFEC {
    /// 把一帧切成数据块并按组追加 XOR 校验块。
    static func split(
        stream: MediaStream,
        codec: UInt8,
        frameId: UInt32,
        keyframe: Bool,
        frame: [UInt8],
        groupSize: UInt16
    ) -> [MediaChunk] {
        guard !frame.isEmpty else { return [] }
        let group = max(1, Int(groupSize))
        let limit = MediaWire.maxChunkPayload
        let dataCount = (frame.count + limit - 1) / limit
        // 每组一个校验块，最多 64 个，避免开销失控。
        let parityCount = min((dataCount + group - 1) / group, 64)
        let chunkCount = dataCount + parityCount
        var chunks: [MediaChunk] = []
        chunks.reserveCapacity(chunkCount)

        for index in 0..<dataCount {
            let start = index * limit
            let end = min(start + limit, frame.count)
            chunks.append(MediaChunk(
                stream: stream,
                codec: codec,
                frameId: frameId,
                chunkIndex: UInt16(index),
                chunkCount: UInt16(chunkCount),
                dataCount: UInt16(dataCount),
                frameLen: UInt32(frame.count),
                groupSize: UInt16(group),
                keyframe: keyframe,
                isParity: false,
                payload: Array(frame[start..<end])
            ))
        }

        for groupIndex in 0..<parityCount {
            let start = groupIndex * group
            let end = min(start + group, dataCount)
            if start >= end { break }
            // 校验块长度固定为单块上限，短块按 0 补齐，接收端做同样的假设。
            var parity = [UInt8](repeating: 0, count: limit)
            for index in start..<end {
                let begin = index * limit
                let finish = min(begin + limit, frame.count)
                guard begin < finish else { continue }
                for offset in begin..<finish {
                    parity[offset - begin] ^= frame[offset]
                }
            }
            chunks.append(MediaChunk(
                stream: stream,
                codec: codec,
                frameId: frameId,
                chunkIndex: UInt16(dataCount + groupIndex),
                chunkCount: UInt16(chunkCount),
                dataCount: UInt16(dataCount),
                frameLen: UInt32(frame.count),
                groupSize: UInt16(group),
                keyframe: keyframe,
                isParity: true,
                payload: parity
            ))
        }
        return chunks
    }
}

/// 重组一帧，并用校验块修复每组内的单块丢失。
final class FrameAssembler {
    let frameId: UInt32
    let codec: UInt8
    let isKeyframe: Bool
    private let dataCount: Int
    private let frameLen: Int
    private let groupSize: Int
    private var data: [[UInt8]?]
    private var parity: [[UInt8]?]

    init(chunk: MediaChunk) {
        frameId = chunk.frameId
        codec = chunk.codec
        isKeyframe = chunk.keyframe
        dataCount = Int(chunk.dataCount)
        frameLen = Int(chunk.frameLen)
        groupSize = max(1, Int(chunk.groupSize))
        data = Array(repeating: nil, count: Int(chunk.dataCount))
        parity = Array(repeating: nil, count: max(0, Int(chunk.chunkCount) - Int(chunk.dataCount)))
    }

    /// 插入一个分片；返回整帧是否在本次插入后变得完整。
    @discardableResult
    func push(_ chunk: MediaChunk) throws -> Bool {
        guard chunk.frameId == frameId else {
            throw WireError.range("chunk does not belong to frame")
        }
        guard Int(chunk.chunkCount) == data.count + parity.count else {
            throw WireError.range("chunk count mismatch")
        }
        if chunk.isParity {
            let slot = Int(chunk.chunkIndex) - dataCount
            guard slot >= 0, slot < parity.count else { throw WireError.range("parity slot") }
            if parity[slot] != nil { return false }
            parity[slot] = chunk.payload
        } else {
            let slot = Int(chunk.chunkIndex)
            guard slot >= 0, slot < data.count else { throw WireError.range("data slot") }
            if data[slot] != nil { return false }
            data[slot] = chunk.payload
        }
        repair()
        return isComplete
    }

    /// 每组只尝试修复一个缺失的数据块。
    private func repair() {
        for (groupIndex, parityBytes) in parity.enumerated() {
            guard let parityBytes else { continue }
            let start = groupIndex * groupSize
            let end = min(start + groupSize, data.count)
            if start >= end { continue }
            var missing: Int?
            var missingCount = 0
            for index in start..<end where data[index] == nil {
                missing = index
                missingCount += 1
                if missingCount > 1 { break }
            }
            guard missingCount == 1, let target = missing else { continue }
            var recovered = parityBytes
            for index in start..<end where index != target {
                guard let bytes = data[index] else { continue }
                let count = min(recovered.count, bytes.count)
                if count == 0 { continue }
                for offset in 0..<count {
                    recovered[offset] ^= bytes[offset]
                }
            }
            data[target] = recovered
        }
    }

    var isComplete: Bool {
        get { data.allSatisfy { $0 != nil } }
    }

    /// 缺失的数据块下标。
    func missingChunks() -> [UInt16] {
        var result: [UInt16] = []
        for (index, value) in data.enumerated() where value == nil {
            result.append(UInt16(index))
        }
        return result
    }

    /// 拼接整帧；仍有缺失时返回 nil。
    func finish() -> [UInt8]? {
        guard isComplete else { return nil }
        var output: [UInt8] = []
        output.reserveCapacity(frameLen)
        for part in data {
            guard let part else { continue }
            output.append(contentsOf: part)
        }
        if output.count > frameLen {
            output.removeSubrange(frameLen..<output.count)
        }
        return output
    }

    var estimatedBytes: Int { data.count + parity.count }
}
