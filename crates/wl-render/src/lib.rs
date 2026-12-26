//! Presentation of the decoded stream and the win32 plumbing around it.

pub mod nv12;

#[cfg(windows)]
pub mod window;

pub use nv12::{nv12_to_bgra, nv12_to_bgra_into};

#[cfg(windows)]
pub use window::{MirrorWindow, WindowEvent, WindowOptions};
