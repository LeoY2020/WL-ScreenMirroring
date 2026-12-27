//! Video codec abstraction. On Windows this is backed by Media Foundation
//! (hardware MFT when the GPU exposes one, Microsoft's software encoder otherwise),
//! on other platforms the app uses the platform API directly (VideoToolbox in the
//! Swift implementation).

pub mod types;

#[cfg(windows)]
pub mod mf;

pub use types::{bgra_to_nv12_cpu, EncodedFrame, EncoderConfig, Nv12Frame, VideoCodec};

#[cfg(windows)]
pub use mf::{MfDecoder, MfEncoder};
