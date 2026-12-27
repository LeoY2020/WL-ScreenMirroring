import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// VideoToolbox H.264 解码器：接受 Annex-B 码流，从 SPS/PPS 构建格式描述。
final class H264Decoder {
    enum DecoderError: Error, CustomStringConvertible {
        case missingParameterSets
        case formatDescription(OSStatus)
        case sessionCreation(OSStatus)

        var description: String {
            switch self {
            case .missingParameterSets: return "码流里还没有 SPS/PPS"
            case .formatDescription(let status): return "构建 H.264 格式描述失败（\(status)）"
            case .sessionCreation(let status): return "创建 H.264 解码器失败（\(status)）"
            }
        }
    }

    private var session: VTDecompressionSession?
    private var formatDescription: CMFormatDescription?
    private var sps: [UInt8] = []
    private var pps: [UInt8] = []
    private var frameCounter: Int64 = 0

    /// 解码完成的画面（在调用 `decode` 的线程回调）。
    var onDecodedFrame: ((CVPixelBuffer) -> Void)?
    var onError: ((String) -> Void)?

    private(set) var decodedWidth = 0
    private(set) var decodedHeight = 0

    deinit {
        reset()
    }

    private static let outputCallback: VTDecompressionOutputCallback = {
        refcon, _, status, _, imageBuffer, _, _ in
        guard status == noErr, let refcon, let imageBuffer else { return }
        let decoder = Unmanaged<H264Decoder>.fromOpaque(refcon).takeUnretainedValue()
        decoder.handleDecodedImage(imageBuffer)
    }

    /// 清空解码状态（尺寸变化或换流时调用）。
    func reset() {
        if let session {
            VTDecompressionSessionInvalidate(session)
        }
        session = nil
        formatDescription = nil
    }

    /// 解码一帧 Annex-B 码流。
    func decode(_ annexB: [UInt8]) {
        let units = H264Decoder.splitAnnexB(annexB)
        guard !units.isEmpty else { return }

        var pictures: [[UInt8]] = []
        var newSPS: [UInt8]?
        var newPPS: [UInt8]?
        for unit in units {
            guard let header = unit.first else { continue }
            switch header & 0x1F {
            case 7: newSPS = unit
            case 8: newPPS = unit
            default: pictures.append(unit)
            }
        }

        if let newSPS, let newPPS {
            // 参数集变化时重建格式描述与解码会话。
            if newSPS != sps || newPPS != pps || formatDescription == nil {
                sps = newSPS
                pps = newPPS
                do {
                    try rebuildFormatDescription()
                } catch {
                    onError?("\(error)")
                    return
                }
            }
        }

        guard let formatDescription, !pictures.isEmpty else { return }
        if session == nil {
            do {
                try createSession(formatDescription)
            } catch {
                onError?("\(error)")
                return
            }
        }
        guard let session else { return }
        guard let sampleBuffer = makeSampleBuffer(pictures: pictures, format: formatDescription) else {
            return
        }
        var infoFlags = VTDecodeInfoFlags()
        let status = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sampleBuffer,
            flags: VTDecodeFrameFlags(rawValue: 0),
            frameRefcon: nil,
            infoFlagsOut: &infoFlags
        )
        if status != noErr {
            onError?("解码失败（\(status)）")
        }
    }

    // MARK: 内部

    private func rebuildFormatDescription() throws {
        guard !sps.isEmpty, !pps.isEmpty else {
            throw DecoderError.missingParameterSets
        }
        reset()
        var description: CMFormatDescription?
        let status: OSStatus = sps.withUnsafeBufferPointer { spsBuffer -> OSStatus in
            pps.withUnsafeBufferPointer { ppsBuffer -> OSStatus in
                var pointers: [UnsafePointer<UInt8>] = []
                if let base = spsBuffer.baseAddress { pointers.append(base) }
                if let base = ppsBuffer.baseAddress { pointers.append(base) }
                var sizes: [Int] = [sps.count, pps.count]
                return pointers.withUnsafeMutableBufferPointer { pointerBuffer -> OSStatus in
                    sizes.withUnsafeMutableBufferPointer { sizeBuffer -> OSStatus in
                        CMVideoFormatDescriptionCreateFromH264ParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 2,
                            parameterSetPointers: pointerBuffer.baseAddress!,
                            parameterSetSizes: sizeBuffer.baseAddress!,
                            nalUnitHeaderLength: 4,
                            formatDescriptionOut: &description
                        )
                    }
                }
            }
        }
        guard status == noErr, let description else {
            throw DecoderError.formatDescription(status)
        }
        formatDescription = description
    }

    private func createSession(_ format: CMFormatDescription) throws {
        // 直接解到 BGRA，便于交给 NSView 的 layer.contents。
        let attributes: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            kCVPixelBufferIOSurfacePropertiesKey as String: [String: Any]()
        ]
        var created: VTDecompressionSession?
        var record = VTDecompressionOutputCallbackRecord(
            decompressionOutputCallback: H264Decoder.outputCallback,
            decompressionOutputRefCon: Unmanaged.passUnretained(self).toOpaque()
        )
        let status: OSStatus = withUnsafePointer(to: &record) { recordPointer in
            VTDecompressionSessionCreate(
                allocator: kCFAllocatorDefault,
                formatDescription: format,
                decoderSpecification: nil,
                imageBufferAttributes: attributes as CFDictionary,
                outputCallback: recordPointer,
                decompressionSessionOut: &created
            )
        }
        guard status == noErr, let created else {
            throw DecoderError.sessionCreation(status)
        }
        session = created
    }

    private func makeSampleBuffer(pictures: [[UInt8]], format: CMFormatDescription) -> CMSampleBuffer? {
        var avcc = Data()
        for unit in pictures {
            guard !unit.isEmpty else { continue }
            let length = UInt32(unit.count).bigEndian
            withUnsafeBytes(of: length) { avcc.append(contentsOf: $0) }
            avcc.append(contentsOf: unit)
        }
        guard !avcc.isEmpty else { return nil }

        var blockBuffer: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: avcc.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: avcc.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        guard createStatus == kCMBlockBufferNoErr, let blockBuffer else { return nil }
        let copyStatus = avcc.withUnsafeBytes { raw -> OSStatus in
            guard let base = raw.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: blockBuffer,
                offsetIntoDestination: 0,
                dataLength: raw.count
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return nil }

        frameCounter += 1
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: frameCounter, timescale: 90_000),
            decodeTimeStamp: .invalid
        )
        var sampleSize = avcc.count
        var sampleBuffer: CMSampleBuffer?
        let sampleStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: format,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sampleStatus == noErr else { return nil }
        return sampleBuffer
    }

    private func handleDecodedImage(_ image: CVImageBuffer) {
        let pixelBuffer = image
        decodedWidth = CVPixelBufferGetWidth(pixelBuffer)
        decodedHeight = CVPixelBufferGetHeight(pixelBuffer)
        onDecodedFrame?(pixelBuffer)
    }

    /// 把 CGImage 从解码后的像素缓冲直接取出来展示。
    static func makeCGImage(_ pixelBuffer: CVPixelBuffer) -> CGImage? {
        var image: CGImage?
        let status = VTCreateCGImageFromCVPixelBuffer(pixelBuffer, options: nil, imageOut: &image)
        return status == noErr ? image : nil
    }

    /// 按起始码切分 Annex-B 码流。
    static func splitAnnexB(_ data: [UInt8]) -> [[UInt8]] {
        var units: [[UInt8]] = []
        var index = 0
        var start: Int?
        while index + 3 <= data.count {
            if data[index] == 0, data[index + 1] == 0, data[index + 2] == 1 {
                if let unitStart = start, unitStart < index {
                    var end = index
                    while end > unitStart, data[end - 1] == 0 { end -= 1 }
                    if end > unitStart {
                        units.append(Array(data[unitStart..<end]))
                    }
                }
                index += 3
                start = index
            } else {
                index += 1
            }
        }
        if let unitStart = start, unitStart < data.count {
            units.append(Array(data[unitStart..<data.count]))
        }
        return units
    }
}
