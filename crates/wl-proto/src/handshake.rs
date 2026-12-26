//! Handshake messages. All of them travel as plaintext payloads of the
//! corresponding packet type; the `Confirm` payload is authenticated with a
//! key derived from the ECDH secret, so it cannot be forged.

use crate::codec::{Reader, Result, Writer};

pub mod role {
    pub const SENDER: u8 = 1;
    pub const RECEIVER: u8 = 2;
}

pub mod caps {
    pub const HARDWARE_H264: u32 = 1 << 0;
    pub const HARDWARE_HEVC: u32 = 1 << 1;
    /// Peer can render a single captured window on a shaped, click-through surface.
    pub const WINDOW_MODE: u32 = 1 << 2;
    /// Peer can show the stream as a real extended display (IddCx / CGVirtualDisplay).
    pub const VIRTUAL_DISPLAY: u32 = 1 << 3;
    pub const AUDIO: u32 = 1 << 4;
    pub const INPUT_INJECTION: u32 = 1 << 5;
    pub const CURSOR_OVERLAY: u32 = 1 << 6;
    pub const HDR: u32 = 1 << 7;
    pub const UHD_4K: u32 = 1 << 8;
}

pub mod transport_mode {
    pub const AUTO: u8 = 0;
    pub const WLAN: u8 = 1;
    pub const BLUETOOTH: u8 = 2;
}

/// `Hello` (sender -> receiver), packet type 0x01.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub min_version: u8,
    pub max_version: u8,
    pub role: u8,
    pub public_key: [u8; 32],
    pub salt: [u8; 4],
    pub peer_id: [u8; 16],
    pub caps: u32,
    pub device_name: String,
    pub preferred_transport: u8,
}

impl Hello {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(128);
        w.u8(self.min_version)
            .u8(self.max_version)
            .u8(self.role)
            .u8(0)
            .bytes(&self.public_key)
            .bytes(&self.salt)
            .bytes(&self.peer_id)
            .u32(self.caps)
            .u8(self.preferred_transport)
            .u8(0)
            .u8(0)
            .u8(0)
            .str(&self.device_name);
        w.into_vec()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let min_version = r.u8("hello.min_version")?;
        let max_version = r.u8("hello.max_version")?;
        let role = r.u8("hello.role")?;
        let _ = r.u8("hello.reserved")?;
        let public_key = r.array32("hello.pubkey")?;
        let salt = r.array4("hello.salt")?;
        let peer_id = r.array16("hello.peer_id")?;
        let caps = r.u32("hello.caps")?;
        let preferred_transport = r.u8("hello.transport")?;
        let _ = r.bytes(3, "hello.reserved2")?;
        let device_name = r.str("hello.name")?;
        Ok(Self {
            min_version,
            max_version,
            role,
            public_key,
            salt,
            peer_id,
            caps,
            device_name,
            preferred_transport,
        })
    }
}

/// `HelloAck` (receiver -> sender), packet type 0x02.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloAck {
    pub version: u8,
    pub role: u8,
    pub public_key: [u8; 32],
    pub salt: [u8; 4],
    pub peer_id: [u8; 16],
    /// Intersection of both capability sets.
    pub caps: u32,
    pub device_name: String,
    pub transport: u8,
}

impl HelloAck {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(128);
        w.u8(self.version)
            .u8(self.role)
            .u8(0)
            .u8(0)
            .bytes(&self.public_key)
            .bytes(&self.salt)
            .bytes(&self.peer_id)
            .u32(self.caps)
            .u8(self.transport)
            .u8(0)
            .u8(0)
            .u8(0)
            .str(&self.device_name);
        w.into_vec()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let version = r.u8("ack.version")?;
        let role = r.u8("ack.role")?;
        let _ = r.u8("ack.reserved")?;
        let _ = r.u8("ack.reserved")?;
        let public_key = r.array32("ack.pubkey")?;
        let salt = r.array4("ack.salt")?;
        let peer_id = r.array16("ack.peer_id")?;
        let caps = r.u32("ack.caps")?;
        let transport = r.u8("ack.transport")?;
        let _ = r.bytes(3, "ack.reserved2")?;
        let device_name = r.str("ack.name")?;
        Ok(Self { version, role, public_key, salt, peer_id, caps, device_name, transport })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_roundtrip() {
        let h = Hello {
            min_version: 1,
            max_version: 1,
            role: role::SENDER,
            public_key: [9u8; 32],
            salt: [1, 2, 3, 4],
            peer_id: [7u8; 16],
            caps: caps::HARDWARE_H264 | caps::WINDOW_MODE,
            device_name: "Windows-工作站".into(),
            preferred_transport: transport_mode::AUTO,
        };
        assert_eq!(Hello::decode(&h.encode()).unwrap(), h);
    }

    #[test]
    fn ack_roundtrip() {
        let a = HelloAck {
            version: 1,
            role: role::RECEIVER,
            public_key: [3u8; 32],
            salt: [4, 3, 2, 1],
            peer_id: [8u8; 16],
            caps: caps::UHD_4K,
            device_name: "MacBook Pro".into(),
            transport: transport_mode::WLAN,
        };
        assert_eq!(HelloAck::decode(&a.encode()).unwrap(), a);
    }
}
