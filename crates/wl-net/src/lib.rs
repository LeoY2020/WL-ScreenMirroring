//! Transport for WL-ScreenMirroring: handshake, reliable control channel,
//! unreliable video channel with NACK repair and adaptive bitrate feedback.
//!
//! 视频默认走 UDP（WLAN/以太网）；WLAN 不可用时可以用蓝牙 RFCOMM 作为应急链路
//! （`link` 模块把字节流分帧，上层 session 无需感知差异）。

#[cfg(windows)]
pub mod bt;
pub mod handshake;
pub mod link;
pub mod reliability;
pub mod session;
pub mod socket;

pub use handshake::{perform_handshake, HandshakeConfig, PeerInfo};
pub use link::{Duplex, LinkKind, StreamLink};
pub use session::{NetEvent, NetSession, SessionConfig};
pub use socket::PacketIo;
