//! Reverse control: injects the viewer's mouse/keyboard into the captured source.

use anyhow::Result;
use wl_proto::input::InputEvent;

/// Rectangle of the mirrored content in desktop coordinates.
#[derive(Debug, Clone, Copy)]
pub struct InjectTarget {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl InjectTarget {
    /// Map a normalised position (0..=65535) to absolute screen coordinates.
    fn to_screen(&self, nx: u16, ny: u16) -> (i32, i32) {
        let x = self.x + (nx as i64 * self.width.max(1) as i64 / 65535) as i32;
        let y = self.y + (ny as i64 * self.height.max(1) as i64 / 65535) as i32;
        (x, y)
    }
}

#[cfg(windows)]
pub fn inject(event: InputEvent, target: InjectTarget) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    unsafe fn absolute(x: i32, y: i32) -> (i32, i32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        (
            ((x - vx) as i64 * 65535 / (vw as i64 - 1).max(1)) as i32,
            ((y - vy) as i64 * 65535 / (vh as i64 - 1).max(1)) as i32,
        )
    }

    unsafe fn send(input: INPUT) -> Result<()> {
        let sent = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        if sent == 0 {
            anyhow::bail!("SendInput 失败");
        }
        Ok(())
    }

    unsafe fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    unsafe fn key(vk: u16, down: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: if down { KEYBD_EVENT_FLAGS::default() } else { KEYEVENTF_KEYUP },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    unsafe {
        match event {
            InputEvent::MouseMove { x, y } => {
                let (sx, sy) = target.to_screen(x, y);
                let (ax, ay) = absolute(sx, sy);
                send(mouse(
                    ax,
                    ay,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ))?;
            }
            InputEvent::MouseButton { button, down } => {
                let flag = match (button, down) {
                    (0, true) => MOUSEEVENTF_LEFTDOWN,
                    (0, false) => MOUSEEVENTF_LEFTUP,
                    (1, true) => MOUSEEVENTF_RIGHTDOWN,
                    (1, false) => MOUSEEVENTF_RIGHTUP,
                    (2, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (2, false) => MOUSEEVENTF_MIDDLEUP,
                    (3, true) => MOUSEEVENTF_XDOWN,
                    (3, false) => MOUSEEVENTF_XUP,
                    (4, true) => MOUSEEVENTF_XDOWN,
                    (4, false) => MOUSEEVENTF_XUP,
                    _ => return Ok(()),
                };
                let data = if button >= 3 {
                    if button == 4 {
                        2
                    } else {
                        1
                    }
                } else {
                    0
                };
                send(mouse(0, 0, data, flag))?;
            }
            InputEvent::MouseWheel { dx, dy } => {
                if dy != 0 {
                    send(mouse(0, 0, dy as i32, MOUSEEVENTF_WHEEL))?;
                }
                if dx != 0 {
                    send(mouse(0, 0, dx as i32, MOUSEEVENTF_HWHEEL))?;
                }
            }
            InputEvent::Key { vk, down, .. } => {
                send(key(vk, down))?;
            }
            InputEvent::Modifiers { .. } => {}
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn inject(_event: InputEvent, _target: InjectTarget) -> Result<()> {
    anyhow::bail!("当前平台不支持反向操控");
}
