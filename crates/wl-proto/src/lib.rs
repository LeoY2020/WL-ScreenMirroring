//! Wire protocol shared by the Rust (Windows) and Swift (macOS) implementations.
//!
//! The protocol is deliberately specified with fixed little-endian layouts instead of
//! a language specific serializer so that both sides can be implemented by hand.
//! See `docs/PROTOCOL.md` for the byte level description.

pub mod codec;
pub mod control;
pub mod crypto;
pub mod feedback;
pub mod handshake;
pub mod header;
pub mod input;
pub mod media;

pub use codec::{ProtocolError, Reader, Writer};
pub use crypto::{Identity, TrafficKeys, TransportCipher};
pub use feedback::Feedback;
pub use header::{PacketHeader, PacketType, HEADER_LEN, MAGIC, PROTOCOL_VERSION};
pub use media::{FrameAssembler, MediaChunk, MediaStream, MAX_CHUNK_PAYLOAD};

/// Maximum UDP payload we put on the wire (keeps us below a 1280 byte MTU).
pub const MAX_DATAGRAM: usize = 1200;

/// Maximum decoded (plaintext) frame size accepted from the peer.
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
