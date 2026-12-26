import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// VideoToolbox 低延迟 H.264 编码器，输出 Annex-B（4 字节起始码）。
final class H264Encoder {
    struct Configuration {
        var width: Int
        var height: Int
        var fps: Int
        var bitrateKbps: UInt32
        /// 关键帧间隔（秒）。
        var keyframeIntervalSeconds: Double
    }

    enum EncoderError: Error, CustomStringConvertible {
        case sessionCreation(OSStatus)
        case property(OSStatus)

        var description: String {
            switch self {
            case .sessionCreation(let status): return "创建 H.264 编码器失败（\(status)）"
            case .property(let status): return "设置编码器参数失败（\(status)）"
            }
        }
    }

    private(set) var configuration: Configuration
    private var session: VTCompressionSession?
    private var forceKeyframeNext = false
    private(set) var isHardwareAccelerated = false

    /// 编码完成的帧（已转成 Annex-B，关键帧带 SPS/PPS）。
    var onEncodedFrame: ((Data, Bool) -> Void)?
    var onError: ((String) -> Void)?

    init(configuration: Configuration) throws {
        self.configuration = configuration
        try createSession()
    }

    deinit {
        invalidate()
    }

    private static let outputCallback: VTCompressionOutputCallback = {
        refcon, _, status, _, sampleBuffer in
        guard status == noErr, let sampleBuffer, let refcon else { return }
        let encoder = Unmanaged<H264Encoder>.fromOpaque(refcon).takeUnretainedValue()
        encoder.handleEncodedFrame(sampleBuffer)
    }

    private func createSession() throws {
        let width = max(16, configuration.width & ~1)
        let height = max(16, configuration.height & ~1)

        // 这些是 VTCompressionProperties 里的开发字符串键，直接写字面量可避免旧 SDK 缺少符号。
        let specification: [String: Any] = [
            "EnableHardwareAcceleratedVideoEncoder": true,
            "EnableLowLatencyRateControl": true,
            "EnableVTVideoEncoderSelection": true
        ]

        var created: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: specification as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: H264Encoder.outputCallback,
            refcon: Unmanaged.passUnretained(self).toOpaque(),
            compressionSessionOut: &created
        )
        guard status == noErr, let created else {
            throw EncoderError.sessionCreation(status)
        }
        session = created

        setProperty(kVTCompressionPropertyKey_RealTime, NSNumber(value: true), critical: false)
        setProperty(kVTCompressionPropertyKey_AllowFrameReordering, NSNumber(value: false), critical: false)
        setProperty(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Main_AutoLevel, critical: false)
        setProperty(kVTCompressionPropertyKey_ExpectedFrameRate, NSNumber(value: configuration.fps), critical: false)
        setProperty(
            kVTCompressionPropertyKey_MaxKeyFrameInterval,
            NSNumber(value: max(1, Int(Double(configuration.fps) * configuration.keyframeIntervalSeconds))),
            critical: false
        )
        setProperty(
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
            NSNumber(value: configuration.keyframeIntervalSeconds),
            critical: false
        )
        setProperty(kVTCompressionPropertyKey_AverageBitRate, NSNumber(value: Int(configuration.bitrateKbps) * 1000), critical: false)
        setProperty(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, NSNumber(value: true), critical: false)

        var hardware: CFTypeRef?
        if VTSessionCopyProperty(
            created,
            key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
            allocator: kCFAllocatorDefault,
            valueOut: &hardware
        ) == noErr, let number = hardware as? NSNumber {
            isHardwareAccelerated = number.boolValue
        }

        VTCompressionSessionPrepareToEncodeFrames(created)
    }

    @discardableResult
    private func setProperty(_ key: CFString, _ value: CFTypeRef?, critical: Bool) -> Bool {
        guard let session else { return false }
        let status = VTSessionSetProperty(session, key: key, value: value)
        if status != noErr {
            if critical {
                onError?("设置编码参数失败（\(status)）")
            }
            return false
        }
        return true
    }

    /// 编码一帧 BGRA 像素缓冲。
    func encode(_ pixelBuffer: CVPixelBuffer, presentationTimeStamp: CMTime) {
        guard let session else { return }
        var frameProperties: CFDictionary?
        if forceKeyframeNext {
            forceKeyframeNext = false
            // "ForceKeyFrame" 是 kVTEncodeFrameOptionKey_ForceKeyFrame 的字符串值。
            frameProperties = ["ForceKeyFrame": true] as CFDictionary
        }
        let status = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: presentationTimeStamp,
            duration: .invalid,
            frameProperties: frameProperties,
            sourceFrameRefcon: nil,
            infoFlagsOut: nil
        )
        if status != noErr {
            onError?("提交编码帧失败（\(status)）")
        }
    }

    func requestKeyframe() {
        forceKeyframeNext = true
    }

    func updateBitrate(_ kbps: UInt32) {
        configuration.bitrateKbps = kbps
        setProperty(kVTCompressionPropertyKey_AverageBitRate, NSNumber(value: Int(kbps) * 1000), critical: false)
    }

    func updateFrameRate(_ fps: Int) {
        configuration.fps = fps
        setProperty(kVTCompressionPropertyKey_ExpectedFrameRate, NSNumber(value: fps), critical: false)
    }

    func invalidate() {
        if let session {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(session)
        }
        session = nil
    }

    // MARK: 输出处理

    private func handleEncodedFrame(_ sampleBuffer: CMSampleBuffer) {
        guard let formatDescription = CMSampleBufferGetFormatDescription(sampleBuffer) else { return }
        let keyframe = isSyncFrame(sampleBuffer)
        guard let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }

        var lengthAtOffset = 0
        var totalLength = 0
        var dataPointer: UnsafeMutablePointer<Int8>?
        let status = CMBlockBufferGetDataPointer(
            dataBuffer,
            atOffset: 0,
            lengthAtOffsetOut: &lengthAtOffset,
            totalLengthOut: &totalLength,
            dataPointerOut: &dataPointer
        )
        guard status == kCMBlockBufferNoErr, let dataPointer, totalLength > 0 else { return }

        var output = Data(capacity: totalLength + 128)
        if keyframe {
            // AVCC 的参数集在格式描述里，关键帧要把它们补到码流前面。
            output.append(parameterSets(annexBFrom: formatDescription))
        }

        var offset = 0
        while offset + 4 <= totalLength {
            var rawLength: UInt32 = 0
            withUnsafeMutableBytes(of: &rawLength) { destination in
                destination.copyBytes(
                    from: UnsafeRawBufferPointer(start: dataPointer + offset, count: 4)
                )
            }
            let nalLength = Int(UInt32(bigEndian: rawLength))
            offset += 4
            guard nalLength > 0, offset + nalLength <= totalLength else { break }
            output.append(contentsOf: [0, 0, 0, 1])
            output.append(Data(bytes: dataPointer + offset, count: nalLength))
            offset += nalLength
        }
        guard !output.isEmpty else { return }
        onEncodedFrame?(output, keyframe)
    }

    private func isSyncFrame(_ sampleBuffer: CMSampleBuffer) -> Bool {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
              let first = attachments.first else {
            return true
        }
        let notSync = first[kCMSampleAttachmentKey_NotSync] as? Bool ?? false
        return !notSync
    }

    private func parameterSets(annexBFrom formatDescription: CMFormatDescription) -> Data {
        var output = Data()
        var count = 0
        let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            formatDescription,
            parameterSetIndex: 0,
            parameterSetPointerOut: nil,
            parameterSetSizeOut: nil,
            parameterSetCountOut: &count,
            nalUnitHeaderLengthOut: nil
        )
        guard status == noErr, count > 0 else { return output }
        for index in 0..<count {
            var pointer: UnsafePointer<UInt8>?
            var size = 0
            let result = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                formatDescription,
                parameterSetIndex: index,
                parameterSetPointerOut: &pointer,
                parameterSetSizeOut: &size,
                parameterSetCountOut: nil,
                nalUnitHeaderLengthOut: nil
            )
            guard result == noErr, let pointer, size > 0 else { continue }
            output.append(contentsOf: [0, 0, 0, 1])
            output.append(Data(bytes: pointer, count: size))
        }
        return output
    }
}
