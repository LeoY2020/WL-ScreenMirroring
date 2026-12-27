//! Per window capture.
//!
//! `PrintWindow` with `PW_RENDERFULLCONTENT` works for both GDI and GPU rendered
//! windows on Windows 10+, which keeps this path simple and dependency free. When a
//! window cannot be captured that way (protection, DRM) the caller falls back to a
//! desktop duplication crop.

#![cfg(windows)]

use std::mem::size_of;
use std::ptr;

use anyhow::{anyhow, bail, Context, Result};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE,
    WS_EX_TOOLWINDOW,
};

/// `PW_RENDERFULLCONTENT`：让 PrintWindow 也抓取 DirectComposition 渲染的内容。
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

// windows crate 把 PrintWindow 放在 Win32::Storage::Xps 下，这里直接链接 user32，
// 避免额外的 feature 依赖。
#[link(name = "user32")]
extern "system" {
    fn PrintWindow(hwnd: HWND, hdcblt: HDC, nflags: u32) -> BOOL;
}

use crate::types::{BgraFrame, WindowInfo};

struct EnumCtx {
    items: Vec<WindowInfo>,
    skip_pid: u32,
}

pub fn list_windows() -> Result<Vec<WindowInfo>> {
    let mut ctx = EnumCtx { items: Vec::new(), skip_pid: std::process::id() };
    unsafe {
        EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize))
            .ok()
            .context("EnumWindows")?;
    }
    ctx.items.sort_by(|a, b| a.title.cmp(&b.title));
    Ok(ctx.items)
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if let Some(info) = inspect(hwnd, ctx.skip_pid) {
        ctx.items.push(info);
    }
    TRUE
}

unsafe fn inspect(hwnd: HWND, skip_pid: u32) -> Option<WindowInfo> {
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return None;
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return None;
    }
    // Skip cloaked windows (UWP ghosts, other virtual desktops).
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return None;
    }
    let title_len = GetWindowTextLengthW(hwnd);
    if title_len == 0 {
        return None;
    }
    let mut buf = vec![0u16; title_len as usize + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    let title = String::from_utf16_lossy(&buf[..copied as usize]);
    if title.trim().is_empty() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == skip_pid {
        return None;
    }
    let mut rect = RECT::default();
    GetWindowRect(hwnd, &mut rect).ok()?;
    let width = (rect.right - rect.left).max(0) as u32;
    let height = (rect.bottom - rect.top).max(0) as u32;
    if width < 32 || height < 32 {
        return None;
    }
    Some(WindowInfo {
        hwnd: hwnd.0 as u64,
        title,
        pid,
        x: rect.left,
        y: rect.top,
        width,
        height,
        visible: true,
    })
}

pub struct WindowCapture {
    hwnd: HWND,
    width: u32,
    height: u32,
    dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    data: Vec<u8>,
}

// The raw GDI handles are only touched from the capture thread.
unsafe impl Send for WindowCapture {}

impl WindowCapture {
    pub fn new(hwnd: u64) -> Result<Self> {
        let hwnd = HWND(hwnd as isize);
        if hwnd.0 == 0 {
            bail!("无效的窗口句柄");
        }
        unsafe {
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client).context("GetClientRect")?;
            let width = (client.right - client.left).max(1) as u32;
            let height = (client.bottom - client.top).max(1) as u32;

            let dc = GetDC(hwnd);
            if dc.0 == 0 {
                bail!("GetDC 失败");
            }
            let mem_dc = CreateCompatibleDC(dc);
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .context("CreateDIBSection")?;
            let old = SelectObject(mem_dc, bitmap);
            Ok(Self {
                hwnd,
                width,
                height,
                dc,
                mem_dc,
                bitmap,
                old,
                bits: bits as *mut u8,
                data: Vec::new(),
            })
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Capture the window contents. Returns `None` when the window is minimised.
    pub fn capture(&mut self) -> Result<Option<BgraFrame>> {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                return Ok(None);
            }
            let mut client = RECT::default();
            GetClientRect(self.hwnd, &mut client).context("GetClientRect")?;
            let width = (client.right - client.left).max(1) as u32;
            let height = (client.bottom - client.top).max(1) as u32;
            if width != self.width || height != self.height {
                self.resize(width, height)?;
            }
            if PrintWindow(self.hwnd, self.mem_dc, PW_RENDERFULLCONTENT).as_bool() {
                let stride = self.width * 4;
                let size = (stride * self.height) as usize;
                self.data.resize(size, 0);
                // GDI leaves the alpha channel untouched; force it opaque so the
                // renderer does not show transparent holes.
                ptr::copy_nonoverlapping(self.bits, self.data.as_mut_ptr(), size);
                for px in self.data.chunks_exact_mut(4) {
                    px[3] = 0xFF;
                }
                Ok(Some(BgraFrame {
                    width: self.width,
                    height: self.height,
                    stride,
                    data: std::mem::take(&mut self.data),
                    timestamp_us: crate::monitor::now_us(),
                    cursor: None,
                }))
            } else {
                Err(anyhow!("PrintWindow 失败（窗口可能受保护）"))
            }
        }
    }

    unsafe fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        SelectObject(self.mem_dc, self.old);
        let _ = DeleteObject(self.bitmap);
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = ptr::null_mut();
        let bitmap = CreateDIBSection(self.mem_dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        self.old = SelectObject(self.mem_dc, bitmap);
        self.bitmap = bitmap;
        self.bits = bits as *mut u8;
        self.width = width;
        self.height = height;
        Ok(())
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            ReleaseDC(self.hwnd, self.dc);
        }
    }
}
