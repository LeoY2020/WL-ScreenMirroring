//! UDP transport for WL-ScreenMirroring: handshake, reliable control channel,
//! unreliable video channel with NACK repair and adaptive bitrate feedback.

pub mod handshake;
pub mod reliability;
pub mod session;
pub mod socket;

pub use handshake::{perform_handshake, HandshakeConfig, PeerInfo};
pub use session::{NetEvent, NetSession, SessionConfig};
pub use socket::PacketIo;
