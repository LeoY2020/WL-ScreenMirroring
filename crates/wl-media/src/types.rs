//! Codec independent frame and configuration types.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

impl VideoCodec {
    pub fn wire_id(self) -> u8 {
        match self {
            VideoCodec::H264 => 0,
            VideoCodec::Hevc => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    /// Seconds between forced keyframes; the protocol also asks for a keyframe on
    /// request (packet loss, new viewer).
    pub keyframe_interval_s: u32,
    /// Low latency mode: no B frames, no look-ahead.
    pub low_latency: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 10_000,
            codec: VideoCodec::H264,
            keyframe_interval_s: 2,
            low_latency: true,
        }
    }
}

/// One plane packed NV12 frame (Y plane then interleaved UV plane), CPU memory.
#[derive(Clone)]
pub struct Nv12Frame {
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub data: Vec<u8>,
    pub timestamp_us: i64,
}

impl Nv12Frame {
    pub fn new(width: u32, height: u32, timestamp_us: i64) -> Self {
        let stride_y = width;
        let stride_uv = width;
        let size = (stride_y * height + stride_uv * height.div_ceil(2)) as usize;
        Self {
            width,
            height,
            stride_y,
            stride_uv,
            data: vec![0u8; size],
            timestamp_us,
        }
    }

    /// Wrap a tightly packed NV12 buffer that came from the GPU or the decoder.
    pub fn from_packed(width: u32, height: u32, data: Vec<u8>, timestamp_us: i64) -> Option<Self> {
        let need = (width * height + width * height.div_ceil(2)) as usize;
        if data.len() < need {
            return None;
        }
        Some(Self {
            width,
            height,
            stride_y: width,
            stride_uv: width,
            data,
            timestamp_us,
        })
    }
}

impl std::fmt::Debug for Nv12Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nv12Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.data.len())
            .field("timestamp_us", &self.timestamp_us)
            .finish()
    }
}

/// One encoded access unit in Annex-B byte stream format.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub timestamp_us: i64,
}

/// BGRA -> NV12 conversion on the CPU, used when no D3D11 video processor is
/// available. Kept simple and cache friendly; the GPU path in `wl-capture` is the
/// one used in production.
pub fn bgra_to_nv12_cpu(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    out: &mut Nv12Frame,
) {
    let w = width as usize;
    let h = height as usize;
    out.stride_y = width;
    out.stride_uv = width;
    let y_plane = &mut out.data[..w * h];
    let uv_start = w * h;
    let uv_plane = &mut out.data[uv_start..uv_start + w * (h / 2)];
    for row in 0..h {
        let src = &bgra[row * stride as usize..row * stride as usize + w * 4];
        let dst = &mut y_plane[row * w..row * w + w];
        for (x, px) in src.chunks_exact(4).enumerate() {
            let b = px[0] as i32;
            let g = px[1] as i32;
            let r = px[2] as i32;
            // BT.709 limited range luma
            let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            dst[x] = y.clamp(0, 255) as u8;
        }
    }
    for row in 0..h / 2 {
        let src_row0 = (row * 2) * stride as usize;
        let src_row1 = src_row0 + stride as usize;
        let dst = &mut uv_plane[row * w..row * w + w];
        for x in 0..w / 2 {
            let p0 = &bgra[src_row0 + x * 8..src_row0 + x * 8 + 8];
            let p1 = &bgra[src_row1 + x * 8..src_row1 + x * 8 + 8];
            let mut r = 0i32;
            let mut g = 0i32;
            let mut b = 0i32;
            for px in [p0, p1] {
                r += px[2] as i32 + px[6] as i32;
                g += px[1] as i32 + px[5] as i32;
                b += px[0] as i32 + px[4] as i32;
            }
            r /= 4;
            g /= 4;
            b /= 4;
            let u = ((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            dst[x * 2] = u.clamp(0, 255) as u8;
            dst[x * 2 + 1] = v.clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_conversion_produces_plane_sizes() {
        let (w, h) = (64u32, 32u32);
        let bgra = vec![0x80u8; (w * h * 4) as usize];
        let mut out = Nv12Frame::new(w, h, 0);
        bgra_to_nv12_cpu(&bgra, w, h, w * 4, &mut out);
        assert_eq!(out.data.len(), (w * h + w * (h / 2)) as usize);
        // Neutral grey maps to luma ~128.
        assert!((100..160).contains(&out.data[0]));
    }

    #[test]
    fn packed_wrap_rejects_short_buffers() {
        assert!(Nv12Frame::from_packed(4, 4, vec![0; 4 * 4 + 8], 0).is_some());
        assert!(Nv12Frame::from_packed(4, 4, vec![0; 10], 0).is_none());
    }
}
