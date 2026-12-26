//! Media Foundation H.264 encoder / decoder.
//!
//! The encoder prefers a hardware MFT (Intel Quick Sync, NVENC, AMF, ...) and falls
//! back to "Microsoft H.264 Video Encoder MFT". Both synchronous and asynchronous
//! MFTs are supported because most vendor encoders are async-only.

#![cfg(windows)]

use std::ptr;

use anyhow::{anyhow, bail, Context, Result};
use log::{debug, info, warn};
use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    ICodecAPI, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSetAttributeRatio, MFSetAttributeSize, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_TYPE, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_NV12,
    MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_LOW_LATENCY, MF_VERSION,
    MFSTARTUP_LITE, MFSTARTUP_NOSOCKET, MFStartup, MFShutdown,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, MF_TRANSFORM_ASYNC_UNLOCK,
    MFSampleExtension_CleanPoint,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};

pub use crate::types::{EncodedFrame, EncoderConfig, Nv12Frame, VideoCodec};

const CLSID_H264_ENCODER: GUID = GUID::from_u128(0x6ca50344_051a_4ded_9779_a433d56576ba);
const CLSID_H264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_0030eed815f5);

/// `MFT_OUTPUT_STREAM_PROVIDES_SAMPLES` from mftransform.h.
const OUTPUT_PROVIDES_SAMPLES: u32 = 0x0000_0100;
/// `MFVideoInterlace_Progressive`.
const INTERLACE_PROGRESSIVE: u32 = 2;
/// `eAVEncH264VProfile_Main`.
const H264_PROFILE_MAIN: u32 = 77;
/// `eAVEncCommonRateControlMode_CBR`.
const RC_MODE_CBR: u32 = 0;
/// Async MFT event ids (`METransform*`).
const METRANSFORM_NEED_INPUT: u32 = 601;
const METRANSFORM_HAVE_OUTPUT: u32 = 602;
const METRANSFORM_DRAIN_COMPLETE: u32 = 603;

fn mf_startup() -> Result<()> {
    unsafe {
        // The process may already have COM initialised with any apartment model.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE | MFSTARTUP_NOSOCKET).context("MFStartup")?;
    }
    Ok(())
}

fn mf_shutdown() {
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}

pub struct MfEncoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    api: ICodecAPI,
    cfg: EncoderConfig,
    async_mft: bool,
    provides_samples: bool,
    output_buffer_size: u32,
    needs_input: bool,
    dropped: u64,
}

impl MfEncoder {
    pub fn new(cfg: EncoderConfig) -> Result<Self> {
        mf_startup()?;
        let (transform, async_mft) = match unsafe { create_hardware_mft(&cfg) } {
            Ok(Some(t)) => {
                info!("使用硬件 H.264 编码器 MFT");
                (t, true)
            }
            Ok(None) => {
                warn!("未找到硬件编码器，回退到软件 H.264 MFT");
                (unsafe { create_software_encoder() }?, false)
            }
            Err(e) => {
                warn!("枚举硬件编码器失败（{e}），回退到软件 H.264 MFT");
                (unsafe { create_software_encoder() }?, false)
            }
        };

        let attrs = unsafe { transform.GetAttributes() }.context("GetAttributes")?;
        unsafe {
            if async_mft {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, u32::from(cfg.low_latency));
            configure_encoder_types(&transform, &cfg)?;
        }

        let api: ICodecAPI = transform.cast().context("ICodecAPI")?;
        unsafe {
            let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(RC_MODE_CBR));
            let _ =
                api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(cfg.bitrate_kbps * 1000));
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(u32::from(cfg.low_latency)));
        }

        let mut info = MFT_OUTPUT_STREAM_INFO::default();
        unsafe {
            transform.GetOutputStreamInfo(0, &mut info).context("GetOutputStreamInfo")?;
        }
        let provides_samples = info.dwFlags & OUTPUT_PROVIDES_SAMPLES != 0;
        let output_buffer_size = info.cbSize.max(cfg.width * cfg.height * 2).max(256 * 1024);

        let events = if async_mft { transform.cast::<IMFMediaEventGenerator>().ok() } else { None };

        let mut enc = Self {
            transform,
            events,
            api,
            cfg,
            async_mft,
            provides_samples,
            output_buffer_size,
            needs_input: true,
            dropped: 0,
        };
        enc.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING);
        enc.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM);
        Ok(enc)
    }

    fn message(&mut self, msg: MFT_MESSAGE_TYPE) {
        unsafe {
            let _ = self.transform.ProcessMessage(msg, 0);
        }
    }

    /// Force the next encoded frame to be an IDR.
    pub fn request_keyframe(&mut self) {
        unsafe {
            let _ = self.api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
        }
    }

    pub fn set_bitrate(&mut self, kbps: u32) {
        self.cfg.bitrate_kbps = kbps;
        unsafe {
            let _ = self.api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(kbps * 1000));
        }
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.cfg
    }

    pub fn is_async(&self) -> bool {
        self.async_mft
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped
    }

    /// Encode one NV12 frame. Frames are dropped instead of queued when the encoder
    /// is still busy, which keeps latency bounded.
    pub fn encode(&mut self, frame: &Nv12Frame) -> Result<Vec<EncodedFrame>> {
        let mut out = Vec::new();
        self.pump(&mut out)?;

        if self.async_mft && !self.needs_input {
            self.dropped += 1;
            return Ok(out);
        }

        let sample = unsafe { nv12_sample(frame)? };
        let mut attempts = 0;
        loop {
            attempts += 1;
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    self.drain(&mut out)?;
                    if self.async_mft || attempts > 64 {
                        self.dropped += 1;
                        return Ok(out);
                    }
                }
                Err(e) => return Err(anyhow!("编码器 ProcessInput 失败: {e}")),
            }
        }
        self.needs_input = false;
        self.pump(&mut out)?;
        Ok(out)
    }

    /// Drain events / output without feeding a new frame.
    pub fn pump(&mut self, out: &mut Vec<EncodedFrame>) -> Result<()> {
        if !self.async_mft {
            return self.drain(out);
        }
        let Some(events) = self.events.clone() else {
            return self.drain(out);
        };
        loop {
            let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(_) => break,
            };
            let kind = unsafe { event.GetType() }.unwrap_or(0);
            match kind {
                METRANSFORM_NEED_INPUT => self.needs_input = true,
                METRANSFORM_HAVE_OUTPUT => {
                    if let Some(frame) = self.pull_output()? {
                        out.push(frame);
                    }
                }
                METRANSFORM_DRAIN_COMPLETE => self.needs_input = true,
                _ => {}
            }
        }
        self.drain(out)
    }

    fn drain(&mut self, out: &mut Vec<EncodedFrame>) -> Result<()> {
        loop {
            match self.pull_output() {
                Ok(Some(frame)) => out.push(frame),
                Ok(None) => break,
                Err(e) => {
                    debug!("编码输出结束: {e}");
                    break;
                }
            }
        }
        Ok(())
    }

    fn pull_output(&mut self) -> Result<Option<EncodedFrame>> {
        let mut buffer = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(None),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        let owned;
        if !self.provides_samples {
            owned = Some(unsafe { output_sample(self.output_buffer_size)? });
            buffer.pSample = std::mem::ManuallyDrop::new(owned.clone());
        }
        let mut status = 0u32;
        let res = unsafe { self.transform.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status) };
        let produced = unsafe { std::mem::ManuallyDrop::take(&mut buffer.pSample) };
        let produced = produced.or(owned);
        match res {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                debug!("编码器输出类型变化");
                return Ok(None);
            }
            Err(e) => return Err(anyhow!("编码器 ProcessOutput 失败: {e}")),
        }
        let Some(produced) = produced else { return Ok(None) };
        let data = unsafe { sample_bytes(&produced)? };
        if data.is_empty() {
            return Ok(None);
        }
        let keyframe = unsafe { is_keyframe(&produced) };
        let ts = unsafe { produced.GetSampleTime().unwrap_or(0) } / 10;
        Ok(Some(EncodedFrame { data, keyframe, timestamp_us: ts }))
    }

    pub fn flush(&mut self) -> Result<Vec<EncodedFrame>> {
        let mut out = Vec::new();
        self.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM);
        self.drain(&mut out)?;
        Ok(out)
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        self.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM);
        unsafe {
            let _ = self.transform.SetInputType(0, None, 0);
        }
        mf_shutdown();
    }
}

unsafe fn nv12_sample(frame: &Nv12Frame) -> Result<IMFSample> {
    let size = frame.data.len() as u32;
    let buffer = MFCreateMemoryBuffer(size).context("MFCreateMemoryBuffer")?;
    let mut ptr = ptr::null_mut();
    buffer.Lock(&mut ptr, None, None)?;
    ptr::copy_nonoverlapping(frame.data.as_ptr(), ptr, frame.data.len());
    buffer.Unlock()?;
    buffer.SetCurrentLength(size)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    sample.SetSampleTime(frame.timestamp_us * 10)?;
    Ok(sample)
}

unsafe fn output_sample(capacity: u32) -> Result<IMFSample> {
    let buffer = MFCreateMemoryBuffer(capacity)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    Ok(sample)
}

unsafe fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    let buffer: IMFMediaBuffer = sample.ConvertToContiguousBuffer()?;
    let mut ptr = ptr::null_mut();
    let mut len = 0u32;
    buffer.Lock(&mut ptr, None, Some(&mut len))?;
    let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
    buffer.Unlock()?;
    Ok(data)
}

unsafe fn is_keyframe(sample: &IMFSample) -> bool {
    sample.GetUINT32(&MFSampleExtension_CleanPoint).map(|v| v != 0).unwrap_or(false)
}

unsafe fn create_software_encoder() -> Result<IMFTransform> {
    CoCreateInstance(&CLSID_H264_ENCODER, None, CLSCTX_INPROC_SERVER)
        .context("创建软件 H.264 编码器 MFT")
}

/// Enumerate hardware encoders (NV12 -> H.264). Both sync and async MFTs are
/// accepted; async ones are unlocked before the types are set.
unsafe fn create_hardware_mft(cfg: &EncoderConfig) -> Result<Option<IMFTransform>> {
    let input_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT
        | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    MFTEnumEx(
        &MFT_CATEGORY_VIDEO_ENCODER,
        flags,
        Some(&input_info),
        Some(&output_info),
        &mut activates,
        &mut count,
    )
    .ok();
    if count == 0 || activates.is_null() {
        return Ok(None);
    }
    let slice = std::slice::from_raw_parts(activates, count as usize);
    let mut chosen = None;
    for activate in slice.iter().flatten() {
        match activate.ActivateObject::<IMFTransform>() {
            Ok(t) => {
                let attrs = match t.GetAttributes() {
                    Ok(a) => a,
                    Err(_) => continue,
                };
                let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK).is_ok();
                if is_async {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                }
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, u32::from(cfg.low_latency));
                if configure_encoder_types(&t, cfg).is_ok() {
                    chosen = Some(t);
                    break;
                }
            }
            Err(e) => debug!("激活硬件编码器失败: {e}"),
        }
    }
    CoTaskMemFree(Some(activates as *const _));
    Ok(chosen)
}

unsafe fn configure_encoder_types(transform: &IMFTransform, cfg: &EncoderConfig) -> Result<()> {
    let out_type: IMFMediaType = MFCreateMediaType()?;
    out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
    out_type.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps * 1000)?;
    out_type.SetUINT32(&MF_MT_INTERLACE_MODE, INTERLACE_PROGRESSIVE)?;
    out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_MAIN)?;
    MFSetAttributeSize(&out_type, &MF_MT_FRAME_SIZE, cfg.width, cfg.height)?;
    MFSetAttributeRatio(&out_type, &MF_MT_FRAME_RATE, cfg.fps, 1)?;
    MFSetAttributeRatio(&out_type, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
    transform.SetOutputType(0, &out_type, 0).context("SetOutputType")?;

    let in_type: IMFMediaType = MFCreateMediaType()?;
    in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    in_type.SetUINT32(&MF_MT_INTERLACE_MODE, INTERLACE_PROGRESSIVE)?;
    in_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    MFSetAttributeSize(&in_type, &MF_MT_FRAME_SIZE, cfg.width, cfg.height)?;
    MFSetAttributeRatio(&in_type, &MF_MT_FRAME_RATE, cfg.fps, 1)?;
    transform.SetInputType(0, &in_type, 0).context("SetInputType")?;
    Ok(())
}

pub struct MfDecoder {
    transform: IMFTransform,
    width: u32,
    height: u32,
    provides_samples: bool,
    output_buffer_size: u32,
    negotiated: bool,
    input_type_set: bool,
}

impl MfDecoder {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        mf_startup()?;
        let transform: IMFTransform = unsafe { CoCreateInstance(&CLSID_H264_DECODER, None, CLSCTX_INPROC_SERVER) }
            .context("创建 H.264 解码器 MFT")?;
        let mut info = MFT_OUTPUT_STREAM_INFO::default();
        unsafe {
            transform.GetOutputStreamInfo(0, &mut info).context("GetOutputStreamInfo")?;
        }
        let mut dec = Self {
            transform,
            width,
            height,
            provides_samples: info.dwFlags & OUTPUT_PROVIDES_SAMPLES != 0,
            output_buffer_size: info.cbSize.max(width * height * 3 / 2 + 4096),
            negotiated: false,
            input_type_set: false,
        };
        dec.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING);
        dec.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM);
        Ok(dec)
    }

    fn message(&mut self, msg: MFT_MESSAGE_TYPE) {
        unsafe {
            let _ = self.transform.ProcessMessage(msg, 0);
        }
    }

    fn ensure_input_type(&mut self) -> Result<()> {
        if self.input_type_set {
            return Ok(());
        }
        unsafe {
            let in_type: IMFMediaType = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, INTERLACE_PROGRESSIVE)?;
            MFSetAttributeSize(&in_type, &MF_MT_FRAME_SIZE, self.width, self.height)?;
            self.transform.SetInputType(0, &in_type, 0).context("解码器 SetInputType")?;
        }
        self.input_type_set = true;
        Ok(())
    }

    /// Feed one Annex-B access unit and return every picture that became available.
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<Nv12Frame>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_input_type()?;
        let sample = unsafe { bytes_sample(data)? };
        let mut attempts = 0;
        loop {
            attempts += 1;
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    let frames = self.drain()?;
                    if !frames.is_empty() {
                        return Ok(frames);
                    }
                    if attempts > 32 {
                        return Err(anyhow!("解码器拒绝输入: {e}"));
                    }
                }
                Err(e) => return Err(anyhow!("解码器 ProcessInput 失败: {e}")),
            }
        }
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<Nv12Frame>> {
        let mut frames = Vec::new();
        loop {
            let mut buffer = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let owned;
            if !self.provides_samples {
                owned = Some(unsafe { output_sample(self.output_buffer_size)? });
                buffer.pSample = std::mem::ManuallyDrop::new(owned.clone());
            }
            let mut status = 0u32;
            let res =
                unsafe { self.transform.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status) };
            let produced = unsafe { std::mem::ManuallyDrop::take(&mut buffer.pSample) };
            let produced = produced.or(owned);
            match res {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    if !self.negotiated {
                        self.negotiate_output()?;
                    }
                    continue;
                }
                Err(e) => return Err(anyhow!("解码器 ProcessOutput 失败: {e}")),
            }
            let Some(produced) = produced else { break };
            if let Some(frame) = unsafe { nv12_from_sample(&produced, self.width, self.height) }? {
                frames.push(frame);
            }
        }
        Ok(frames)
    }

    fn negotiate_output(&mut self) -> Result<()> {
        unsafe {
            let out_type = self.transform.GetOutputAvailableType(0, 0).context("GetOutputAvailableType")?;
            self.transform.SetOutputType(0, &out_type, 0)?;
            if let Ok(size) = out_type.GetUINT64(&MF_MT_FRAME_SIZE) {
                self.width = (size >> 32) as u32;
                self.height = (size & 0xFFFF_FFFF) as u32;
                let stride = out_type.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(self.width);
                debug!("解码输出 {}x{} stride {}", self.width, self.height, stride);
            }
        }
        self.negotiated = true;
        Ok(())
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

impl Drop for MfDecoder {
    fn drop(&mut self) {
        self.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM);
        unsafe {
            let _ = self.transform.SetInputType(0, None, 0);
        }
        mf_shutdown();
    }
}

unsafe fn bytes_sample(data: &[u8]) -> Result<IMFSample> {
    let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
    let mut ptr = ptr::null_mut();
    buffer.Lock(&mut ptr, None, None)?;
    ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
    buffer.Unlock()?;
    buffer.SetCurrentLength(data.len() as u32)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    Ok(sample)
}

unsafe fn nv12_from_sample(sample: &IMFSample, width: u32, height: u32) -> Result<Option<Nv12Frame>> {
    let buffer: IMFMediaBuffer = sample.ConvertToContiguousBuffer()?;
    let mut ptr = ptr::null_mut();
    let mut len = 0u32;
    buffer.Lock(&mut ptr, None, Some(&mut len))?;
    let y_size = (width * height) as usize;
    let uv_size = (width * height.div_ceil(2)) as usize;
    let expected = y_size + uv_size;
    let mut out = Vec::with_capacity(expected);
    if (len as usize) >= expected + width as usize * 8 {
        // Padded stride: copy row by row using the inferred stride.
        let stride = (len as usize - uv_size) / height as usize;
        for row in 0..height as usize {
            out.extend_from_slice(std::slice::from_raw_parts(ptr.add(row * stride), width as usize));
        }
        for row in 0..(height as usize / 2) {
            let off = stride * height as usize + row * stride;
            out.extend_from_slice(std::slice::from_raw_parts(ptr.add(off), width as usize));
        }
    } else {
        out.extend_from_slice(std::slice::from_raw_parts(ptr, expected.min(len as usize)));
        out.truncate(expected);
    }
    buffer.Unlock()?;
    Ok(Nv12Frame::from_packed(width, height, out, 0))
}
