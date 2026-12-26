//! Minimal win32 mirror window with optional click-through and rounded shape.

#![cfg(windows)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use anyhow::{bail, Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateRoundRectRgn, DeleteDC, DeleteObject,
    EndPaint, GetDC, ReleaseDC, SelectObject, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetKeyState,
    LoadCursorW, PeekMessageW, RegisterClassW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, UpdateWindow, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW,
    MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOW, WNDCLASSW, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
    WM_XBUTTONUP, SetWindowRgn, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    WS_VISIBLE,
};

use wl_media::Nv12Frame;

/// DWM corner preference attribute (Windows 11).
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUND: i32 = 2;

#[derive(Debug, Clone)]
pub struct WindowOptions {
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Let mouse events pass through to whatever is below the window.
    pub click_through: bool,
    pub topmost: bool,
    pub borderless: bool,
    /// Round the window corners (Windows 11 style) and shape the window region.
    pub rounded: bool,
    pub show_in_taskbar: bool,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            title: "WL Screen Mirroring".into(),
            x: 100,
            y: 100,
            width: 1280,
            height: 720,
            click_through: false,
            topmost: false,
            borderless: true,
            rounded: true,
            show_in_taskbar: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowEvent {
    Close,
    MouseMove { x: i32, y: i32, norm_x: u16, norm_y: u16 },
    MouseButton { button: u8, down: bool },
    MouseWheel { dx: i16, dy: i16 },
    Key { vk: u16, down: bool, modifiers: u8 },
    FocusLost,
}

struct State {
    events: RefCell<Vec<WindowEvent>>,
    closing: Cell<bool>,
    click_through: Cell<bool>,
}

pub struct MirrorWindow {
    hwnd: HWND,
    state: Box<State>,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u8,
    dib_w: u32,
    dib_h: u32,
    bgra_len: usize,
}

unsafe impl Send for MirrorWindow {}

pub fn init_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

impl MirrorWindow {
    pub fn create(opts: &WindowOptions) -> Result<Self> {
        unsafe {
            let hinstance = HINSTANCE::default();
            let class_name = w!("WLMirrorWindow");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            // Registering twice fails with ERROR_CLASS_ALREADY_EXISTS, which is fine.
            let _ = RegisterClassW(&wc);

            let state = Box::new(State {
                events: RefCell::new(Vec::new()),
                closing: Cell::new(false),
                click_through: Cell::new(opts.click_through),
            });

            let mut ex_style = if opts.show_in_taskbar { WS_EX_APPWINDOW } else { WS_EX_TOOLWINDOW };
            if opts.click_through {
                ex_style |= WS_EX_TRANSPARENT;
            }
            if opts.topmost {
                ex_style |= WS_EX_TOPMOST;
            }
            let style = if opts.borderless {
                WS_POPUP | WS_VISIBLE
            } else {
                windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW | WS_VISIBLE
            };

            let title: Vec<u16> = opts.title.encode_utf16().chain(std::iter::once(0)).collect();
            let hwnd = CreateWindowExW(
                ex_style,
                class_name,
                PCWSTR(title.as_ptr()),
                style,
                opts.x,
                opts.y,
                opts.width as i32,
                opts.height as i32,
                None,
                None,
                hinstance,
                Some(&*state as *const State as *const c_void),
            );
            if hwnd.0.is_null() {
                bail!("CreateWindowExW 失败");
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*state as *const State as isize);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);

            if opts.rounded {
                apply_round_corners(hwnd, 12);
            }

            let dc = GetDC(hwnd);
            let mem_dc = CreateCompatibleDC(dc);
            ReleaseDC(hwnd, dc);
            let (bits, bitmap, old_bitmap) = create_dib(mem_dc, opts.width.max(1), opts.height.max(1))?;

            Ok(Self {
                hwnd,
                state,
                mem_dc,
                bitmap,
                old_bitmap,
                bits,
                dib_w: opts.width.max(1),
                dib_h: opts.height.max(1),
                bgra_len: 0,
            })
        }
    }

    pub fn hwnd(&self) -> u64 {
        self.hwnd.0 as u64
    }

    pub fn is_closing(&self) -> bool {
        self.state.closing.get()
    }

    pub fn set_click_through(&mut self, on: bool) {
        self.state.click_through.set(on);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_topmost(&mut self, on: bool) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                if on { HWND_TOPMOST } else { HWND_TOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Move/resize the window (client area becomes `width x height`).
    pub fn set_bounds(&mut self, x: i32, y: i32, width: u32, height: u32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, width as i32, height as i32, SWP_NOACTIVATE);
        }
    }

    /// Show one decoded frame, stretched to the client area.
    pub fn present(&mut self, frame: &Nv12Frame) -> Result<()> {
        if frame.width == 0 || frame.height == 0 {
            return Ok(());
        }
        if frame.width != self.dib_w || frame.height != self.dib_h {
            self.recreate_dib(frame.width, frame.height)?;
        }
        let size = (frame.width * frame.height * 4) as usize;
        if self.bgra_len < size {
            self.bgra_len = size;
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(self.bits, size) };
        wl_render_nv12_into(&frame.data, frame.width, frame.height, dst);

        unsafe {
            let mut rect = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rect);
            let (cw, ch) = ((rect.right - rect.left).max(1), (rect.bottom - rect.top).max(1));
            let info = dib_info(frame.width, frame.height);
            let dc = GetDC(self.hwnd);
            if !dc.0.is_null() {
                StretchDIBits(
                    dc,
                    0,
                    0,
                    cw,
                    ch,
                    0,
                    0,
                    frame.width as i32,
                    frame.height as i32,
                    Some(self.bits as *const c_void),
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                ReleaseDC(self.hwnd, dc);
            }
        }
        Ok(())
    }

    /// Drain pending window messages. Call this regularly (once per frame).
    pub fn pump(&mut self) -> Vec<WindowEvent> {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        self.state.events.borrow_mut().drain(..).collect()
    }

    pub fn close(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        self.state.closing.set(true);
    }

    fn recreate_dib(&mut self, width: u32, height: u32) -> Result<()> {
        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap);
            let (bits, bitmap, old) = create_dib(self.mem_dc, width, height)?;
            self.bits = bits;
            self.bitmap = bitmap;
            self.old_bitmap = old;
            self.dib_w = width;
            self.dib_h = height;
        }
        Ok(())
    }
}

impl Drop for MirrorWindow {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

fn wl_render_nv12_into(src: &[u8], width: u32, height: u32, dst: &mut [u8]) {
    crate::nv12::nv12_to_bgra_into(src, width, height, dst);
}

fn dib_info(width: u32, height: u32) -> BITMAPINFO {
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
    info
}

unsafe fn create_dib(dc: HDC, width: u32, height: u32) -> Result<(*mut u8, HBITMAP, HGDIOBJ)> {
    let info = dib_info(width, height);
    let mut bits: *mut c_void = ptr::null_mut();
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)
        .context("CreateDIBSection")?;
    if bits.is_null() {
        bail!("DIB 位数据为空");
    }
    let old = SelectObject(dc, bitmap);
    Ok((bits as *mut u8, bitmap, old))
}

unsafe fn apply_round_corners(hwnd: HWND, radius: i32) {
    let pref: i32 = DWMWCP_ROUND;
    let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &pref as *const i32 as *const c_void,
        size_of::<i32>() as u32,
    );
    let mut rect = RECT::default();
    if GetClientRect(hwnd, &mut rect).is_ok() {
        let rgn = CreateRoundRectRgn(0, 0, rect.right + 1, rect.bottom + 1, radius, radius);
        if !rgn.is_invalid() {
            SetWindowRgn(hwnd, rgn, true);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state_ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    let state = if state_ptr != 0 { Some(&*(state_ptr as *const State)) } else { None };

    match msg {
        WM_CLOSE | WM_DESTROY => {
            if let Some(s) = state {
                if !s.closing.get() {
                    s.closing.set(true);
                    s.events.borrow_mut().push(WindowEvent::Close);
                }
            }
            if msg == WM_CLOSE {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            return LRESULT(0);
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            if let Some(s) = state {
                push_mouse_move(s, hwnd, lparam);
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if let Some(s) = state {
                s.events.borrow_mut().push(WindowEvent::MouseButton {
                    button: button_of(msg, wparam),
                    down: true,
                });
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
            if let Some(s) = state {
                s.events.borrow_mut().push(WindowEvent::MouseButton {
                    button: button_of(msg, wparam),
                    down: false,
                });
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            if let Some(s) = state {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                let vertical = msg == WM_MOUSEWHEEL;
                s.events.borrow_mut().push(WindowEvent::MouseWheel {
                    dx: if vertical { 0 } else { delta },
                    dy: if vertical { delta } else { 0 },
                });
            }
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            if let Some(s) = state {
                s.events.borrow_mut().push(WindowEvent::Key {
                    vk: wparam.0 as u16,
                    down: msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN,
                    modifiers: modifier_state(),
                });
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn push_mouse_move(state: &State, hwnd: HWND, lparam: LPARAM) {
    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    let mut rect = RECT::default();
    let (w, h) = unsafe {
        GetClientRect(hwnd, &mut rect).ok();
        ((rect.right - rect.left).max(1), (rect.bottom - rect.top).max(1))
    };
    let norm_x = ((x as i64 * 65535) / w as i64).clamp(0, 65535) as u16;
    let norm_y = ((y as i64 * 65535) / h as i64).clamp(0, 65535) as u16;
    state.events.borrow_mut().push(WindowEvent::MouseMove { x, y, norm_x, norm_y });
}

fn button_of(msg: u32, wparam: WPARAM) -> u8 {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK => 0,
        WM_RBUTTONDOWN | WM_RBUTTONUP => 1,
        WM_MBUTTONDOWN | WM_MBUTTONUP => 2,
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let high = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if high == 2 {
                4
            } else {
                3
            }
        }
        _ => 0,
    }
}

fn modifier_state() -> u8 {
    let mut mods = 0u8;
    unsafe {
        if GetKeyState(0x10) < 0 {
            mods |= 1;
        }
        if GetKeyState(0x11) < 0 {
            mods |= 2;
        }
        if GetKeyState(0x12) < 0 {
            mods |= 4;
        }
        if GetKeyState(0x5B) < 0 || GetKeyState(0x5C) < 0 {
            mods |= 8;
        }
    }
    mods
}
