use crate::codec::{ProtocolError, Reader, Result, Writer};

/// ASCII "WLM1" read as little-endian u32.
pub const MAGIC: u32 = 0x314D_4C57;
pub const PROTOCOL_VERSION: u8 = 1;
/// Fixed header size in bytes.
pub const HEADER_LEN: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    /// Sender -> receiver, first packet of the handshake.
    Hello = 0x01,
    /// Receiver -> sender, answers a `Hello`.
    HelloAck = 0x02,
    /// Both directions, proves knowledge of the shared secret.
    Confirm = 0x03,
    /// Both directions, handshake finished.
    Established = 0x04,
    /// Refusal, payload carries a reason string.
    Refuse = 0x05,
    /// Encrypted control message (reliable).
    Control = 0x10,
    /// Encrypted transport feedback (unreliable, sent frequently).
    Feedback = 0x11,
    /// Encrypted input event (reliable while reverse control is on).
    Input = 0x12,
    /// Encrypted video chunk (unreliable).
    MediaVideo = 0x20,
    /// Encrypted audio chunk (unreliable).
    MediaAudio = 0x21,
    Ping = 0x30,
    Pong = 0x31,
    Bye = 0x32,
}

impl PacketType {
    pub fn from_u8(v: u8) -> Result<Self> {
        use PacketType::*;
        Ok(match v {
            0x01 => Hello,
            0x02 => HelloAck,
            0x03 => Confirm,
            0x04 => Established,
            0x05 => Refuse,
            0x10 => Control,
            0x11 => Feedback,
            0x12 => Input,
            0x20 => MediaVideo,
            0x21 => MediaAudio,
            0x30 => Ping,
            0x31 => Pong,
            0x32 => Bye,
            other => return Err(ProtocolError::UnknownPacketType(other)),
        })
    }

    pub fn is_encrypted_payload(self) -> bool {
        matches!(
            self,
            PacketType::Control
                | PacketType::Feedback
                | PacketType::Input
                | PacketType::MediaVideo
                | PacketType::MediaAudio
                | PacketType::Bye
        )
    }
}

pub mod flags {
    /// Video chunk belongs to a keyframe.
    pub const KEYFRAME: u8 = 0x01;
    /// Payload is AEAD protected.
    pub const ENCRYPTED: u8 = 0x02;
    /// Re-sent packet (retransmission or NACK answer).
    pub const RETRANSMIT: u8 = 0x04;
    /// Media chunk is a FEC parity chunk.
    pub const FEC_PARITY: u8 = 0x08;
    /// Control packet needs an acknowledgement.
    pub const RELIABLE: u8 = 0x10;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PacketHeader {
    pub ptype: u8,
    pub flags: u8,
    /// Random per session id, 0 while the handshake is running.
    pub session: u32,
    /// Monotonic, per direction and session, never reused (also the AEAD nonce counter).
    pub seq: u32,
    /// Sender monotonic clock in milliseconds (used for RTT estimation).
    pub ts_ms: u32,
    /// Packet type specific scratch value (frame id, control id, ...).
    pub aux: u32,
}

impl PacketHeader {
    pub fn new(ptype: PacketType, seq: u32, ts_ms: u32) -> Self {
        Self { ptype: ptype as u8, flags: 0, session: 0, seq, ts_ms, aux: 0 }
    }

    pub fn packet_type(&self) -> Result<PacketType> {
        PacketType::from_u8(self.ptype)
    }

    pub fn flag(&self, mask: u8) -> bool {
        self.flags & mask != 0
    }

    pub fn set_flag(&mut self, mask: u8, on: bool) {
        if on {
            self.flags |= mask;
        } else {
            self.flags &= !mask;
        }
    }

    pub fn encode(&self, w: &mut Writer) {
        w.u32(MAGIC)
            .u8(PROTOCOL_VERSION)
            .u8(self.ptype)
            .u8(self.flags)
            .u8(HEADER_LEN as u8)
            .u32(self.session)
            .u32(self.seq)
            .u32(self.ts_ms)
            .u32(self.aux);
    }

    /// Peek at the header of an incoming datagram without consuming it.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let magic = r.u32("magic")?;
        if magic != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        let ver = r.u8("version")?;
        if ver != PROTOCOL_VERSION {
            return Err(ProtocolError::UnsupportedVersion(ver));
        }
        let ptype = r.u8("packet type")?;
        PacketType::from_u8(ptype)?;
        let flags = r.u8("flags")?;
        let hdr_len = r.u8("header len")?;
        if hdr_len as usize != HEADER_LEN {
            return Err(ProtocolError::Range("header len"));
        }
        Ok(Self {
            ptype,
            flags,
            session: r.u32("session")?,
            seq: r.u32("seq")?,
            ts_ms: r.u32("ts")?,
            aux: r.u32("aux")?,
        })
    }

    pub fn size() -> usize {
        HEADER_LEN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let mut h = PacketHeader::new(PacketType::MediaVideo, 4242, 123_456);
        h.session = 0xDEAD_BEEF;
        h.aux = 77;
        h.set_flag(flags::KEYFRAME, true);
        let mut w = Writer::new();
        h.encode(&mut w);
        let buf = w.into_vec();
        assert_eq!(buf.len(), HEADER_LEN);
        assert_eq!(PacketHeader::decode(&buf).unwrap(), h);
    }

    #[test]
    fn rejects_foreign_datagrams() {
        let mut w = Writer::new();
        w.u32(0x1234_5678).bytes(&[0u8; 20]);
        assert_eq!(PacketHeader::decode(w.as_slice()), Err(ProtocolError::BadMagic));
    }
}
