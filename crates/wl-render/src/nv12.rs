//! NV12 -> BGRA conversion used by the window renderer.
//!
//! The conversion is scalar but memory friendly (row wise, no per pixel allocation),
//! which is enough for 1080p60 on a modern CPU. A D3D11 video processor path can
//! replace this later without touching the callers.

/// Convert one packed NV12 frame into a BGRA8 buffer.
pub fn nv12_to_bgra(src: &[u8], width: u32, height: u32, dst: &mut Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    let need = w * h * 4;
    if dst.len() < need {
        dst.resize(need, 0);
    }
    let y_plane = &src[..w * h];
    let uv = &src[w * h..];
    for row in 0..h {
        let y_row = &y_plane[row * w..row * w + w];
        let uv_row = &uv[(row / 2) * w..(row / 2) * w + w];
        let out_row = &mut dst[row * w * 4..(row + 1) * w * 4];
        for x in 0..w {
            let y = y_row[x] as i32 - 16;
            let u = uv_row[(x & !1)] as i32 - 128;
            let v = uv_row[(x & !1) + 1] as i32 - 128;
            // BT.709 limited range -> full range RGB
            let y = (y * 1191) >> 10;
            let r = y + ((1634 * v) >> 10);
            let g = y - ((401 * u + 832 * v) >> 10);
            let b = y + ((2065 * u) >> 10);
            let px = &mut out_row[x * 4..x * 4 + 4];
            px[0] = b.clamp(0, 255) as u8;
            px[1] = g.clamp(0, 255) as u8;
            px[2] = r.clamp(0, 255) as u8;
            px[3] = 0xFF;
        }
    }
}

/// Write directly into an externally owned BGRA buffer.
pub fn nv12_to_bgra_into(src: &[u8], width: u32, height: u32, dst: &mut [u8]) {
    let w = width as usize;
    let h = height as usize;
    assert!(dst.len() >= w * h * 4, "destination buffer too small");
    let y_plane = &src[..w * h];
    let uv = &src[w * h..];
    for row in 0..h {
        let y_row = &y_plane[row * w..row * w + w];
        let uv_row = &uv[(row / 2) * w..(row / 2) * w + w];
        let out_row = &mut dst[row * w * 4..(row + 1) * w * 4];
        for x in 0..w {
            let y = y_row[x] as i32 - 16;
            let u = uv_row[x & !1] as i32 - 128;
            let v = uv_row[(x & !1) + 1] as i32 - 128;
            let y = (y * 1191) >> 10;
            let r = y + ((1634 * v) >> 10);
            let g = y - ((401 * u + 832 * v) >> 10);
            let b = y + ((2065 * u) >> 10);
            let px = &mut out_row[x * 4..x * 4 + 4];
            px[0] = b.clamp(0, 255) as u8;
            px[1] = g.clamp(0, 255) as u8;
            px[2] = r.clamp(0, 255) as u8;
            px[3] = 0xFF;
        }
    }
}

/// Build a pure grey NV12 frame, used by tests and by the "no signal" placeholder.
pub fn grey_nv12(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![16u8; (width * height) as usize];
    buf.extend(std::iter::repeat(128u8).take((width * height.div_ceil(2)) as usize));
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_grey_to_neutral_rgb() {
        let frame = grey_nv12(8, 8);
        let mut bgra = Vec::new();
        nv12_to_bgra(&frame, 8, 8, &mut bgra);
        assert_eq!(bgra.len(), 8 * 8 * 4);
        for px in bgra.chunks_exact(4) {
            assert!(px[0] <= 2 && px[1] <= 2 && px[2] <= 2, "black expected, got {px:?}");
            assert_eq!(px[3], 0xFF);
        }
    }

    #[test]
    fn into_matches_vec_version() {
        let frame = grey_nv12(4, 4);
        let mut a = Vec::new();
        nv12_to_bgra(&frame, 4, 4, &mut a);
        let mut b = vec![0u8; 4 * 4 * 4];
        nv12_to_bgra_into(&frame, 4, 4, &mut b);
        assert_eq!(a, b);
    }
}
