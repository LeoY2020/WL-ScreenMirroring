//! Input events for reverse control, sent from the display side to the sender.

use crate::codec::{ProtocolError, Reader, Result, Writer};

pub mod ev {
    pub const MOUSE_MOVE: u8 = 0x01;
    pub const MOUSE_BUTTON: u8 = 0x02;
    pub const MOUSE_WHEEL: u8 = 0x03;
    pub const KEY: u8 = 0x04;
    pub const MODIFIERS: u8 = 0x05;
}

pub mod button {
    pub const LEFT: u8 = 0;
    pub const RIGHT: u8 = 1;
    pub const MIDDLE: u8 = 2;
    pub const X1: u8 = 3;
    pub const X2: u8 = 4;
}

pub mod modifier {
    pub const SHIFT: u8 = 1 << 0;
    pub const CONTROL: u8 = 1 << 1;
    pub const ALT: u8 = 1 << 2;
    pub const META: u8 = 1 << 3;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    /// Absolute position inside the transmitted picture, 0..=65535 per axis.
    MouseMove { x: u16, y: u16 },
    MouseButton { button: u8, down: bool },
    MouseWheel { dx: i16, dy: i16 },
    /// Virtual key code as defined by the platform neutral table in `wl-core::input`.
    Key { vk: u16, down: bool, modifiers: u8 },
    Modifiers { state: u8 },
}

impl InputEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(12);
        match *self {
            InputEvent::MouseMove { x, y } => {
                w.u8(ev::MOUSE_MOVE).u8(0).u16(x).u16(y);
            }
            InputEvent::MouseButton { button, down } => {
                w.u8(ev::MOUSE_BUTTON).u8(button).bool(down);
            }
            InputEvent::MouseWheel { dx, dy } => {
                w.u8(ev::MOUSE_WHEEL).u8(0).i16(dx).i16(dy);
            }
            InputEvent::Key { vk, down, modifiers } => {
                w.u8(ev::KEY).u8(0).u16(vk).bool(down).u8(modifiers);
            }
            InputEvent::Modifiers { state } => {
                w.u8(ev::MODIFIERS).u8(state);
            }
        }
        w.into_vec()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let t = r.u8("input.tag")?;
        Ok(match t {
            ev::MOUSE_MOVE => {
                let _ = r.u8("input.reserved")?;
                InputEvent::MouseMove { x: r.u16("input.x")?, y: r.u16("input.y")? }
            }
            ev::MOUSE_BUTTON => {
                let button = r.u8("input.button")?;
                InputEvent::MouseButton { button, down: r.bool("input.down")? }
            }
            ev::MOUSE_WHEEL => {
                let _ = r.u8("input.reserved")?;
                InputEvent::MouseWheel { dx: r.i16("input.dx")?, dy: r.i16("input.dy")? }
            }
            ev::KEY => {
                let _ = r.u8("input.reserved")?;
                let vk = r.u16("input.vk")?;
                let down = r.bool("input.down")?;
                let modifiers = r.u8("input.mods")?;
                InputEvent::Key { vk, down, modifiers }
            }
            ev::MODIFIERS => InputEvent::Modifiers { state: r.u8("input.state")? },
            other => return Err(ProtocolError::UnknownPacketType(other)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        for ev in [
            InputEvent::MouseMove { x: 0, y: 65535 },
            InputEvent::MouseButton { button: button::LEFT, down: true },
            InputEvent::MouseWheel { dx: -1, dy: 120 },
            InputEvent::Key { vk: 0x41, down: false, modifiers: modifier::SHIFT },
            InputEvent::Modifiers { state: modifier::ALT | modifier::CONTROL },
        ] {
            assert_eq!(InputEvent::decode(&ev.encode()).unwrap(), ev);
        }
    }
}
